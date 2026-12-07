//! `cronjob_manage`: agent-facing cron administration.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::cron::jobs::{self, JobPatch, NewJob};
use crate::cron::service::CronTrigger;
use crate::tools::{ToolRuntime, parse_args, tool_error, tool_ok};

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct CronJobArgs {
    /// One of: create, list, update, pause, resume, remove, run, cancel.
    pub action: String,
    /// Job id (or a unique job name) for update/pause/resume/remove/run/cancel.
    #[serde(default)]
    pub job_id: Option<String>,
    /// Schedule: 5-field cron, `30m`, `every 2h`, `in 30m`, ISO time, or `every monday 9am`.
    #[serde(default)]
    pub schedule: Option<String>,
    /// The task prompt executed on every run.
    #[serde(default)]
    pub prompt: Option<String>,
    /// Display name; defaults to the prompt's first line.
    #[serde(default)]
    pub name: Option<String>,
    /// How many runs before the job completes; 0 or negative means forever.
    #[serde(default)]
    pub repeat: Option<i64>,
    /// `telegram` (whitelisted chat) or `local` (saved only). Omit for the default.
    #[serde(default)]
    pub deliver: Option<String>,
    /// Where failure notices go: `telegram` or `local`. Omit to follow `deliver`.
    #[serde(default)]
    pub failure_deliver: Option<String>,
    /// Skills injected into the prompt, in order.
    #[serde(default)]
    pub skills: Option<Vec<String>>,
    /// Run missed periods once after downtime instead of only booking them.
    #[serde(default)]
    pub catch_up: Option<bool>,
    /// `on`, `off`, or `inherit` (inherit = use the global setting).
    #[serde(default)]
    pub wrap_response: Option<String>,
    /// Script to run before the agent; its output is injected into the prompt.
    #[serde(default)]
    pub script: Option<String>,
    /// Run only the script and deliver its stdout (no agent).
    #[serde(default)]
    pub no_agent: Option<bool>,
    /// Watch a URL (http/https) or a script; the agent runs only when output changes.
    #[serde(default)]
    pub monitor: Option<String>,
    /// Job ids whose latest output is injected as context.
    #[serde(default)]
    pub context_from: Option<Vec<String>>,
    /// Include this job's own previous output in the prompt.
    #[serde(default)]
    pub continuity: Option<bool>,
    /// Toolset names to enable; omit for all tools, `[]` for none.
    #[serde(default)]
    pub enabled_toolsets: Option<Vec<String>>,
    /// Reset enabled_toolsets to the default (all tools).
    #[serde(default)]
    pub clear_enabled_toolsets: Option<bool>,
    /// Absolute working directory for the run.
    #[serde(default)]
    pub workdir: Option<String>,
    /// IANA timezone for the schedule.
    #[serde(default)]
    pub timezone: Option<String>,
    /// Create the job paused, or pause it on update.
    #[serde(default)]
    pub paused: Option<bool>,
    /// Why the job is paused.
    #[serde(default)]
    pub paused_reason: Option<String>,
    /// Pause reason shorthand.
    #[serde(default)]
    pub reason: Option<String>,
    /// Include completed/disabled jobs in `list` (default true).
    #[serde(default)]
    pub include_disabled: Option<bool>,
}

pub async fn cronjob_manage(runtime: &ToolRuntime, args: Value) -> String {
    let args = match parse_args::<CronJobArgs>(args) {
        Ok(args) => args,
        Err(err) => return tool_error(err),
    };
    let cron = runtime.cron.clone();
    let telegram_enabled = cron.telegram.enabled();
    match args.action.as_str() {
        "create" => {
            let Some(schedule) = args
                .schedule
                .clone()
                .filter(|value| !value.trim().is_empty())
            else {
                return tool_error("create 需要 schedule");
            };
            let new = NewJob {
                name: args.name.clone(),
                schedule,
                prompt: args.prompt.clone(),
                skills: args.skills.clone().unwrap_or_default(),
                deliver: args.deliver.clone(),
                failure_deliver: args.failure_deliver.clone(),
                repeat: args.repeat,
                catch_up: args.catch_up,
                wrap_response: match parse_wrap(args.wrap_response.as_deref()) {
                    Ok(wrap) => wrap.flatten(),
                    Err(err) => return tool_error(err),
                },
                script: args.script.clone(),
                no_agent: args.no_agent.unwrap_or(false),
                monitor: args.monitor.clone(),
                context_from: args.context_from.clone().unwrap_or_default(),
                continuity: args.continuity.unwrap_or(false),
                enabled_toolsets: args.enabled_toolsets.clone(),
                workdir: args.workdir.clone(),
                timezone: args.timezone.clone(),
                grace_minutes: None,
                paused: args.paused.unwrap_or(false),
                paused_reason: args.paused_reason.clone().or_else(|| args.reason.clone()),
                interpreter: None,
            };
            match jobs::create_job(&cron.jobs, telegram_enabled, new) {
                Ok(job) => tool_ok(json!({"job": jobs::public_job(&job)})),
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        "list" => match cron.jobs.all() {
            Ok(all) => {
                let include_disabled = args.include_disabled.unwrap_or(true);
                let rows: Vec<Value> = all
                    .iter()
                    .filter(|job| {
                        include_disabled
                            || matches!(job.effective_state(), "scheduled" | "paused" | "error")
                    })
                    .map(jobs::public_job)
                    .collect();
                tool_ok(json!({"jobs": rows}))
            }
            Err(err) => tool_error(format!("{err:#}")),
        },
        "update" => {
            let Some(target) = args.job_id.clone() else {
                return tool_error("update 需要 job_id");
            };
            let wrap_response = match args.wrap_response.as_deref() {
                Some(value) => match parse_wrap(Some(value)) {
                    Ok(wrap) => wrap,
                    Err(err) => return tool_error(err),
                },
                None => None,
            };
            let patch = JobPatch {
                name: args.name.clone(),
                prompt: args.prompt.clone(),
                schedule: args.schedule.clone(),
                skills: args.skills.clone(),
                deliver: args.deliver.clone(),
                failure_deliver: args.failure_deliver.clone(),
                repeat: args.repeat,
                catch_up: args.catch_up,
                wrap_response,
                script: args.script.clone(),
                no_agent: args.no_agent,
                monitor: args.monitor.clone(),
                context_from: args.context_from.clone(),
                continuity: args.continuity,
                enabled_toolsets: args.enabled_toolsets.clone(),
                clear_enabled_toolsets: args.clear_enabled_toolsets.unwrap_or(false),
                workdir: args.workdir.clone(),
                timezone: args.timezone.clone(),
                grace_minutes: None,
                paused: args.paused,
                paused_reason: args.paused_reason.clone().or_else(|| args.reason.clone()),
                run_at: None,
            };
            match jobs::update_job(&cron.jobs, telegram_enabled, &target, patch) {
                Ok(job) => tool_ok(json!({"job": jobs::public_job(&job)})),
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        "pause" => {
            let Some(target) = args.job_id.clone() else {
                return tool_error("pause 需要 job_id");
            };
            let reason = args.reason.clone().or_else(|| args.paused_reason.clone());
            match jobs::pause_job(&cron.jobs, &target, reason) {
                Ok(job) => tool_ok(json!({"job": jobs::public_job(&job)})),
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        "resume" => {
            let Some(target) = args.job_id.clone() else {
                return tool_error("resume 需要 job_id");
            };
            match jobs::resume_job(&cron.jobs, &target) {
                Ok(job) => tool_ok(json!({"job": jobs::public_job(&job)})),
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        "remove" => {
            let Some(target) = args.job_id.clone() else {
                return tool_error("remove 需要 job_id");
            };
            let removed = match cron.jobs.resolve(&target) {
                Ok(job) => job,
                Err(err) => return tool_error(format!("{err:#}")),
            };
            if cron.is_running(&removed.id) {
                cron.cancel_and_wait(&removed.id, std::time::Duration::from_secs(5))
                    .await;
            }
            match jobs::remove_job(&cron.jobs, &removed.id) {
                Ok(job) => {
                    let _ = cron.store.delete_notepad(&job.id).await;
                    tool_ok(json!({"removed": job.id}))
                }
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        "run" => {
            let Some(target) = args.job_id.clone() else {
                return tool_error("run 需要 job_id");
            };
            let job = match cron.jobs.resolve(&target) {
                Ok(job) => job,
                Err(err) => return tool_error(format!("{err:#}")),
            };
            if job.is_completed() {
                return tool_error("job is completed; create a new job");
            }
            if cron.is_running(&job.id) {
                return tool_error("job is already running");
            }
            let trigger = CronTrigger {
                job_id: job.id.clone(),
                prompt: args.prompt.clone(),
                source: "tool".to_string(),
                notify_session: Some((runtime.session.id.clone(), runtime.origin.clone())),
            };
            match cron.trigger_tx.send(trigger) {
                Ok(()) => tool_ok(json!({"status": "started", "job_id": job.id})),
                Err(_) => tool_error("cron scheduler unavailable"),
            }
        }
        "cancel" => {
            let Some(target) = args.job_id.clone() else {
                return tool_error("cancel 需要 job_id");
            };
            let job = match cron.jobs.resolve(&target) {
                Ok(job) => job,
                Err(err) => return tool_error(format!("{err:#}")),
            };
            let cancelled = cron.cancel(&job.id);
            tool_ok(json!({"ok": cancelled, "job_id": job.id}))
        }
        other => tool_error(format!(
            "未知 cronjob action: {other}（可用: create, list, update, pause, resume, remove, run, cancel）"
        )),
    }
}

/// Parse `on`/`off`/`inherit` into an optional override.
fn parse_wrap(value: Option<&str>) -> Result<Option<Option<bool>>, String> {
    match value.map(str::trim).filter(|value| !value.is_empty()) {
        None => Ok(None),
        Some(value) => match value.to_ascii_lowercase().as_str() {
            "on" | "true" | "yes" => Ok(Some(Some(true))),
            "off" | "false" | "no" => Ok(Some(Some(false))),
            "inherit" | "default" => Ok(Some(None)),
            other => Err(format!("wrap_response 只能是 on/off/inherit: {other}")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_parsing_accepts_three_states() {
        assert_eq!(parse_wrap(Some("on")).unwrap(), Some(Some(true)));
        assert_eq!(parse_wrap(Some("OFF")).unwrap(), Some(Some(false)));
        assert_eq!(parse_wrap(Some("inherit")).unwrap(), Some(None));
        assert_eq!(parse_wrap(None).unwrap(), None);
        assert!(parse_wrap(Some("maybe")).is_err());
    }
}
