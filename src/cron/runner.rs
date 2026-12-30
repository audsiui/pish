use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use crate::attachments::StoredFile;
use crate::channel::{ChannelRoute, DeliveryTarget};
use crate::cron::jobs::{self, CronJob, MonitorState, RunStamp, job_zone, resolve_script_path};
use crate::cron::monitor::{self, MonitorOutcome};
use crate::cron::prompt::{PromptParts, build_job_prompt, read_response_section};
use crate::cron::retry;
use crate::cron::script;
use crate::cron::store::IncidentAction;
use crate::daemon::AppState;
use crate::notifications::{self, DeliveryOutcome};
use crate::prompt::build_cron_system_prompt;
use crate::session::Session;
use crate::tools::toolsets;
use crate::turn::{TurnEvent, TurnInput};

pub struct RunContext<'a> {
    pub execution_id: &'a str,
    pub source: &'a str,
    pub manual: bool,
    pub ladder_rung: bool,
    pub extra_prompt: Option<&'a str>,
}

#[derive(Debug, Clone, Default)]
pub struct RunOutcome {
    pub success: bool,
    pub error: Option<String>,
    pub detail: Option<String>,
    pub delivery_outcome: Option<String>,
    /// Text delivered to the user for this run; persisted with the execution
    /// ledger so it stays readable after the run's session is pruned.
    pub result_text: Option<String>,
    pub cancelled: bool,
    pub files: Vec<StoredFile>,
}

/// Monitor state detected before an agent run. It is only written to disk once
/// the run actually handled the change, so a failed or cancelled attempt keeps
/// the old snapshot and the next attempt still sees the difference.
struct PendingMonitor {
    snapshot: PathBuf,
    outcome: MonitorOutcome,
}

pub fn output_root(paths: &crate::paths::PishPaths) -> PathBuf {
    paths.home.join("cron").join("output")
}

/// Run one job end to end. Never returns `Err`: every failure is an outcome.
pub async fn execute(
    state: &Arc<AppState>,
    job: &CronJob,
    ctx: &RunContext<'_>,
    cancel: CancellationToken,
) -> RunOutcome {
    let cron = state.cron.clone();
    let zone = job_zone(job, cron.zone());
    let scripts_dir = cron.jobs.scripts_dir().to_path_buf();
    let script_timeout = script_timeout(&cron.cfg);
    let inactivity = cron.cfg.agent_inactivity_timeout();

    if cron.cfg.preflight
        && let Err(err) = preflight(state, job).await
    {
        return fail_with_notice(
            state,
            job,
            format!("blocked_config: {err:#}"),
            "preflight failed",
            ctx,
            None,
            &[],
        )
        .await;
    }

    if job.no_agent {
        return run_no_agent(state, job, ctx, &scripts_dir, script_timeout, &cancel).await;
    }

    // Unchanged monitor output suppresses the agent entirely.
    let mut monitor_block = None;
    let mut pending_monitor = None;
    if job.has_monitor() {
        let snapshot = monitor::snapshot_path(&output_root(&state.paths), &job.id);
        let previous = std::fs::read_to_string(&snapshot).ok();
        let outcome = monitor::check_monitor(
            job,
            &scripts_dir,
            previous.as_deref(),
            script_timeout,
            &cancel,
        )
        .await;
        if !outcome.ok {
            let error = format!(
                "monitor source failed: {}",
                outcome.error.unwrap_or_else(|| "unknown error".to_string())
            );
            return fail_with_notice(state, job, error, "monitor source failed", ctx, None, &[])
                .await;
        }
        if !outcome.changed {
            return no_change_success(state, job, ctx).await;
        }
        monitor_block = outcome.context_block.clone();
        pending_monitor = Some(PendingMonitor { snapshot, outcome });
    }

    // Script output is injected; failure is evidence for the agent.
    let mut script_block = None;
    if let Some(script_path) = job
        .script
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        let output = script::run_script(
            &scripts_dir,
            script_path,
            job.workdir.as_deref().map(Path::new),
            job.interpreter.as_deref(),
            script_timeout,
            &cancel,
        )
        .await;
        match output {
            Ok(output) if output.success => {
                if output.stdout.trim().is_empty() || script::suppress_agent(&output.stdout) {
                    return suppressed_success(
                        state,
                        job,
                        ctx,
                        "script produced no output (agent run suppressed)",
                    )
                    .await;
                }
                script_block = Some(format!("## Script Output\n\n{}", output.stdout.trim()));
            }
            Ok(output) => {
                script_block = Some(format!("## Script Error\n\n{}", output.combined.trim()));
            }
            Err(err) => {
                script_block = Some(format!("## Script Error\n\n{err:#}"));
            }
        }
    }

    if cancel.is_cancelled() {
        return cancelled_outcome(state, job, ctx, None, &[]).await;
    }

    let notepad = cron.store.notepad_render(&job.id).await.ok().flatten();
    let (context, previous_output) = load_context(state, job);
    let parts = PromptParts {
        notepad: notepad.as_deref(),
        context,
        previous_output: previous_output.as_deref(),
        script_block: script_block.as_deref(),
        monitor_block: monitor_block.as_deref(),
        extra_prompt: ctx.extra_prompt,
    };
    let prompt = match build_job_prompt(job, &state.paths, zone, &parts) {
        Ok(prompt) => prompt,
        Err(err) => {
            return fail_with_notice(
                state,
                job,
                format!("{err:#}"),
                "prompt assembly failed",
                ctx,
                None,
                &[],
            )
            .await;
        }
    };

    let model = state.config.model.clone();
    let workspace = job
        .workdir
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| state.config.workspace.clone());
    let job_toolsets = resolve_job_toolsets(job);
    let system_prompt = build_cron_system_prompt(
        &state.paths,
        &state.config,
        &workspace,
        &model,
        job_toolsets.as_deref(),
        None,
    );
    let target = job.delivery_target();
    let session_channel = target.channel_kind().as_str();
    let session = match state
        .sessions
        .create_cron(
            &model,
            system_prompt,
            workspace.clone(),
            job_toolsets,
            &format!("cron: {}", job.name),
            session_channel,
            &job.id,
            ctx.execution_id,
        )
        .await
    {
        Ok(session) => session,
        Err(err) => {
            return fail_with_notice(
                state,
                job,
                format!("创建 cron 会话失败: {err:#}"),
                "session create failed",
                ctx,
                None,
                &[],
            )
            .await;
        }
    };
    session.seed_shell(workspace, None).await;
    let session_id = session.id.clone();
    if let Err(err) = state
        .cron
        .store
        .set_execution_session(ctx.execution_id, &session_id)
        .await
    {
        log::warn!("写入 cron 执行会话 ID 失败（{}）: {err:#}", job.id);
    }
    let origin = match target {
        DeliveryTarget::WebUi => Some(ChannelRoute::WebUi {
            session_id: session_id.clone(),
        }),
        DeliveryTarget::Telegram => state
            .config
            .telegram
            .allowed_user_id
            .map(|id| ChannelRoute::Telegram { chat_id: id as i64 }),
        DeliveryTarget::Local => None,
    };
    let outcome = run_agent_turn(
        state,
        job,
        ctx,
        &session,
        prompt,
        origin,
        inactivity,
        &cancel,
        pending_monitor.as_ref(),
    )
    .await;

    // `run_queue` flips the session back to idle right after the terminal
    // event; give it a bounded moment so the cache entry can actually go.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while session.is_busy() && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    drop(session);
    if state.sessions.forget(&session_id) {
        log::debug!("cron 会话 {session_id} 已离开内存缓存");
    }
    if let Err(err) = state
        .prune_cron_sessions(state.config.cron.session_retention)
        .await
    {
        log::warn!("清理过期 cron 会话失败: {err:#}");
    }
    outcome
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper; a parameter struct would only rename the same values without a second call site to justify it"
)]
async fn run_agent_turn(
    state: &Arc<AppState>,
    job: &CronJob,
    ctx: &RunContext<'_>,
    session: &Arc<Session>,
    prompt: String,
    origin: Option<ChannelRoute>,
    inactivity: Option<std::time::Duration>,
    cancel: &CancellationToken,
    monitor: Option<&PendingMonitor>,
) -> RunOutcome {
    let (events, mut rx) = crate::turn::turn_events();
    let turn_cancel = cancel.child_token();
    let outcome = match crate::daemon::submit_turn(
        state.clone(),
        session.clone(),
        TurnInput {
            text: prompt.clone(),
            images: Vec::new(),
            attachments: Vec::new(),
            background: false,
            origin,
            origin_message_id: None,
            // Nobody reads a cron turn's stream, so it must never ask.
            clarify: false,
        },
        turn_cancel.clone(),
        events,
        crate::session::PromptKind::User,
        crate::session::QueuePlacement::Back,
        None,
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(err) => {
            return fail_with_notice(
                state,
                job,
                format!("提交 cron 回合失败: {err}"),
                "submit failed",
                ctx,
                None,
                &[],
            )
            .await;
        }
    };
    if outcome.paused {
        return fail_with_notice(
            state,
            job,
            "会话处于待确认状态，无法开始 cron 回合".to_string(),
            "session_paused",
            ctx,
            None,
            &[],
        )
        .await;
    }

    let drive = drive_turn(session, &mut rx, inactivity, &turn_cancel, cancel).await;
    let files = drive.files;
    let session_ref = Some(session);
    let mut outcome = match drive.end {
        TurnEnd::Completed(text) => {
            let outcome =
                handle_agent_response(state, job, ctx, &prompt, &text, session_ref, &files).await;
            if outcome.success
                && let Some(pending) = monitor
            {
                commit_monitor(state, job, pending);
            }
            outcome
        }
        TurnEnd::Interrupted(partial) => {
            let partial = partial.or_else(|| last_assistant_text(session));
            cancelled_outcome(state, job, ctx, partial, &files).await
        }
        TurnEnd::Failed(error) => {
            fail_with_notice(
                state,
                job,
                error,
                "agent run failed",
                ctx,
                session_ref,
                &files,
            )
            .await
        }
        TurnEnd::TimedOut(seconds) => {
            let error = format!(
                "cron job '{}' timed out after {seconds}s of inactivity",
                job.name
            );
            fail_with_notice(
                state,
                job,
                error,
                "agent run timed out",
                ctx,
                session_ref,
                &files,
            )
            .await
        }
    };
    outcome.files = files;
    let files_json = crate::attachments::stored_files_json(&outcome.files);
    if let Err(err) = state
        .cron
        .store
        .set_execution_files(ctx.execution_id, files_json.as_deref())
        .await
    {
        log::warn!("记录 cron 产出文件失败（{}）: {err:#}", job.id);
    }
    outcome
}

fn script_timeout(cfg: &crate::config::CronConfig) -> Option<std::time::Duration> {
    let seconds = cfg.script_timeout_seconds();
    (seconds > 0).then(|| std::time::Duration::from_secs(seconds))
}

async fn preflight(state: &Arc<AppState>, job: &CronJob) -> Result<()> {
    let cron = &state.cron;
    let all = cron.jobs.all()?;
    jobs::validate_job(
        job,
        &all,
        state.config.telegram.enabled(),
        cron.jobs.scripts_dir(),
    )?;
    match &job.schedule {
        crate::cron::schedule::Schedule::Once { run_at, .. } => {
            crate::cron::schedule::parse_instant(Some(run_at))
                .with_context(|| format!("一次性时间格式非法: {run_at}"))?;
        }
        crate::cron::schedule::Schedule::Interval { seconds, .. } => {
            if *seconds == 0 {
                anyhow::bail!("interval 必须大于 0");
            }
        }
        crate::cron::schedule::Schedule::Cron { expr, .. } => {
            use std::str::FromStr;
            croner::Cron::from_str(expr).with_context(|| format!("cron 表达式非法: {expr}"))?;
        }
    }
    for skill in &job.skills {
        crate::tools::skills::read_skill(&state.paths, skill, None)
            .with_context(|| format!("读取 skill 失败: {skill}"))?;
    }
    if let Some(script) = job
        .script
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        let path = resolve_script_path(cron.jobs.scripts_dir(), script);
        if !path.is_file() {
            anyhow::bail!("script 文件不存在: {}", path.display());
        }
    }
    Ok(())
}

async fn run_no_agent(
    state: &Arc<AppState>,
    job: &CronJob,
    ctx: &RunContext<'_>,
    scripts_dir: &Path,
    timeout: Option<std::time::Duration>,
    cancel: &CancellationToken,
) -> RunOutcome {
    let Some(script_path) = job
        .script
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    else {
        return fail_with_notice(
            state,
            job,
            "no_agent 任务缺少 script".to_string(),
            "no_agent without script",
            ctx,
            None,
            &[],
        )
        .await;
    };
    let output = match script::run_script(
        scripts_dir,
        script_path,
        job.workdir.as_deref().map(Path::new),
        job.interpreter.as_deref(),
        timeout,
        cancel,
    )
    .await
    {
        Ok(output) => output,
        Err(err) => {
            return fail_with_notice(
                state,
                job,
                format!("{err:#}"),
                "script failed",
                ctx,
                None,
                &[],
            )
            .await;
        }
    };
    if !output.success {
        let error = format!("script failed: {}", output.combined.trim());
        return fail_with_notice(state, job, error, "no_agent script failed", ctx, None, &[]).await;
    }
    let stdout = output.stdout.trim();
    if stdout.is_empty() || script::suppress_agent(&output.stdout) {
        return suppressed_success(state, job, ctx, "script produced no output").await;
    }
    if let Err(err) = save_output(state, job, "no_agent", "", stdout, true) {
        log::warn!("保存 cron 输出失败（{}）: {err:#}", job.id);
    }
    let body = response_body(state, job, stdout);
    let delivery =
        notifications::deliver_cron(state, job, ctx.execution_id, &body, &[], false).await;
    let stamp = RunStamp {
        success: true,
        manual: ctx.manual,
        ladder_rung: ctx.ladder_rung,
        cancelled: false,
        error: None,
        delivery_error: delivery.error(),
    };
    finish_run(state, job, ctx.execution_id, stamp).await;
    RunOutcome {
        success: true,
        delivery_outcome: Some(delivery.label().to_string()),
        detail: Some(format!("no_agent (source: {})", ctx.source)),
        result_text: Some(stdout.to_string()),
        ..RunOutcome::default()
    }
}

/// Agent-mode success that must not be delivered (empty script / no change).
async fn suppressed_success(
    state: &Arc<AppState>,
    job: &CronJob,
    ctx: &RunContext<'_>,
    detail: &str,
) -> RunOutcome {
    if let Err(err) = save_output(
        state,
        job,
        "no_change",
        "",
        "no_change (agent run suppressed)",
        false,
    ) {
        log::warn!("保存 cron 输出失败（{}）: {err:#}", job.id);
    }
    let stamp = RunStamp {
        success: true,
        manual: ctx.manual,
        ladder_rung: ctx.ladder_rung,
        cancelled: false,
        error: None,
        delivery_error: None,
    };
    finish_run(state, job, ctx.execution_id, stamp).await;
    RunOutcome {
        success: true,
        delivery_outcome: Some(DeliveryOutcome::Skipped.label().to_string()),
        detail: Some(detail.to_string()),
        ..RunOutcome::default()
    }
}

async fn no_change_success(
    state: &Arc<AppState>,
    job: &CronJob,
    ctx: &RunContext<'_>,
) -> RunOutcome {
    suppressed_success(state, job, ctx, "monitor output unchanged").await
}

async fn cancelled_outcome(
    state: &Arc<AppState>,
    job: &CronJob,
    ctx: &RunContext<'_>,
    partial: Option<String>,
    files: &[StoredFile],
) -> RunOutcome {
    let cron = state.cron.clone();
    let partial = partial
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());
    let delivery = match partial.as_deref() {
        Some(text) => {
            let body = response_body(state, job, &format!("{text}\n\n[cancelled]"));
            Some(
                notifications::deliver_cron(state, job, ctx.execution_id, &body, files, false)
                    .await,
            )
        }
        None => None,
    };
    if let Err(err) = save_output(
        state,
        job,
        "cancelled",
        "",
        partial.as_deref().unwrap_or("[cancelled]"),
        false,
    ) {
        log::warn!("保存 cron 输出失败（{}）: {err:#}", job.id);
    }
    let stamp = RunStamp {
        success: false,
        manual: ctx.manual,
        ladder_rung: ctx.ladder_rung,
        cancelled: true,
        error: Some("cancelled"),
        delivery_error: delivery.as_ref().and_then(|outcome| outcome.error()),
    };
    let _ = jobs::mark_job_run(&cron.jobs, &job.id, stamp);
    RunOutcome {
        success: false,
        error: Some("cancelled".to_string()),
        detail: Some("run cancelled".to_string()),
        delivery_outcome: delivery.map(|outcome| outcome.label().to_string()),
        result_text: partial,
        cancelled: true,
        files: files.to_vec(),
    }
}

async fn handle_agent_response(
    state: &Arc<AppState>,
    job: &CronJob,
    ctx: &RunContext<'_>,
    prompt: &str,
    text: &str,
    session: Option<&Arc<Session>>,
    files: &[StoredFile],
) -> RunOutcome {
    match classify_response(text) {
        ResponseKind::Failure(evidence) => {
            fail_with_notice(
                state,
                job,
                evidence,
                "agent reported failure",
                ctx,
                session,
                files,
            )
            .await
        }
        ResponseKind::Silent => {
            if let Err(err) = save_output(state, job, "agent", prompt, "[SILENT]", false) {
                log::warn!("保存 cron 输出失败（{}）: {err:#}", job.id);
            }
            let stamp = RunStamp {
                success: true,
                manual: ctx.manual,
                ladder_rung: ctx.ladder_rung,
                cancelled: false,
                error: None,
                delivery_error: None,
            };
            finish_run(state, job, ctx.execution_id, stamp).await;
            RunOutcome {
                success: true,
                delivery_outcome: Some(DeliveryOutcome::Skipped.label().to_string()),
                detail: Some("agent answered with a silence token".to_string()),
                ..RunOutcome::default()
            }
        }
        ResponseKind::Report(content) => {
            if let Err(err) = save_output(state, job, "agent", prompt, &content, true) {
                log::warn!("保存 cron 输出失败（{}）: {err:#}", job.id);
            }
            let body = response_body(state, job, &content);
            let delivery =
                notifications::deliver_cron(state, job, ctx.execution_id, &body, files, false)
                    .await;
            let stamp = RunStamp {
                success: true,
                manual: ctx.manual,
                ladder_rung: ctx.ladder_rung,
                cancelled: false,
                error: None,
                delivery_error: delivery.error(),
            };
            finish_run(state, job, ctx.execution_id, stamp).await;
            RunOutcome {
                success: true,
                delivery_outcome: Some(delivery.label().to_string()),
                detail: Some(format!("agent run ({})", ctx.source)),
                result_text: Some(content),
                ..RunOutcome::default()
            }
        }
    }
}

async fn fail_with_notice(
    state: &Arc<AppState>,
    job: &CronJob,
    error: impl Into<String>,
    detail: &str,
    ctx: &RunContext<'_>,
    session: Option<&Arc<Session>>,
    files: &[StoredFile],
) -> RunOutcome {
    let cron = state.cron.clone();
    let error = error.into();
    let touched_model = session.is_some_and(|session| {
        session
            .messages_snapshot()
            .iter()
            .any(|message| matches!(message.role.as_str(), "assistant" | "tool"))
    });

    // Only agent failures park the job, and only when nothing reached the model.
    let mut retry_parked = false;
    let mut quota_note = None;
    let mut retry_plan = None;
    let mut hold_plan = None;
    if !ctx.manual {
        if let Some(seconds) = retry::quota_hold_seconds(&error) {
            let zone = job_zone(job, cron.zone());
            if let Some((until, next)) = retry::quota_hold_plan(&job.schedule, seconds, zone) {
                quota_note = Some(format!("Provider usage window closed; held until {until}."));
                hold_plan = Some((until, next));
            }
        } else if !touched_model
            && cron.cfg.retry_unreachable
            && let Some(cause) = retry::classify_failure(&error, session.map(|s| s.as_ref()))
        {
            let attempt = job
                .unreachable_retry
                .as_ref()
                .map(|retry| retry.attempt.saturating_add(1))
                .unwrap_or(1);
            let zone = job_zone(job, cron.zone());
            if let Some((retry_state, at)) = retry::plan_retry(job, cause, attempt, zone) {
                retry_plan = Some((retry_state, at));
                retry_parked = true;
            }
        }
    }
    if touched_model {
        let _ = jobs::set_retry_state(&cron.jobs, &job.id, None, None);
        let _ = jobs::set_quota_hold(&cron.jobs, &job.id, None, None, None);
    }

    // Failure notices are de-duplicated by incident signature.
    let action = cron
        .store
        .upsert_incident(&job.id, &error, cron.repeat_alert_after(), retry_parked)
        .await
        .unwrap_or(IncidentAction::Silent);
    let streak = cron
        .jobs
        .get(&job.id)
        .ok()
        .flatten()
        .map(|current| current.failure_streak.saturating_add(1))
        .unwrap_or(1);
    let mut delivery = None;
    if action == IncidentAction::Alert && !retry_parked {
        let text = notifications::failure_text(
            job,
            &error,
            streak,
            cron.cfg.failure_nudge_threshold,
            quota_note.as_deref(),
        );
        let body = response_body(state, job, &text);
        delivery = Some(
            notifications::deliver_cron(state, job, ctx.execution_id, &body, files, true).await,
        );
    }

    let stamp = RunStamp {
        success: false,
        manual: ctx.manual,
        ladder_rung: ctx.ladder_rung,
        cancelled: false,
        error: Some(&error),
        delivery_error: delivery.as_ref().and_then(|outcome| outcome.error()),
    };
    let _ = jobs::mark_job_run(&cron.jobs, &job.id, stamp);
    if let Some((retry_state, at)) = retry_plan {
        let _ = jobs::set_retry_state(&cron.jobs, &job.id, Some(retry_state), Some(at));
    }
    if let Some((until, next)) = hold_plan {
        let _ = jobs::set_quota_hold(
            &cron.jobs,
            &job.id,
            Some(until),
            job.schedule.expr().map(ToString::to_string),
            Some(next),
        );
    }

    if let Err(err) = save_output(
        state,
        job,
        "failed",
        "",
        &format!("[failed] {error}"),
        false,
    ) {
        log::warn!("保存 cron 输出失败（{}）: {err:#}", job.id);
    }
    RunOutcome {
        success: false,
        error: Some(error),
        detail: Some(detail.to_string()),
        delivery_outcome: delivery.map(|outcome| outcome.label().to_string()),
        result_text: None,
        cancelled: false,
        files: files.to_vec(),
    }
}

async fn finish_run(state: &Arc<AppState>, job: &CronJob, execution_id: &str, stamp: RunStamp<'_>) {
    let cron = state.cron.clone();
    if let Err(err) = jobs::mark_job_run(&cron.jobs, &job.id, stamp) {
        log::warn!("记录 cron 运行结果失败（{}）: {err:#}", job.id);
    }
    if stamp.success {
        if let Some(error) = stamp.delivery_error {
            // The run itself succeeded; only the delivery is failing. Keep
            // run-failure incidents resolved but dedupe delivery-failure alerts
            // through their own incident type.
            if let Err(err) = cron
                .store
                .close_incidents_for_job_type(&job.id, Some("run_failure"))
                .await
            {
                log::warn!("关闭 cron 运行 incident 失败（{}）: {err:#}", job.id);
            }
            let action = cron
                .store
                .upsert_delivery_incident(&job.id, error, cron.repeat_alert_after())
                .await
                .unwrap_or(IncidentAction::Silent);
            if action == IncidentAction::Alert {
                // Never echo raw transport errors into chat: they can contain
                // the Telegram bot token URL. Details stay in logs/output.
                log::warn!("cron 结果投递失败（{}）: {error}", job.id);
                let text = format!(
                    "cron 任务「{}」结果投递失败，请检查投递配置或网络后重试。",
                    job.name
                );
                if let Err(err) = save_output(state, job, "delivery_failure", "", &text, false) {
                    log::warn!("保存 cron 投递失败记录失败（{}）: {err:#}", job.id);
                }
                let body = response_body(state, job, &text);
                let outcome =
                    notifications::deliver_cron(state, job, execution_id, &body, &[], true).await;
                if let Some(error) = outcome.error() {
                    log::warn!("cron 投递失败告警也失败（{}）: {error}", job.id);
                }
            }
        } else if let Err(err) = cron.store.close_incidents_for_job(&job.id).await {
            log::warn!("关闭 cron incident 失败（{}）: {err:#}", job.id);
        }
    }
}

fn commit_monitor(state: &Arc<AppState>, job: &CronJob, pending: &PendingMonitor) {
    if let Err(err) = persist_monitor(state, job, &pending.snapshot, &pending.outcome) {
        log::warn!("保存 monitor 状态失败（{}）: {err:#}", job.id);
    } else if pending.outcome.first_run {
        log::debug!("已记录定时任务 {} 的 monitor 基线", job.id);
    }
}

fn persist_monitor(
    state: &Arc<AppState>,
    job: &CronJob,
    snapshot: &Path,
    outcome: &MonitorOutcome,
) -> Result<()> {
    if let Some(parent) = snapshot.parent() {
        std::fs::create_dir_all(parent)?;
    }
    crate::paths::write_private(snapshot, outcome.output.as_bytes())?;
    let changed_at = chrono::Utc::now().to_rfc3339();
    jobs::set_monitor_state(
        &state.cron.jobs,
        &job.id,
        MonitorState {
            last_output_hash: outcome.hash.clone(),
            last_changed_at: changed_at,
        },
    )
}

fn load_context(state: &Arc<AppState>, job: &CronJob) -> (Vec<(String, String)>, Option<String>) {
    let cron = state.cron.clone();
    let output_root = output_root(&state.paths);
    let all = cron.jobs.all().unwrap_or_default();
    let mut context = Vec::new();
    let mut previous_output = None;
    for source in &job.context_from {
        let resolved = if source == "self" || source == &job.id {
            Some(job.clone())
        } else {
            all.iter()
                .find(|other| &other.id == source || &other.name == source)
                .cloned()
        };
        let Some(upstream) = resolved else {
            continue;
        };
        if source == "self" || source == &job.id {
            // Same fallback as other sources: a legacy pointer may still name a
            // failed or delivery-failure record, or the file may have been
            // removed by output retention.
            previous_output = upstream
                .last_output_path
                .as_deref()
                .and_then(|path| read_report(Path::new(path)))
                .or_else(|| {
                    latest_own_output(&output_root, &job.id).and_then(|path| read_report(&path))
                });
            continue;
        }
        // The pointer can be stale (deleted by retention, or left on a failed
        // record by an older version); fall back to the newest usable report.
        let report = upstream
            .last_output_path
            .as_deref()
            .and_then(|path| read_report(Path::new(path)))
            .or_else(|| {
                latest_own_output(&output_root, &upstream.id).and_then(|path| read_report(&path))
            });
        if let Some(text) = report {
            context.push((upstream.name.clone(), text));
        }
    }
    if job.continuity && previous_output.is_none() {
        previous_output =
            latest_own_output(&output_root, &job.id).and_then(|path| read_report(&path));
    }
    (context, previous_output)
}

/// Extract the response body of a stored run only when the document is a
/// completed report. Failure, cancellation, silence, `no_change` and
/// delivery-failure records are never injected as previous output, including
/// legacy documents that older versions wrote under the `agent` mode.
fn publishable_response(mode: &str, response: &str) -> Option<String> {
    if !matches!(mode, "agent" | "no_agent") {
        return None;
    }
    let trimmed = response.trim();
    if trimmed.is_empty() {
        return None;
    }
    if mode == "agent"
        && (trimmed.starts_with("[failed]")
            || trimmed.starts_with("[cancelled]")
            || trimmed.starts_with("[SILENT]")
            || trimmed.starts_with("[CRON_FAILURE]"))
    {
        return None;
    }
    Some(response.to_string())
}

fn read_report(path: &Path) -> Option<String> {
    let document = std::fs::read_to_string(path).ok()?;
    let mode = document
        .lines()
        .find_map(|line| line.strip_prefix("**Mode:** "))
        .map(str::trim)?;
    let response = read_response_section(path).ok()?;
    publishable_response(mode, &response)
}

fn latest_own_output(output_root: &Path, job_id: &str) -> Option<PathBuf> {
    let dir = output_root.join(job_id);
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("md"))
        .collect();
    files.sort();
    files
        .into_iter()
        .rev()
        .find(|path| read_report(path).is_some())
}

/// Tool subset for a cron session: job selection, minus clarify.
pub fn resolve_job_toolsets(job: &CronJob) -> Option<Vec<String>> {
    let base: Vec<String> = match job.enabled_toolsets.as_deref() {
        Some(names) => names.to_vec(),
        None => toolsets::names()
            .into_iter()
            .map(ToString::to_string)
            .collect(),
    };
    let filtered = base
        .into_iter()
        .filter(|name| {
            if name == "clarify" {
                // Cron turns have no surface that can answer a question.
                return false;
            }
            true
        })
        .collect::<Vec<_>>();
    Some(filtered)
}

enum TurnEnd {
    Completed(String),
    Interrupted(Option<String>),
    Failed(String),
    TimedOut(u64),
}

struct DriveOutcome {
    end: TurnEnd,
    files: Vec<StoredFile>,
}

async fn drive_turn(
    session: &Arc<Session>,
    rx: &mut tokio::sync::broadcast::Receiver<TurnEvent>,
    inactivity: Option<std::time::Duration>,
    turn_cancel: &CancellationToken,
    cancel: &CancellationToken,
) -> DriveOutcome {
    let mut streamed = String::new();
    let mut files: Vec<StoredFile> = Vec::new();
    let message_id = loop {
        if cancel.is_cancelled() {
            turn_cancel.cancel();
            return DriveOutcome {
                end: TurnEnd::Interrupted(partial_text(&streamed)),
                files,
            };
        }
        let received = match inactivity {
            Some(limit) => {
                let limit_secs = limit.as_secs();
                match tokio::time::timeout(limit, rx.recv()).await {
                    Ok(event) => event,
                    Err(_) => {
                        turn_cancel.cancel();
                        return DriveOutcome {
                            end: TurnEnd::TimedOut(limit_secs),
                            files,
                        };
                    }
                }
            }
            None => rx.recv().await,
        };
        let event = match received {
            Ok(event) => event,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                // The final text is read from the message table, so a lagged
                // delta never loses the answer.
                log::warn!("cron 事件流落后，丢弃 {missed} 条增量");
                continue;
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                return DriveOutcome {
                    end: TurnEnd::Failed("cron 回合事件通道关闭".to_string()),
                    files,
                };
            }
        };
        match event {
            TurnEvent::Text { text, .. } => streamed.push_str(&text),
            TurnEvent::FileSent { file, .. } => {
                if !files.iter().any(|existing| existing.id == file.id) {
                    files.push(file);
                }
            }
            TurnEvent::Completed { message_id, .. } => break message_id,
            TurnEvent::Interrupted { reason, .. } => {
                return DriveOutcome {
                    end: TurnEnd::Interrupted(partial_text(&streamed).or(Some(reason))),
                    files,
                };
            }
            TurnEvent::Failed { error, .. } => {
                return DriveOutcome {
                    end: TurnEnd::Failed(error),
                    files,
                };
            }
            _ => {}
        }
    };

    let messages = session.messages_snapshot();
    let text = messages
        .iter()
        .find(|message| message.id == message_id)
        .map(|message| message.content.clone())
        .or_else(|| {
            messages
                .iter()
                .rev()
                .find(|message| message.role == "assistant" && message.tool_calls.is_none())
                .map(|message| message.content.clone())
        })
        .unwrap_or(streamed);
    DriveOutcome {
        end: TurnEnd::Completed(text),
        files,
    }
}

fn response_body(state: &Arc<AppState>, job: &CronJob, content: &str) -> String {
    if job.wraps_response(&state.cron.cfg) {
        notifications::wrap_response(job, content)
    } else {
        content.trim().to_string()
    }
}

fn partial_text(streamed: &str) -> Option<String> {
    let trimmed = streamed.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn last_assistant_text(session: &Arc<Session>) -> Option<String> {
    session
        .messages_snapshot()
        .into_iter()
        .rev()
        .find(|message| message.role == "assistant" && !message.content.trim().is_empty())
        .map(|message| message.content.clone())
}

#[derive(Debug, PartialEq, Eq)]
pub enum ResponseKind {
    Report(String),
    Silent,
    Failure(String),
}

pub fn classify_response(text: &str) -> ResponseKind {
    let trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix("[CRON_FAILURE]") {
        let evidence = rest.trim();
        return ResponseKind::Failure(if evidence.is_empty() {
            "cron job reported failure".to_string()
        } else {
            evidence.to_string()
        });
    }
    if trimmed == "[SILENT]" {
        return ResponseKind::Silent;
    }
    ResponseKind::Report(trimmed.to_string())
}

fn save_output(
    state: &Arc<AppState>,
    job: &CronJob,
    mode: &str,
    prompt: &str,
    response: &str,
    publish: bool,
) -> Result<PathBuf> {
    let dir = output_root(&state.paths).join(&job.id);
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("创建 cron 输出目录失败: {}", dir.display()))?;
    let name = format!("{}.md", chrono::Local::now().format("%Y%m%d-%H%M%S-%3f"));
    let path = dir.join(name);
    let document = format!(
        "# Cron Job: {name}\n\n**Job ID:** {id}\n**Run Time:** {run_time}\n**Mode:** {mode}\n\n**Prompt Characters:** {prompt_chars}\n## Prompt\n\n{prompt}\n\n**Response Characters:** {response_chars}\n## Response\n\n{response}\n",
        name = job.name,
        id = job.id,
        run_time = chrono::Utc::now().to_rfc3339(),
        prompt_chars = prompt.chars().count(),
        response_chars = response.chars().count(),
    );
    crate::paths::write_private(&path, document.as_bytes())
        .with_context(|| format!("写入 cron 输出失败: {}", path.display()))?;
    if publish && let Err(err) = jobs::set_last_output(&state.cron.jobs, &job.id, &path) {
        log::warn!("记录 last_output_path 失败（{}）: {err:#}", job.id);
    }
    if let Err(err) = crate::cron::store::prune_output_dir(&dir, state.cron.cfg.output_retention) {
        log::warn!("清理 cron 输出失败（{}）: {err:#}", job.id);
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_and_failure_markers() {
        assert_eq!(classify_response("[SILENT]"), ResponseKind::Silent);
        assert_eq!(classify_response("  [SILENT]\n"), ResponseKind::Silent);
        assert_eq!(
            classify_response("silent"),
            ResponseKind::Report("silent".to_string()),
            "silence must be the exact bracketed token"
        );
        assert_eq!(
            classify_response("[silent]"),
            ResponseKind::Report("[silent]".to_string()),
            "silence token is case-sensitive"
        );
        assert_eq!(
            classify_response("NO_REPLY"),
            ResponseKind::Report("NO_REPLY".to_string())
        );
        assert_eq!(
            classify_response("no reply"),
            ResponseKind::Report("no reply".to_string())
        );
        assert_eq!(
            classify_response("[SILENT]\nshould not happen"),
            ResponseKind::Report("[SILENT]\nshould not happen".to_string()),
            "silence must be the entire response"
        );
        assert_eq!(
            classify_response("all quiet\nNO_REPLY"),
            ResponseKind::Report("all quiet\nNO_REPLY".to_string())
        );
        assert_eq!(
            classify_response("[CRON_FAILURE]\nboom"),
            ResponseKind::Failure("boom".to_string())
        );
        assert_eq!(
            classify_response("[CRON_FAILURE]"),
            ResponseKind::Failure("cron job reported failure".to_string())
        );
        assert_eq!(
            classify_response("report body"),
            ResponseKind::Report("report body".to_string())
        );
    }

    #[test]
    fn cron_toolsets_drop_chat_surfaces_and_keep_agent_cron() {
        let mut job = test_job();

        let tools = resolve_job_toolsets(&job).unwrap();
        assert!(tools.iter().any(|name| name == "cronjob"), "{tools:?}");
        assert!(tools.iter().any(|name| name == "messaging"), "{tools:?}");
        assert!(!tools.iter().any(|name| name == "clarify"), "{tools:?}");
        assert!(tools.iter().any(|name| name == "file"), "{tools:?}");

        job.enabled_toolsets = Some(vec!["file".to_string()]);
        let tools = resolve_job_toolsets(&job).unwrap();
        assert_eq!(tools, vec!["file".to_string()]);

        job.enabled_toolsets = Some(Vec::new());
        let tools = resolve_job_toolsets(&job).unwrap();
        assert!(tools.is_empty(), "explicit empty stays empty");
    }

    fn test_job() -> CronJob {
        CronJob {
            id: "job-1".to_string(),
            name: "watch".to_string(),
            prompt: "p".to_string(),
            skills: Vec::new(),
            skill: None,
            schedule: crate::cron::schedule::parse_schedule(
                "every 5m",
                crate::cron::schedule::JobZone::Local,
            )
            .unwrap(),
            legacy_schedule: None,
            schedule_display: "every 5m".to_string(),
            repeat: Default::default(),
            enabled: true,
            state: "scheduled".to_string(),
            paused_at: None,
            paused_reason: None,
            created_at: String::new(),
            next_run_at: None,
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
            timezone: None,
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
}
