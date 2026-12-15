use serde_json::{Value, json};

use super::record::CronJob;

/// Public JSON shape of a job (no internal retry/hold bookkeeping).
pub fn public_job(job: &CronJob) -> Value {
    json!({
        "id": job.id,
        "name": job.name,
        "state": job.effective_state(),
        "schedule": job.schedule,
        "schedule_display": job.schedule_display,
        "next_run_at": job.next_run_at,
        "last_run_at": job.last_run_at,
        "last_status": job.last_status,
        "last_error": job.last_error,
        "origin_channel": job.origin_channel,
        "deliver": job.delivery_target().as_str(),
        "failure_deliver": job.failure_target().as_str(),
        "skills": job.skills,
        "script": job.script,
        "no_agent": job.no_agent,
        "monitor_script": job.monitor_script,
        "monitor_url": job.monitor_url,
        "workdir": job.workdir,
        "timezone": job.timezone,
        "repeat": job.repeat,
        "enabled_toolsets": job.enabled_toolsets,
        "continuity": job.continuity,
        "context_from": job.context_from,
        "wrap_response": job.wrap_response,
        "last_output_path": job.last_output_path,
        "prompt": job.prompt,
    })
}
