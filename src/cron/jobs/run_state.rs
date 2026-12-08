use anyhow::{Context, Result, bail};
use std::path::Path;

use crate::cron::schedule::compute_next_run;

use super::record::{CronJob, FailureStamp, MonitorState, RetryState, job_zone};
use super::store::Jobs;

/// Result of a finished run, as recorded on the job.
#[derive(Debug, Clone, Copy)]
pub struct RunStamp<'a> {
    pub success: bool,
    pub manual: bool,
    pub ladder_rung: bool,
    /// The run was cancelled: not a failure, so no streak or incident change.
    pub cancelled: bool,
    pub error: Option<&'a str>,
    pub delivery_error: Option<&'a str>,
}

/// Record a run outcome and recompute the next run.
pub fn mark_job_run(jobs: &Jobs, id: &str, stamp: RunStamp<'_>) -> Result<CronJob> {
    let now = chrono::Utc::now();
    let now_text = now.to_rfc3339();
    jobs.update(|all| {
        let job = all
            .iter_mut()
            .find(|job| job.id == id)
            .with_context(|| format!("未找到 cron 任务: {id}"))?;
        job.last_run_at = Some(now_text.clone());
        job.last_delivery_error = stamp.delivery_error.map(ToString::to_string);
        if stamp.cancelled {
            job.last_status = Some("cancelled".to_string());
            job.last_error = None;
        } else {
            match (stamp.success, stamp.delivery_error) {
                // The run produced output but the channel rejected it: the job itself
                // is healthy, so the failure streak is untouched.
                (true, Some(_)) => {
                    job.last_status = Some("delivery_failed".to_string());
                }
                (true, None) => {
                    job.last_status = Some("ok".to_string());
                    job.last_error = None;
                    job.failure_streak = 0;
                }
                // A failed run stays a run failure even if its notice also failed.
                (false, _) => {
                    job.last_status = Some("error".to_string());
                    job.last_error = stamp.error.map(ToString::to_string);
                    job.failure_streak = job.failure_streak.saturating_add(1);
                    job.last_failure = Some(FailureStamp {
                        at: now_text.clone(),
                        detail: stamp.error.unwrap_or("unknown error").to_string(),
                    });
                }
            }
        }
        if stamp.success {
            job.unreachable_retry = None;
            job.quota_hold_until = None;
            job.quota_hold_cron_expr = None;
        }
        if !stamp.manual && !stamp.ladder_rung {
            job.repeat.completed = job.repeat.completed.saturating_add(1);
        }

        if !stamp.manual {
            let zone = job_zone(job, jobs.default_zone());
            job.next_run_at =
                compute_next_run(&job.schedule, job.last_run_at.as_deref(), zone).unwrap_or(None);
            if job.repeat.exhausted() || job.next_run_at.is_none() {
                job.enabled = false;
                job.state = "completed".to_string();
                job.next_run_at = None;
            }
        }
        Ok(job.clone())
    })
}

/// Advance the next run before dispatch; skips jobs edited since the scan.
pub fn advance_next_runs(
    jobs: &Jobs,
    expected: &[(String, String, String)],
) -> Result<Vec<String>> {
    let now_text = chrono::Utc::now().to_rfc3339();
    jobs.update(|all| {
        let mut skipped = Vec::new();
        for (id, next_run_at, fingerprint) in expected {
            let Some(job) = all.iter_mut().find(|job| job.id == *id) else {
                continue;
            };
            let unchanged = job.next_run_at.as_deref() == Some(next_run_at.as_str())
                && job.schedule.fingerprint() == *fingerprint;
            if !unchanged {
                skipped.push(id.clone());
                continue;
            }
            let zone = job_zone(job, jobs.default_zone());
            job.next_run_at =
                compute_next_run(&job.schedule, Some(&now_text), zone).unwrap_or(None);
        }
        Ok(skipped)
    })
}

/// Claim a one-shot dispatch slot. Returns false when the repeat limit is spent.
pub fn claim_dispatch(jobs: &Jobs, id: &str) -> Result<bool> {
    jobs.update(|all| {
        let Some(job) = all.iter_mut().find(|job| job.id == id) else {
            bail!("未找到 cron 任务: {id}");
        };
        if !job.schedule.is_once() {
            return Ok(true);
        }
        let Some(times) = job.repeat.times else {
            return Ok(true);
        };
        if job.repeat.completed >= times {
            job.enabled = false;
            job.state = "completed".to_string();
            job.next_run_at = None;
            return Ok(false);
        }
        job.repeat.completed = job.repeat.completed.saturating_add(1);
        Ok(true)
    })
}

/// Persist the monitor baseline (hash + snapshot) before an agent run.
/// Record a dispatch-time failure without touching the run counters.
pub fn record_dispatch_error(jobs: &Jobs, id: &str, error: &str) -> Result<()> {
    jobs.update(|all| {
        if let Some(job) = all.iter_mut().find(|job| job.id == id) {
            job.last_error = Some(error.to_string());
        }
        Ok(())
    })
}

pub fn set_monitor_state(jobs: &Jobs, id: &str, state: MonitorState) -> Result<()> {
    jobs.update(|all| {
        if let Some(job) = all.iter_mut().find(|job| job.id == id) {
            job.monitor_state = Some(state);
        }
        Ok(())
    })
}

pub fn set_last_output(jobs: &Jobs, id: &str, path: &Path) -> Result<()> {
    jobs.update(|all| {
        if let Some(job) = all.iter_mut().find(|job| job.id == id) {
            job.last_output_path = Some(path.display().to_string());
        }
        Ok(())
    })
}

pub fn set_retry_state(
    jobs: &Jobs,
    id: &str,
    retry: Option<RetryState>,
    next_run_at: Option<String>,
) -> Result<()> {
    jobs.update(|all| {
        if let Some(job) = all.iter_mut().find(|job| job.id == id) {
            job.unreachable_retry = retry;
            if let Some(next) = next_run_at {
                job.next_run_at = Some(next);
            }
        }
        Ok(())
    })
}

pub fn set_quota_hold(
    jobs: &Jobs,
    id: &str,
    until: Option<String>,
    expr: Option<String>,
    next_run_at: Option<String>,
) -> Result<()> {
    jobs.update(|all| {
        if let Some(job) = all.iter_mut().find(|job| job.id == id) {
            job.quota_hold_until = until;
            job.quota_hold_cron_expr = expr;
            if let Some(next) = next_run_at {
                job.next_run_at = Some(next);
            }
        }
        Ok(())
    })
}
