use serde::Deserialize;
use serde_json::{Value, json};

use crate::channel::{ChannelKind, ChannelRoute, DeliveryTarget};
use crate::cron::jobs::{self, CronJob, JobPatch, NewJob};
use crate::cron::service::CronTrigger;
use crate::tools::{ToolRuntime, parse_args, tool_error, tool_ok};

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct CronJobArgs {
    /// One of: create, list, update, pause, resume, remove, run, cancel, status, runs,
    /// incidents, notepad, doctor, tick.
    ///
    /// Required fields by action: create requires `schedule` and at least one of
    /// `prompt`/`script`/`skills`; update/pause/resume/remove/run/cancel require
    /// `job_id`; notepad requires `job_id` (plus `key` for get/set/delete and
    /// `value` for set); runs takes an optional `job_id` (omit for all jobs in
    /// the current channel); incidents takes an optional `state` or `incident_id`;
    /// list/status/doctor/tick need no other fields.
    pub action: String,
    /// Job id or unique job name, scoped to the current channel. Required for
    /// update/pause/resume/remove/run/cancel/notepad; optional for runs (omit to
    /// list runs across all current-channel jobs) and incidents; ignored by
    /// list/status/doctor/tick.
    #[serde(default)]
    pub job_id: Option<String>,
    /// Schedule: 5-field or longer cron, interval (`30m`, `every 2h`), one-shot
    /// (`in 30m`, ISO date/time), or natural language (`every monday 9am`,
    /// `weekdays at 9am`). Required for create; omit on update to keep unchanged.
    #[serde(default)]
    pub schedule: Option<String>,
    /// Task prompt. create/update sets the stored prompt; run appends this text
    /// to the run prompt as Run Context (it does not replace the stored prompt).
    #[serde(default)]
    pub prompt: Option<String>,
    /// Display name; create defaults to the first skill, first prompt line, or
    /// script stem. Blank update values are ignored.
    #[serde(default)]
    pub name: Option<String>,
    /// Maximum runs before completion. Positive N stops after N runs; for
    /// recurring schedules 0, negative or omitted means unlimited (update clears
    /// the limit). One-shot schedules execute once: omit/0/negative are treated as
    /// 1, and a positive count cannot make them recur. Values above u32::MAX are
    /// rejected.
    #[serde(default)]
    pub repeat: Option<i64>,
    /// Delivery target: `webui` or `telegram`; must match the caller channel.
    /// create defaults to the caller channel; update omitted keeps the current
    /// target.
    #[serde(default)]
    pub deliver: Option<String>,
    /// Delivery target for failure notices: `webui` or `telegram`; must match
    /// the caller channel. Omit to follow `deliver`.
    #[serde(default)]
    pub failure_deliver: Option<String>,
    /// Skills injected into the run prompt in order. update omitted keeps the
    /// current list; `[]` clears it.
    #[serde(default)]
    pub skills: Option<Vec<String>>,
    /// Run missed periods once after downtime instead of only booking them.
    #[serde(default)]
    pub catch_up: Option<bool>,
    /// `on`, `off`, or `inherit` (inherit uses the default delivery wrapping).
    #[serde(default)]
    pub wrap_response: Option<String>,
    /// Path to a script run before the agent; its output is injected into the
    /// prompt. Must exist (absolute, or relative to the scripts directory). Empty
    /// string clears on update.
    #[serde(default)]
    pub script: Option<String>,
    /// Run only `script` and deliver its stdout (no agent); requires `script` and
    /// is mutually exclusive with `monitor`.
    #[serde(default)]
    pub no_agent: Option<bool>,
    /// Watch a URL (http/https) or a script path; the agent runs only when output
    /// changes. Only one source is allowed and a script must exist (absolute, or
    /// relative to the scripts directory). Mutually exclusive with `no_agent`;
    /// empty string clears on update.
    #[serde(default)]
    pub monitor: Option<String>,
    /// Job ids/names or `self` whose latest output is injected as context; must
    /// reference current-channel jobs (or this job/self) and not be ambiguous.
    #[serde(default)]
    pub context_from: Option<Vec<String>>,
    /// Include this job's own previous output in the prompt.
    #[serde(default)]
    pub continuity: Option<bool>,
    /// Toolset names to enable. create: omit = all tools, `[]` = no tools. update:
    /// omit = unchanged, `[]` = no tools (use `clear_enabled_toolsets=true` to
    /// restore all tools). Valid names: terminal, file, session, skills, memory,
    /// todo, vision, messaging, cronjob, delegation, clarify.
    #[serde(default)]
    pub enabled_toolsets: Option<Vec<String>>,
    /// update only: true resets `enabled_toolsets` to unset (all tools), taking
    /// precedence over `enabled_toolsets`; ignored on other actions.
    #[serde(default)]
    pub clear_enabled_toolsets: Option<bool>,
    /// Absolute existing working directory for the run; relative or missing paths
    /// are rejected. Empty string clears on update.
    #[serde(default)]
    pub workdir: Option<String>,
    /// IANA timezone name for the schedule (e.g. `Asia/Shanghai`); invalid names
    /// are rejected. Empty string clears on update.
    #[serde(default)]
    pub timezone: Option<String>,
    /// create: start paused. update: true pauses, false resumes (clears the pause
    /// reason and recomputes the next run); omitted keeps the current state.
    #[serde(default)]
    pub paused: Option<bool>,
    /// Pause reason (synonym of `reason`): used by create when `paused=true`, by
    /// update, and by pause.
    #[serde(default)]
    pub paused_reason: Option<String>,
    /// Synonym of `paused_reason`.
    #[serde(default)]
    pub reason: Option<String>,
    /// list only: include completed jobs (default true); false keeps only
    /// scheduled, paused and error jobs.
    #[serde(default)]
    pub include_disabled: Option<bool>,
    /// create/update: per-run grace window in minutes (0-1440); values above 1440
    /// are rejected.
    #[serde(default)]
    pub grace_minutes: Option<u32>,
    /// update/resume: set the next run time (`now` or an RFC3339 timestamp); also
    /// marks the job scheduled and clears the paused state.
    #[serde(default)]
    pub run_at: Option<String>,
    /// runs only: number of run records to return (default 20, clamped 1-500).
    #[serde(default)]
    pub limit: Option<usize>,
    /// incidents filter: `detected`, `alerted`, `resolved`, or `closed`; invalid
    /// values are rejected.
    #[serde(default)]
    pub state: Option<String>,
    /// incidents: close (acknowledge) this incident id instead of listing; it
    /// must belong to a current-channel job.
    #[serde(default)]
    pub incident_id: Option<String>,
    /// notepad: list (default) | get | set | delete.
    #[serde(default)]
    pub notepad_action: Option<String>,
    /// notepad get/set/delete: entry key.
    #[serde(default)]
    pub key: Option<String>,
    /// notepad set: entry value.
    #[serde(default)]
    pub value: Option<String>,
}

fn caller_channel(runtime: &ToolRuntime) -> ChannelKind {
    runtime
        .origin
        .as_ref()
        .map(ChannelRoute::kind)
        .unwrap_or(ChannelKind::Local)
}

fn job_belongs_to_caller(job: &CronJob, caller: ChannelKind) -> bool {
    job.origin_channel == caller.as_str()
}

fn allowed_job_ids(jobs: &jobs::Jobs, caller: ChannelKind) -> Result<Vec<String>, String> {
    jobs.all().map_err(|err| format!("{err:#}")).map(|all| {
        all.into_iter()
            .filter(|job| job_belongs_to_caller(job, caller))
            .map(|job| job.id)
            .collect()
    })
}

fn resolve_for_caller(
    jobs: &jobs::Jobs,
    runtime: &ToolRuntime,
    target: &str,
) -> Result<CronJob, String> {
    let caller = caller_channel(runtime);
    jobs.resolve_for_channel(target, caller.as_str())
        .map_err(|err| format!("{err:#}"))
}

fn ensure_context_scope(
    jobs: &jobs::Jobs,
    caller: ChannelKind,
    context_from: &[String],
    self_id: Option<&str>,
) -> Result<(), String> {
    let all = jobs.all().map_err(|err| format!("{err:#}"))?;
    for source in context_from {
        if source == "self" || self_id == Some(source.as_str()) {
            continue;
        }
        let mut matches = all.iter().filter(|job| {
            job.origin_channel == caller.as_str() && (job.id == *source || job.name == *source)
        });
        match (matches.next(), matches.next()) {
            (Some(_), None) => {}
            (Some(_), Some(_)) => {
                return Err(format!("context_from 匹配到多个当前渠道任务: {source}"));
            }
            _ => {
                return Err(format!(
                    "context_from 引用了不存在或不属于当前渠道的 job: {source}"
                ));
            }
        }
    }
    Ok(())
}

fn caller_delivery_arg(
    runtime: &ToolRuntime,
    value: Option<String>,
    field: &str,
) -> Result<Option<String>, String> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let normalized = jobs::normalize_deliver(&raw);
    if normalized.is_empty() {
        return Ok(Some(String::new()));
    }
    let target = DeliveryTarget::parse(&normalized)
        .map_err(|_| format!("{field} 只能是 webui 或 telegram: {raw}"))?;
    if target == DeliveryTarget::Local {
        return Err(format!("{field} 只能是 webui 或 telegram: {raw}"));
    }
    let caller = caller_channel(runtime);
    if target.channel_kind() != caller {
        let expected = caller.as_str();
        return Err(format!(
            "{field} 与当前渠道不匹配：当前会话属于 {expected}，只能投递到 {expected}（收到 {raw}）"
        ));
    }
    Ok(Some(normalized))
}

pub async fn cronjob_manage(runtime: &ToolRuntime, args: Value) -> String {
    let args = match parse_args::<CronJobArgs>(args) {
        Ok(args) => args,
        Err(err) => return tool_error(err),
    };
    let cron = runtime.cron.clone();
    let caller = caller_channel(runtime);
    let telegram_configured = runtime.state.config.telegram.enabled();
    match args.action.as_str() {
        "create" => {
            let Some(schedule) = args
                .schedule
                .clone()
                .filter(|value| !value.trim().is_empty())
            else {
                return tool_error("create 需要 schedule");
            };
            let deliver = match caller_delivery_arg(runtime, args.deliver.clone(), "deliver") {
                Ok(Some(value)) if !value.is_empty() => value,
                Ok(_) => caller.as_str().to_string(),
                Err(err) => return tool_error(err),
            };
            let failure_deliver =
                match caller_delivery_arg(runtime, args.failure_deliver.clone(), "failure_deliver")
                {
                    Ok(value) => value.filter(|value| !value.is_empty()),
                    Err(err) => return tool_error(err),
                };
            let context_from = args.context_from.clone().unwrap_or_default();
            if let Err(err) = ensure_context_scope(&cron.jobs, caller, &context_from, None) {
                return tool_error(err);
            }
            let new = NewJob {
                name: args.name.clone(),
                schedule,
                prompt: args.prompt.clone(),
                skills: args.skills.clone().unwrap_or_default(),
                origin_channel: Some(caller.as_str().to_string()),
                deliver: Some(deliver),
                failure_deliver,
                repeat: args.repeat,
                catch_up: args.catch_up,
                wrap_response: match parse_wrap(args.wrap_response.as_deref()) {
                    Ok(wrap) => wrap.flatten(),
                    Err(err) => return tool_error(err),
                },
                script: args.script.clone(),
                no_agent: args.no_agent.unwrap_or(false),
                monitor: args.monitor.clone(),
                context_from,
                continuity: args.continuity.unwrap_or(false),
                enabled_toolsets: args.enabled_toolsets.clone(),
                workdir: args.workdir.clone(),
                timezone: args.timezone.clone(),
                grace_minutes: args.grace_minutes,
                paused: args.paused.unwrap_or(false),
                paused_reason: args.paused_reason.clone().or_else(|| args.reason.clone()),
                interpreter: None,
            };
            match jobs::create_job(&cron.jobs, new, telegram_configured) {
                Ok(job) => {
                    log::info!(
                        "定时任务管理创建: 会话={} 任务={} 名称={} 计划={}",
                        runtime.session.id,
                        job.id,
                        job.name,
                        job.schedule_display,
                    );
                    tool_ok(json!({"job": jobs::public_job(&job)}))
                }
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        "list" => match cron.jobs.all() {
            Ok(all) => {
                let include_disabled = args.include_disabled.unwrap_or(true);
                let rows: Vec<Value> = all
                    .iter()
                    .filter(|job| {
                        job_belongs_to_caller(job, caller)
                            && (include_disabled
                                || matches!(
                                    job.effective_state(),
                                    "scheduled" | "paused" | "error"
                                ))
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
            let job = match resolve_for_caller(&cron.jobs, runtime, &target) {
                Ok(job) => job,
                Err(err) => return tool_error(err),
            };
            let wrap_response = match args.wrap_response.as_deref() {
                Some(value) => match parse_wrap(Some(value)) {
                    Ok(wrap) => wrap,
                    Err(err) => return tool_error(err),
                },
                None => None,
            };
            let deliver = match caller_delivery_arg(runtime, args.deliver.clone(), "deliver") {
                Ok(value) => value,
                Err(err) => return tool_error(err),
            };
            let failure_deliver =
                match caller_delivery_arg(runtime, args.failure_deliver.clone(), "failure_deliver")
                {
                    Ok(value) => value,
                    Err(err) => return tool_error(err),
                };
            if let Some(context_from) = args.context_from.as_deref()
                && let Err(err) =
                    ensure_context_scope(&cron.jobs, caller, context_from, Some(&job.id))
            {
                return tool_error(err);
            }
            let patch = JobPatch {
                name: args.name.clone(),
                prompt: args.prompt.clone(),
                schedule: args.schedule.clone(),
                skills: args.skills.clone(),
                deliver,
                failure_deliver,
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
                grace_minutes: args.grace_minutes,
                paused: args.paused,
                paused_reason: args.paused_reason.clone().or_else(|| args.reason.clone()),
                run_at: args.run_at.clone(),
            };
            match jobs::update_job(&cron.jobs, telegram_configured, &job.id, patch) {
                Ok(job) => {
                    log::info!(
                        "定时任务管理更新: 会话={} 任务={} 名称={}",
                        runtime.session.id,
                        job.id,
                        job.name,
                    );
                    tool_ok(json!({"job": jobs::public_job(&job)}))
                }
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        "pause" => {
            let Some(target) = args.job_id.clone() else {
                return tool_error("pause 需要 job_id");
            };
            let job = match resolve_for_caller(&cron.jobs, runtime, &target) {
                Ok(job) => job,
                Err(err) => return tool_error(err),
            };
            let reason = args.reason.clone().or_else(|| args.paused_reason.clone());
            match jobs::pause_job(&cron.jobs, &job.id, reason) {
                Ok(job) => {
                    log::info!(
                        "定时任务管理暂停: 会话={} 任务={}",
                        runtime.session.id,
                        job.id
                    );
                    tool_ok(json!({"job": jobs::public_job(&job)}))
                }
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        "resume" => {
            let Some(target) = args.job_id.clone() else {
                return tool_error("resume 需要 job_id");
            };
            let job = match resolve_for_caller(&cron.jobs, runtime, &target) {
                Ok(job) => job,
                Err(err) => return tool_error(err),
            };
            let resumed = if let Some(run_at) = args.run_at.clone() {
                jobs::update_job(
                    &cron.jobs,
                    telegram_configured,
                    &job.id,
                    JobPatch {
                        run_at: Some(run_at),
                        ..JobPatch::default()
                    },
                )
            } else {
                jobs::resume_job(&cron.jobs, &job.id)
            };
            match resumed {
                Ok(job) => {
                    log::info!(
                        "定时任务管理恢复: 会话={} 任务={}",
                        runtime.session.id,
                        job.id
                    );
                    tool_ok(json!({"job": jobs::public_job(&job)}))
                }
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        "remove" => {
            let Some(target) = args.job_id.clone() else {
                return tool_error("remove 需要 job_id");
            };
            let removed = match resolve_for_caller(&cron.jobs, runtime, &target) {
                Ok(job) => job,
                Err(err) => return tool_error(err),
            };
            match runtime.state.delete_cron_job(&removed.id).await {
                Ok(()) => {
                    log::info!(
                        "定时任务管理删除: 会话={} 任务={}",
                        runtime.session.id,
                        removed.id
                    );
                    tool_ok(json!({"removed": removed.id}))
                }
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        "run" => {
            let Some(target) = args.job_id.clone() else {
                return tool_error("run 需要 job_id");
            };
            let job = match resolve_for_caller(&cron.jobs, runtime, &target) {
                Ok(job) => job,
                Err(err) => return tool_error(err),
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
            let job = match resolve_for_caller(&cron.jobs, runtime, &target) {
                Ok(job) => job,
                Err(err) => return tool_error(err),
            };
            let cancelled = cron.cancel(&job.id);
            tool_ok(json!({"ok": cancelled, "job_id": job.id}))
        }
        "status" => {
            match crate::cron::scheduler::status_for_channel(&runtime.state, Some(caller.as_str()))
                .await
            {
                Ok(status) => tool_ok(status),
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        "runs" => {
            let allowed = match args.job_id.clone() {
                Some(target) => match resolve_for_caller(&cron.jobs, runtime, &target) {
                    Ok(job) => vec![job.id],
                    Err(err) => return tool_error(err),
                },
                None => match allowed_job_ids(&cron.jobs, caller) {
                    Ok(ids) => ids,
                    Err(err) => return tool_error(err),
                },
            };
            let limit = args.limit.unwrap_or(20).clamp(1, 500);
            match cron.store.list_executions_for_jobs(&allowed, limit).await {
                Ok(rows) => tool_ok(json!({"runs": rows})),
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        "incidents" => {
            let allowed = match allowed_job_ids(&cron.jobs, caller) {
                Ok(ids) => ids,
                Err(err) => return tool_error(err),
            };
            if let Some(id) = args.incident_id.clone() {
                let job_id = match cron.store.incident_job_id(&id).await {
                    Ok(job_id) => job_id,
                    Err(err) => return tool_error(format!("{err:#}")),
                };
                if !job_id.is_some_and(|job_id| allowed.contains(&job_id)) {
                    return tool_error(format!("未找到 cron 异常: {id}"));
                }
                return match cron.store.ack_incident(&id).await {
                    Ok(acked) => tool_ok(json!({"acked": acked, "incident_id": id})),
                    Err(err) => tool_error(format!("{err:#}")),
                };
            }
            if let Some(state) = args.state.as_deref()
                && !crate::cron::store::INCIDENT_STATES.contains(&state)
            {
                return tool_error(format!(
                    "未知 incident 状态 {state}（可用: {}）",
                    crate::cron::store::INCIDENT_STATES.join(", ")
                ));
            }
            match cron.store.list_incidents(args.state.as_deref()).await {
                Ok(rows) => {
                    let rows: Vec<_> = rows
                        .into_iter()
                        .filter(|row| allowed.contains(&row.job_id))
                        .collect();
                    tool_ok(json!({"incidents": rows}))
                }
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        "notepad" => {
            let Some(target) = args.job_id.clone() else {
                return tool_error("notepad 需要 job_id");
            };
            let job = match resolve_for_caller(&cron.jobs, runtime, &target) {
                Ok(job) => job,
                Err(err) => return tool_error(err),
            };
            match args.notepad_action.as_deref().unwrap_or("list") {
                "list" => match cron.store.notepad_list(&job.id).await {
                    Ok(rows) => tool_ok(json!({"notepad": rows})),
                    Err(err) => tool_error(format!("{err:#}")),
                },
                "get" => {
                    let Some(key) = args.key.clone() else {
                        return tool_error("notepad get 需要 key");
                    };
                    match cron.store.notepad_get(&job.id, &key).await {
                        Ok(value) => tool_ok(json!({"key": key, "value": value})),
                        Err(err) => tool_error(format!("{err:#}")),
                    }
                }
                "set" => {
                    let (Some(key), Some(value)) = (args.key.clone(), args.value.clone()) else {
                        return tool_error("notepad set 需要 key 与 value");
                    };
                    match cron.store.notepad_set(&job.id, &key, &value).await {
                        Ok(()) => tool_ok(json!({"ok": true, "key": key})),
                        Err(err) => tool_error(format!("{err:#}")),
                    }
                }
                "delete" => {
                    let Some(key) = args.key.clone() else {
                        return tool_error("notepad delete 需要 key");
                    };
                    match cron.store.notepad_delete(&job.id, &key).await {
                        Ok(deleted) => tool_ok(json!({"deleted": deleted, "key": key})),
                        Err(err) => tool_error(format!("{err:#}")),
                    }
                }
                other => tool_error(format!(
                    "未知 notepad action: {other}（可用: list, get, set, delete）"
                )),
            }
        }
        "doctor" => match cron.jobs.all() {
            Ok(all) => {
                let all: Vec<CronJob> = all
                    .into_iter()
                    .filter(|job| job_belongs_to_caller(job, caller))
                    .collect();
                let issues = crate::cron::scheduler::doctor_report(
                    &all,
                    &cron.cfg,
                    telegram_configured,
                    cron.jobs.scripts_dir(),
                );
                tool_ok(json!({"issues": issues, "jobs": all.len()}))
            }
            Err(err) => tool_error(format!("{err:#}")),
        },
        "tick" => {
            match crate::cron::scheduler::tick_for_channel(&runtime.state, Some(caller.as_str()))
                .await
            {
                Ok(executed) => tool_ok(json!({"executed": executed})),
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        other => tool_error(format!(
            "未知 cronjob action: {other}（可用: create, list, update, pause, resume, remove, run, cancel, status, runs, incidents, notepad, doctor, tick）"
        )),
    }
}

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
