use anyhow::{Result, bail};
use serde_json::{Value, json};

use super::record::CronJob;
use super::store::Jobs;

/// Text listing shared by CLI and Telegram.
pub fn summary(jobs: &Jobs, all: bool) -> Result<String> {
    let file = jobs.load()?;
    let visible: Vec<&CronJob> = file
        .jobs
        .iter()
        .filter(|job| all || matches!(job.effective_state(), "scheduled" | "paused" | "error"))
        .collect();
    if visible.is_empty() {
        return Ok("没有 cron 任务。".to_string());
    }
    let mut lines = Vec::with_capacity(visible.len());
    for job in visible {
        let output = job
            .last_output_path
            .as_deref()
            .map(|path| format!(" output={path}"))
            .unwrap_or_default();
        lines.push(format!(
            "{}  {}  next={}  last={}  repeat={}  deliver={}  {}{output}",
            job.id,
            job.effective_state(),
            job.next_run_at.as_deref().unwrap_or("-"),
            job.last_status.as_deref().unwrap_or("-"),
            job.repeat.label(),
            job.deliver_target(),
            job.name,
        ));
    }
    Ok(lines.join("\n"))
}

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
        "deliver": job.deliver_target(),
        "failure_deliver": job.failure_target(),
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

/// Parse `/cron add <schedule> | <prompt>`.
pub fn parse_slash_add(input: &str) -> Result<(String, String)> {
    let input = input.trim();
    if input.is_empty() {
        bail!("用法: /cron add <schedule> | <prompt>");
    }
    if let Some((schedule, prompt)) = input.split_once('|') {
        let schedule = schedule.trim();
        let prompt = prompt.trim();
        if schedule.is_empty() || prompt.is_empty() {
            bail!("用法: /cron add <schedule> | <prompt>");
        }
        return Ok((schedule.to_string(), prompt.to_string()));
    }
    let Some((schedule, prompt)) = input.split_once(char::is_whitespace) else {
        bail!("用法: /cron add <schedule> | <prompt>");
    };
    let prompt = prompt.trim();
    if prompt.is_empty() {
        bail!("用法: /cron add <schedule> | <prompt>");
    }
    Ok((schedule.to_string(), prompt.to_string()))
}
