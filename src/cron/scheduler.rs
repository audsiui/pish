use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::OwnedSemaphorePermit;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_util::sync::CancellationToken;

use crate::channel::DeliveryTarget;
use crate::config::CronConfig;
use crate::cron::jobs::{self, CronJob, RunStamp, job_zone};
use crate::cron::retry;
use crate::cron::runner::{self, RunContext};
use crate::cron::schedule::{JobZone, compute_next_run, grace_seconds, parse_instant};
use crate::cron::service::CronTrigger;
use crate::daemon::AppState;
use crate::paths::{PishPaths, write_private};

const TICK_SECONDS: u64 = 60;
const ONESHOT_GRACE_SECONDS: i64 = 120;
const MISSED_CAP: u32 = 1000;
const HEARTBEAT_FRESH_SECONDS: i64 = 180;

struct MissedBooking {
    job_id: String,
    count: u32,
    first_instant: Option<String>,
    detail: String,
}

struct ScanOutcome {
    due: Vec<CronJob>,
    missed: Vec<MissedBooking>,
}

pub async fn run_ticker(state: Arc<AppState>, mut trigger_rx: UnboundedReceiver<CronTrigger>) {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(TICK_SECONDS));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = state.shutdown.cancelled() => {
                state.cron.cancel_all();
                break;
            }
            _ = interval.tick() => {
                if let Err(err) = tick(&state).await {
                    log::warn!("定时任务 tick 失败: {err:#}");
                }
            }
            Some(trigger) = trigger_rx.recv() => {
                if let Err(err) = dispatch_trigger(&state, trigger).await {
                    log::warn!("定时任务手动触发失败: {err:#}");
                }
            }
        }
    }
}

/// Scan for due jobs and start their runs. Returns how many were dispatched.
pub async fn tick(state: &Arc<AppState>) -> Result<usize> {
    tick_for_channel(state, None).await
}

pub async fn tick_for_channel(state: &Arc<AppState>, channel: Option<&str>) -> Result<usize> {
    let cron = state.cron.clone();
    let lock_path = state.paths.home.join("cron").join(".tick.lock");
    let Some(_tick_lock) = jobs::try_lock_file(&lock_path)? else {
        // Another tick owns the scan: keep the heartbeat fresh, but do not
        // claim a successful sweep.
        if let Err(err) = write_heartbeat(&state.paths, false) {
            log::warn!("写入 cron heartbeat 失败: {err:#}");
        }
        return Ok(0);
    };

    let now = Utc::now();
    let cfg = cron.cfg.clone();
    let default_zone = cron.jobs.default_zone();
    let scan = cron
        .jobs
        .update(|all| Ok(scan_due_for_channel(all, now, &cfg, default_zone, channel)))?;

    for booking in &scan.missed {
        if let Err(err) = cron
            .store
            .record_missed(
                &booking.job_id,
                booking.count,
                booking.first_instant.as_deref(),
                &booking.detail,
            )
            .await
        {
            log::warn!("记录 missed 运行失败（{}）: {err:#}", booking.job_id);
        }
    }

    let mut dispatched = 0usize;
    let mut all_ok = true;
    for job in scan.due {
        match dispatch_due(state, &job).await {
            Ok(true) => dispatched += 1,
            Ok(false) => {}
            Err(err) => {
                all_ok = false;
                log::warn!("派发 cron 任务 {} 失败: {err:#}", job.id);
            }
        }
    }

    if let Err(err) = write_heartbeat(&state.paths, all_ok) {
        log::warn!("写入 cron heartbeat 失败: {err:#}");
    }
    if let Err(err) = cron.store.prune_executions().await {
        log::debug!("清理 cron 执行台账失败: {err:#}");
    }
    Ok(dispatched)
}

#[cfg(test)]
fn scan_due(
    all: &mut [CronJob],
    now: DateTime<Utc>,
    cfg: &CronConfig,
    default_zone: JobZone,
) -> ScanOutcome {
    scan_due_for_channel(all, now, cfg, default_zone, None)
}

fn scan_due_for_channel(
    all: &mut [CronJob],
    now: DateTime<Utc>,
    cfg: &CronConfig,
    default_zone: JobZone,
    channel: Option<&str>,
) -> ScanOutcome {
    let mut due = Vec::new();
    let mut missed = Vec::new();
    for job in all.iter_mut() {
        jobs::normalize_record(job, default_zone);
        if channel.is_some_and(|channel| job.origin_channel != channel) {
            continue;
        }
        if job.enabled
            && job.state == "scheduled"
            && (job.paused_at.is_some() || job.paused_reason.is_some())
        {
            job.state = "paused".to_string();
            job.enabled = false;
        }
        if !job.is_runnable() {
            continue;
        }
        if job.legacy_schedule.is_some() {
            continue;
        }
        let zone = job_zone(job, default_zone);
        if retry::hold_active(job.quota_hold_until.as_deref(), now) {
            continue;
        }
        if job.quota_hold_until.is_some() {
            job.quota_hold_until = None;
            job.quota_hold_cron_expr = None;
        }
        if job.next_run_at.is_none() {
            match compute_next_run(&job.schedule, job.last_run_at.as_deref(), zone) {
                Ok(next) => job.next_run_at = next,
                Err(err) => {
                    job.state = "error".to_string();
                    job.enabled = false;
                    job.last_error = Some(format!("{err:#}"));
                    continue;
                }
            }
        }
        let Some(next_text) = job.next_run_at.clone() else {
            continue;
        };
        let Some(next) = parse_instant(Some(&next_text)) else {
            job.state = "error".to_string();
            job.enabled = false;
            job.last_error = Some(format!("next_run_at 无法解析: {next_text}"));
            continue;
        };

        // DST / timezone change repair: recompute instead of running early or late.
        if let Ok(stored) = DateTime::parse_from_rfc3339(&next_text) {
            let stored_offset = chrono::Offset::fix(stored.offset()).local_minus_utc();
            let zone_offset = zone.offset_seconds(next);
            if stored_offset != zone_offset && next > now {
                match compute_next_run(&job.schedule, job.last_run_at.as_deref(), zone) {
                    Ok(new_next) => job.next_run_at = new_next,
                    Err(err) => {
                        job.state = "error".to_string();
                        job.enabled = false;
                        job.last_error = Some(format!("{err:#}"));
                    }
                }
                continue;
            }
        }

        if next > now {
            continue;
        }
        let lateness = now - next;
        if job.schedule.is_once() {
            if lateness > ChronoDuration::seconds(ONESHOT_GRACE_SECONDS)
                && job.catch_up != Some(true)
            {
                missed.push(MissedBooking {
                    job_id: job.id.clone(),
                    count: 1,
                    first_instant: Some(next_text.clone()),
                    detail: "one-shot run was missed".to_string(),
                });
                job.state = "completed".to_string();
                job.enabled = false;
                job.next_run_at = None;
            } else {
                due.push(job.clone());
            }
            continue;
        }

        let grace = grace_seconds(job.grace_minutes, &job.schedule, zone);
        if lateness.num_seconds() <= grace {
            due.push(job.clone());
            continue;
        }
        let (count, _last_slot) = missed_slots(&job.schedule, next, now, zone, MISSED_CAP);
        let catch_up_allowed =
            job.catch_up == Some(true) || (job.catch_up.is_none() && cfg.catch_up_missed);
        if catch_up_allowed {
            if count > 1 {
                missed.push(MissedBooking {
                    job_id: job.id.clone(),
                    count: count - 1,
                    first_instant: Some(next_text.clone()),
                    detail: format!("{count} slots were due; running the latest one"),
                });
            }
            due.push(job.clone());
        } else {
            missed.push(MissedBooking {
                job_id: job.id.clone(),
                count,
                first_instant: Some(next_text.clone()),
                detail: "catch-up disabled; skipped to the next slot".to_string(),
            });
            match compute_next_run(&job.schedule, Some(&now.to_rfc3339()), zone) {
                Ok(next) => job.next_run_at = next,
                Err(err) => {
                    job.state = "error".to_string();
                    job.enabled = false;
                    job.last_error = Some(format!("{err:#}"));
                }
            }
        }
    }
    ScanOutcome { due, missed }
}

/// Number of scheduled slots at or before `now`, starting from `first`.
fn missed_slots(
    schedule: &crate::cron::schedule::Schedule,
    first: DateTime<Utc>,
    now: DateTime<Utc>,
    zone: JobZone,
    cap: u32,
) -> (u32, DateTime<Utc>) {
    use crate::cron::schedule::Schedule;
    match schedule {
        Schedule::Once { .. } => (1, first),
        Schedule::Interval { seconds, .. } => {
            let period = (*seconds).max(1) as i64;
            let elapsed = (now - first).num_seconds().max(0);
            let count = (elapsed / period + 1).clamp(1, i64::from(cap)) as u32;
            (
                count,
                first + ChronoDuration::seconds(period * i64::from(count - 1)),
            )
        }
        Schedule::Cron { expr, .. } => {
            let mut count = 0u32;
            let mut slot = first;
            let mut last = first;
            while slot <= now && count < cap {
                count += 1;
                last = slot;
                match zone.next_cron(expr, slot) {
                    Ok(Some(next)) => slot = next,
                    _ => break,
                }
            }
            (count.max(1), last)
        }
    }
}

async fn dispatch_due(state: &Arc<AppState>, job: &CronJob) -> Result<bool> {
    let cron = state.cron.clone();
    let permit = match &cron.parallel {
        Some(semaphore) => match semaphore.clone().try_acquire_owned() {
            Ok(permit) => Some(permit),
            Err(_) => return Ok(false),
        },
        None => None,
    };
    if cron.is_running(&job.id) {
        return Ok(false);
    }
    let execution_id = match cron
        .store
        .create_execution(&job.id, "tick", job.next_run_at.as_deref())
        .await
    {
        Ok(id) => id,
        Err(err) => {
            log::warn!("创建 cron 执行记录失败（{}）: {err:#}", job.id);
            return Err(err);
        }
    };

    let ladder_rung = job.unreachable_retry.as_ref().is_some_and(|retry| {
        Some(retry.at.as_str()) == job.next_run_at.as_deref()
            && retry.expr == job.schedule.fingerprint()
    });
    if !ladder_rung {
        if job.schedule.is_once() {
            match jobs::claim_dispatch(&cron.jobs, &job.id) {
                Ok(true) => {}
                Ok(false) => {
                    let _ = cron
                        .store
                        .finish_execution(
                            &execution_id,
                            "missed",
                            None,
                            Some("dispatch limit reached"),
                            None,
                            None,
                        )
                        .await;
                    let _ = jobs::mark_job_run(
                        &cron.jobs,
                        &job.id,
                        RunStamp {
                            success: true,
                            manual: false,
                            ladder_rung: false,
                            cancelled: false,
                            error: None,
                            delivery_error: None,
                        },
                    );
                    return Ok(false);
                }
                Err(err) => {
                    finish_dispatch_failure(state, job, &execution_id, &format!("{err:#}")).await;
                    return Err(err);
                }
            }
        } else {
            let expected = vec![(
                job.id.clone(),
                job.next_run_at.clone().unwrap_or_default(),
                job.schedule.fingerprint(),
            )];
            match jobs::advance_next_runs(&cron.jobs, &expected) {
                Ok(skipped) if skipped.iter().any(|id| id == &job.id) => {
                    let _ = cron
                        .store
                        .finish_execution(
                            &execution_id,
                            "cancelled",
                            None,
                            Some("job changed before dispatch"),
                            None,
                            None,
                        )
                        .await;
                    return Ok(false);
                }
                Ok(_) => {}
                Err(err) => {
                    finish_dispatch_failure(state, job, &execution_id, &format!("{err:#}")).await;
                    return Err(err);
                }
            }
        }
    }

    let cancel = match cron.begin(&job.id, &execution_id) {
        Ok(cancel) => cancel,
        Err(err) => {
            finish_dispatch_failure(state, job, &execution_id, &format!("{err:#}")).await;
            return Err(err);
        }
    };
    log::info!(
        "定时任务派发: 任务={} 名称={} 执行={} 来源=tick 阶梯重试={ladder_rung}",
        job.id,
        job.name,
        execution_id,
    );
    tokio::spawn(run_and_finish(
        state.clone(),
        job.clone(),
        execution_id,
        "tick".to_string(),
        false,
        ladder_rung,
        None,
        cancel,
        permit,
    ));
    Ok(true)
}

async fn finish_dispatch_failure(
    state: &Arc<AppState>,
    job: &CronJob,
    execution_id: &str,
    error: &str,
) {
    let cron = state.cron.clone();
    let _ = cron
        .store
        .finish_execution(execution_id, "failed", Some(error), None, None, None)
        .await;
    let _ = jobs::record_dispatch_error(&cron.jobs, &job.id, error);
    cron.finish(&job.id, execution_id);
}

/// Fire a manual run. Runs never advance `next_run_at` or the repeat counter.
pub async fn dispatch_trigger(state: &Arc<AppState>, trigger: CronTrigger) -> Result<Value> {
    let cron = state.cron.clone();
    let job = cron.jobs.resolve(&trigger.job_id)?;
    if job.is_completed() {
        bail!("job is completed; create a new job");
    }
    if cron.is_running(&job.id) {
        bail!("job is already running");
    }
    let permit = match &cron.parallel {
        Some(semaphore) => match semaphore.clone().try_acquire_owned() {
            Ok(permit) => Some(permit),
            Err(_) => bail!("并发任务数已达上限，请稍后再试"),
        },
        None => None,
    };
    let source = if trigger.source.trim().is_empty() {
        "manual".to_string()
    } else {
        trigger.source.clone()
    };
    let execution_id = cron
        .store
        .create_execution(&job.id, &source, None)
        .await
        .context("创建 cron 执行记录失败")?;
    let cancel = match cron.begin(&job.id, &execution_id) {
        Ok(cancel) => cancel,
        Err(err) => {
            let _ = cron
                .store
                .finish_execution(
                    &execution_id,
                    "failed",
                    Some(&format!("{err:#}")),
                    None,
                    None,
                    None,
                )
                .await;
            return Err(err);
        }
    };
    let prompt = trigger.prompt.clone();
    log::info!(
        "定时任务派发: 任务={} 名称={} 执行={} 来源={source} 手动=true",
        job.id,
        job.name,
        execution_id,
    );
    tokio::spawn(run_and_finish(
        state.clone(),
        job.clone(),
        execution_id,
        source,
        true,
        false,
        prompt,
        cancel,
        permit,
    ));
    Ok(json!({"status": "started", "job_id": job.id}))
}

/// Releases the in-flight slot even if the run task unwinds.
struct InFlightGuard {
    cron: Arc<crate::cron::service::CronService>,
    job_id: String,
    execution_id: String,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.cron.finish(&self.job_id, &self.execution_id);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper; a parameter struct would only rename the same values without a second call site to justify it"
)]
async fn run_and_finish(
    state: Arc<AppState>,
    job: CronJob,
    execution_id: String,
    source: String,
    manual: bool,
    ladder_rung: bool,
    extra_prompt: Option<String>,
    cancel: CancellationToken,
    permit: Option<OwnedSemaphorePermit>,
) {
    let cron = state.cron.clone();
    let _guard = InFlightGuard {
        cron: cron.clone(),
        job_id: job.id.clone(),
        execution_id: execution_id.clone(),
    };
    let started_at = std::time::Instant::now();
    let _ = cron.store.mark_running(&execution_id).await;
    let context = RunContext {
        execution_id: &execution_id,
        source: &source,
        manual,
        ladder_rung,
        extra_prompt: extra_prompt.as_deref(),
    };
    let result = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(runner::execute(
        &state,
        &job,
        &context,
        cancel.clone(),
    )))
    .await;

    let outcome = match result {
        Ok(outcome) => outcome,
        Err(payload) => {
            let message = crate::daemon::panic_message(payload.as_ref());
            log::error!("定时任务运行 panic，任务 {}: {message}", job.id);
            let _ = cron
                .store
                .finish_execution(
                    &execution_id,
                    "failed",
                    Some("run task panicked"),
                    None,
                    None,
                    None,
                )
                .await;
            drop(permit);
            return;
        }
    };

    let status = if outcome.cancelled {
        if cron.is_shutting_down() {
            "interrupted"
        } else {
            "cancelled"
        }
    } else if outcome.success {
        "completed"
    } else {
        "failed"
    };
    log::info!(
        "定时任务运行结束: 任务={} 执行={} 状态={status} 成功={} 已取消={} 耗时毫秒={} 错误={:?} 详情={:?} 投递={:?}",
        job.id,
        execution_id,
        outcome.success,
        outcome.cancelled,
        started_at.elapsed().as_millis(),
        outcome.error,
        outcome.detail,
        outcome.delivery_outcome,
    );
    if let Err(err) = cron
        .store
        .finish_execution(
            &execution_id,
            status,
            outcome.error.as_deref(),
            outcome.detail.as_deref(),
            outcome.delivery_outcome.as_deref(),
            outcome.result_text.as_deref(),
        )
        .await
    {
        log::warn!("写入 cron 执行结果失败（{}）: {err:#}", execution_id);
    }

    drop(permit);
}

fn write_heartbeat(paths: &PishPaths, last_success: bool) -> Result<()> {
    let dir = paths.home.join("cron");
    std::fs::create_dir_all(&dir)?;
    let now = Utc::now().timestamp();
    write_private(
        &dir.join("ticker_heartbeat"),
        format!("{now} {}", std::process::id()).as_bytes(),
    )?;
    if last_success {
        write_private(&dir.join("ticker_last_success"), now.to_string().as_bytes())?;
    }
    Ok(())
}

fn read_heartbeat(path: &Path) -> Option<(i64, Option<u32>)> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut parts = text.split_whitespace();
    let stamp = parts.next()?.parse::<i64>().ok()?;
    let pid = parts.next().and_then(|value| value.parse::<u32>().ok());
    Some((stamp, pid))
}

/// Scheduler health for the `cronjob_manage` status action.
pub async fn status_for_channel(state: &Arc<AppState>, channel: Option<&str>) -> Result<Value> {
    let cron = state.cron.clone();
    let file = cron.jobs.load()?;
    let jobs = file
        .jobs
        .iter()
        .filter(|job| channel.is_none_or(|channel| job.origin_channel == channel))
        .collect::<Vec<_>>();
    let now = Utc::now();
    let cron_dir = state.paths.home.join("cron");
    let heartbeat = read_heartbeat(&cron_dir.join("ticker_heartbeat"));
    let heartbeat_age = heartbeat.map(|(stamp, _)| now.timestamp() - stamp);
    let last_success_age = read_heartbeat(&cron_dir.join("ticker_last_success"))
        .map(|(stamp, _)| now.timestamp() - stamp);
    let running = heartbeat_age.is_some_and(|age| age <= HEARTBEAT_FRESH_SECONDS);

    let count = |state_name: &str| {
        jobs.iter()
            .filter(|job| job.effective_state() == state_name)
            .count()
    };
    let due = jobs
        .iter()
        .filter(|job| {
            job.is_runnable()
                && parse_instant(job.next_run_at.as_deref()).is_some_and(|next| next <= now)
                && !retry::hold_active(job.quota_hold_until.as_deref(), now)
        })
        .count();
    let next_run = jobs
        .iter()
        .filter(|job| job.is_runnable())
        .filter_map(|job| job.next_run_at.clone())
        .min();
    let allowed_ids = jobs
        .iter()
        .map(|job| job.id.as_str())
        .collect::<std::collections::HashSet<_>>();
    let running_jobs = cron
        .running_ids()
        .into_iter()
        .filter(|id| allowed_ids.contains(id.as_str()))
        .collect::<Vec<_>>();

    Ok(json!({
        "running": running,
        "heartbeat_age_secs": heartbeat_age.map(|age| age.max(0) as u64),
        "heartbeat_pid": heartbeat.and_then(|(_, pid)| pid),
        "last_success_age_secs": last_success_age.map(|age| age.max(0) as u64),
        "jobs": jobs.len(),
        "scheduled": count("scheduled"),
        "paused": count("paused"),
        "completed": count("completed"),
        "error": count("error"),
        "running_jobs": running_jobs,
        "due": due,
        "next_run_at": next_run,
    }))
}

/// Best-effort `doctor` report for the `cronjob_manage` doctor action.
pub fn doctor_report(
    state_jobs: &[CronJob],
    cfg: &CronConfig,
    telegram_configured: bool,
    scripts_dir: &Path,
) -> Vec<String> {
    let mut issues = Vec::new();
    for job in state_jobs {
        let label = format!("{} ({})", job.name, job.id);
        if job.payload_is_empty() {
            issues.push(format!("{label}: 没有 prompt/script/skills"));
        }
        if job.no_agent && job.script.is_none() {
            issues.push(format!("{label}: no_agent 但没有 script"));
        }
        if job.monitor_script.is_some() && job.monitor_url.is_some() {
            issues.push(format!("{label}: monitor 同时配置了 script 与 url"));
        }
        for (kind, script) in [
            ("script", job.script.as_deref()),
            ("monitor_script", job.monitor_script.as_deref()),
        ] {
            if let Some(script) = script.filter(|value| !value.trim().is_empty()) {
                let path = jobs::resolve_script_path(scripts_dir, script);
                if !path.is_file() {
                    issues.push(format!("{label}: {kind} 不存在（{}）", path.display()));
                }
            }
        }
        if let Some(workdir) = job.workdir.as_deref()
            && (!Path::new(workdir).is_absolute() || !Path::new(workdir).is_dir())
        {
            issues.push(format!("{label}: workdir 不可用 ({workdir})"));
        }
        if job.delivery_target() == DeliveryTarget::Telegram && !telegram_configured {
            issues.push(format!("{label}: deliver=telegram 但 Telegram 未配置"));
        }
        if job.failure_target() == DeliveryTarget::Telegram && !telegram_configured {
            issues.push(format!(
                "{label}: failure_deliver=telegram 但 Telegram 未配置"
            ));
        }
        if let Some(legacy) = job.legacy_schedule.as_deref() {
            issues.push(format!("{label}: 计划无法解析（{legacy}）"));
        }
        if let Some(names) = job.enabled_toolsets.as_deref()
            && let Err(err) = crate::tools::toolsets::resolve(names)
        {
            issues.push(format!("{label}: {err}"));
        }
        if job.schedule.is_once() {
            let expired =
                parse_instant(job.next_run_at.as_deref()).is_none_or(|next| next < Utc::now());
            if expired && job.enabled {
                issues.push(format!("{label}: 一次性时间已过期"));
            }
        }
    }
    if cfg.max_parallel().is_some_and(|limit| limit == 0) {
        issues.push("cron.max_parallel_jobs=0 视为不限并发".to_string());
    }
    issues
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cron::jobs::{CronJob, Jobs, NewJob, Repeat};
    use crate::cron::schedule::parse_schedule;
    use crate::paths::PishPaths;

    fn paths(root: &Path) -> PishPaths {
        PishPaths {
            home: root.to_path_buf(),
            config: root.join("config.json"),
            db: root.join("state.db"),
            lock: root.join("pish.lock"),
            socket: root.join("pish.sock"),
            logs: root.join("logs"),
            memories: root.join("memories"),
            skills: root.join("skills"),
            attachments: root.join("attachments"),
        }
    }

    fn zone() -> JobZone {
        JobZone::from_config(Some("UTC")).unwrap()
    }

    fn job_with_next(schedule: &str, next: DateTime<Utc>) -> CronJob {
        let zone = zone();
        let schedule = parse_schedule(schedule, zone).unwrap();
        CronJob {
            id: jobs::new_id(),
            name: "t".to_string(),
            prompt: "p".to_string(),
            skills: Vec::new(),
            skill: None,
            schedule,
            legacy_schedule: None,
            schedule_display: String::new(),
            repeat: Repeat::default(),
            enabled: true,
            state: "scheduled".to_string(),
            paused_at: None,
            paused_reason: None,
            created_at: Utc::now().to_rfc3339(),
            next_run_at: Some(zone.render(next)),
            last_run_at: None,
            last_status: None,
            last_error: None,
            last_delivery_error: None,
            last_failure: None,
            failure_streak: 0,
            origin_channel: "local".to_string(),
            deliver: "local".to_string(),
            failure_deliver: None,
            catch_up: None,
            wrap_response: None,
            timezone: Some("UTC".to_string()),
            grace_minutes: None,
            workdir: None,
            enabled_toolsets: None,
            script: None,
            no_agent: false,
            interpreter: None,
            monitor_script: None,
            monitor_url: None,
            monitor_state: None,
            context_from: Vec::new(),
            continuity: false,
            quota_hold_until: None,
            quota_hold_cron_expr: None,
            unreachable_retry: None,
            last_output_path: None,
        }
    }

    #[test]
    fn missed_booking_and_one_shot_grace() {
        let now = Utc::now();
        let mut all = vec![job_with_next("in 30m", now - ChronoDuration::seconds(300))];
        // Force a one-shot schedule whose run time is in the past.
        all[0].schedule = parse_schedule("in 1m", zone()).unwrap();
        all[0].next_run_at = Some(zone().render(now - ChronoDuration::seconds(300)));
        let cfg = CronConfig::default();
        let scan = scan_due(&mut all, now, &cfg, zone());
        assert!(scan.due.is_empty(), "stale one-shot must not run");
        assert_eq!(scan.missed.len(), 1);
        assert_eq!(scan.missed[0].count, 1);
        assert_eq!(all[0].state, "completed");
        assert!(!all[0].enabled);
        assert!(all[0].next_run_at.is_none());

        let mut all = vec![job_with_next(
            "every 5m",
            now - ChronoDuration::seconds(300),
        )];
        all[0].catch_up = Some(true);
        let scan = scan_due(&mut all, now, &cfg, zone());
        assert_eq!(scan.due.len(), 1, "catch_up=true runs once");

        let mut all = vec![job_with_next(
            "every 5m",
            now - ChronoDuration::seconds(900),
        )];
        let scan = scan_due(&mut all, now, &cfg, zone());
        assert_eq!(scan.due.len(), 1, "catch_up_missed defaults to true");
        assert_eq!(scan.missed.len(), 1);
        assert_eq!(
            scan.missed[0].count, 3,
            "900s late over a 5m period books 3 missed"
        );
        assert!(all[0].next_run_at.is_some(), "next run stays scheduled");

        let mut cfg_no_catch_up = cfg.clone();
        cfg_no_catch_up.catch_up_missed = false;
        let mut all = vec![job_with_next(
            "every 5m",
            now - ChronoDuration::seconds(900),
        )];
        let scan = scan_due(&mut all, now, &cfg_no_catch_up, zone());
        assert!(scan.due.is_empty(), "catch-up disabled skips the run");
        assert_eq!(scan.missed[0].count, 4);
        assert!(all[0].next_run_at.is_some());
    }

    #[test]
    fn due_scan_skips_paused_and_held_jobs() {
        let now = Utc::now();
        let mut paused = job_with_next("every 5m", now - ChronoDuration::seconds(300));
        paused.enabled = false;
        paused.state = "paused".to_string();
        let mut held = job_with_next("every 5m", now - ChronoDuration::seconds(300));
        held.quota_hold_until = Some(zone().render(now + ChronoDuration::seconds(600)));
        let mut all = vec![paused, held];
        let scan = scan_due(&mut all, now, &CronConfig::default(), zone());
        assert!(scan.due.is_empty());
        assert!(scan.missed.is_empty());
    }

    #[test]
    fn due_scan_repairs_timezone_shift_without_running() {
        let now = Utc::now();
        let mut job = job_with_next("0 9 * * *", now + ChronoDuration::seconds(3600));
        // Stored in a +00:00 offset while the job now runs in +08:00.
        job.timezone = Some("Asia/Shanghai".to_string());
        let mut all = vec![job];
        let scan = scan_due(&mut all, now, &CronConfig::default(), zone());
        assert!(scan.due.is_empty(), "offset repair must not run the job");
        assert!(all[0].next_run_at.is_some());
        let stored = DateTime::parse_from_rfc3339(all[0].next_run_at.as_deref().unwrap()).unwrap();
        assert_eq!(stored.offset().local_minus_utc(), 8 * 3600);
    }

    #[test]
    fn toolsets_and_payloads_feed_doctor() {
        let job = job_with_next("every 5m", Utc::now());
        let mut broken = job.clone();
        broken.prompt = String::new();
        broken.deliver = "telegram".to_string();
        broken.enabled_toolsets = Some(vec!["nope".to_string()]);
        broken.workdir = Some("relative/path".to_string());
        let root = std::env::temp_dir().join(format!("pish-doctor-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let issues = doctor_report(&[broken], &CronConfig::default(), false, &root);
        assert!(
            issues.iter().any(|issue| issue.contains("没有 prompt")),
            "{issues:?}"
        );
        assert!(
            issues.iter().any(|issue| issue.contains("Telegram 未配置")),
            "{issues:?}"
        );
        assert!(
            issues.iter().any(|issue| issue.contains("未知 toolset")),
            "{issues:?}"
        );
        assert!(
            issues.iter().any(|issue| issue.contains("workdir")),
            "{issues:?}"
        );
    }

    #[test]
    fn interval_missed_count_matches_slots() {
        let now = Utc::now();
        let first = now - ChronoDuration::seconds(900);
        let schedule = parse_schedule("every 5m", zone()).unwrap();
        let (count, last) = missed_slots(&schedule, first, now, zone(), MISSED_CAP);
        assert_eq!(count, 4, "0,5,10,15 minutes late");
        assert_eq!((now - last).num_seconds(), 0);
    }

    #[test]
    fn jobs_created_with_next_run_are_due_when_past() {
        let root = std::env::temp_dir().join(format!("pish-sched-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let jobs = Jobs::new(&paths(&root), zone());
        let created = jobs::create_job(
            &jobs,
            NewJob {
                schedule: "every 5m".to_string(),
                prompt: Some("hi".to_string()),
                ..NewJob::default()
            },
            false,
        )
        .unwrap();
        let mut all = jobs.all().unwrap();
        assert_eq!(all.len(), 1);
        all[0].next_run_at = Some(zone().render(Utc::now() - ChronoDuration::seconds(1)));
        let scan = scan_due(&mut all, Utc::now(), &CronConfig::default(), zone());
        assert_eq!(scan.due.len(), 1);
        assert_eq!(scan.due[0].id, created.id);
        let _ = std::fs::remove_dir_all(root);
    }
}
