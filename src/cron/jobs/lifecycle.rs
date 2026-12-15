use anyhow::{Context, Result, anyhow, bail};
use std::path::Path;

use crate::cron::schedule::{JobZone, compute_next_run, parse_instant, parse_schedule};
use crate::tools::toolsets;

use super::record::{
    CronJob, JobPatch, NewJob, Repeat, job_zone, new_id, next_run_for_update, normalize_record,
};
use super::store::Jobs;
use super::validate::validate_job;

/// Accept legacy channel prefixes and normalize to a canonical target name.
pub fn normalize_deliver(value: &str) -> String {
    let value = value.trim();
    if value.is_empty() {
        return String::new();
    }
    let lower = value.to_ascii_lowercase();
    if lower == "telegram" || lower.starts_with("telegram:") {
        return "telegram".to_string();
    }
    if lower == "local" {
        return "local".to_string();
    }
    if lower == "webui" || lower.starts_with("webui:") {
        return "webui".to_string();
    }
    value.to_string()
}

pub(super) fn canonical_origin(value: &str) -> Option<&'static str> {
    match normalize_deliver(value).as_str() {
        "webui" => Some("webui"),
        "telegram" => Some("telegram"),
        "local" => Some("local"),
        _ => None,
    }
}

pub(super) fn origin_from_deliver(deliver: &str) -> &'static str {
    match deliver {
        "webui" => "webui",
        "telegram" => "telegram",
        _ => "local",
    }
}

pub(super) fn default_deliver_for_origin(origin: &str) -> String {
    match origin {
        "webui" | "telegram" | "local" => origin.to_string(),
        _ => "local".to_string(),
    }
}

pub fn create_job(jobs: &Jobs, new: NewJob, telegram_configured: bool) -> Result<CronJob> {
    let zone = match new
        .timezone
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        Some(name) => name
            .parse::<chrono_tz::Tz>()
            .map(JobZone::Iana)
            .map_err(|_| anyhow::anyhow!("未知时区 {name}（需要 IANA 名称）"))?,
        None => jobs.default_zone(),
    };
    let schedule = parse_schedule(&new.schedule, zone)?;
    let next_run_at = compute_next_run(&schedule, None, zone)?;
    if schedule.is_once() && next_run_at.is_none() {
        bail!("一次性时间已经过去");
    }
    let now = chrono::Utc::now();
    let created_at = now.to_rfc3339();
    let prompt = new.prompt.unwrap_or_default();
    let script = clean_option(new.script);
    let (monitor_script, monitor_url) = split_monitor(new.monitor.as_deref());
    let id = new_id();
    let name = new
        .name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| default_name(&prompt, new.skills.first(), script.as_deref(), &id));
    let mut skills = new.skills.clone();
    skills.retain(|skill| !skill.trim().is_empty());
    let repeat_times = if schedule.is_once() {
        match new.repeat {
            Some(times) if times > 0 => Some(repeat_count(times)?),
            Some(_) => Some(1),
            None => Some(1),
        }
    } else {
        match new.repeat {
            Some(times) if times > 0 => Some(repeat_count(times)?),
            _ => None,
        }
    };
    let requested_deliver = new
        .deliver
        .as_deref()
        .map(normalize_deliver)
        .filter(|value| !value.is_empty());
    let origin_channel = new
        .origin_channel
        .as_deref()
        .and_then(canonical_origin)
        .unwrap_or_else(|| origin_from_deliver(requested_deliver.as_deref().unwrap_or("")))
        .to_string();
    let deliver = requested_deliver.unwrap_or_else(|| default_deliver_for_origin(&origin_channel));
    let failure_deliver = new
        .failure_deliver
        .as_deref()
        .map(normalize_deliver)
        .filter(|value| !value.is_empty());
    let enabled_toolsets = match new.enabled_toolsets {
        Some(names) => Some(toolsets::resolve(&names).map_err(anyhow::Error::msg)?),
        None => None,
    };

    let job = CronJob {
        id: id.clone(),
        name,
        prompt,
        skill: skills.first().cloned(),
        skills,
        schedule: schedule.clone(),
        legacy_schedule: None,
        schedule_display: schedule.display().to_string(),
        repeat: Repeat {
            times: repeat_times,
            completed: 0,
        },
        enabled: !new.paused,
        state: if new.paused { "paused" } else { "scheduled" }.to_string(),
        paused_at: new.paused.then(|| created_at.clone()),
        paused_reason: new
            .paused
            .then_some(new.paused_reason.clone().unwrap_or_default()),
        created_at,
        next_run_at,
        last_run_at: None,
        last_status: None,
        last_error: None,
        last_delivery_error: None,
        last_failure: None,
        failure_streak: 0,
        origin_channel,
        deliver,
        failure_deliver,
        catch_up: new.catch_up,
        wrap_response: new.wrap_response,
        timezone: clean_option(new.timezone),
        grace_minutes: new.grace_minutes.filter(|minutes| *minutes <= 1440),
        workdir: clean_option(new.workdir),
        enabled_toolsets,
        script,
        no_agent: new.no_agent,
        interpreter: clean_option(new.interpreter),
        monitor_script,
        monitor_url,
        monitor_state: None,
        context_from: new.context_from.clone(),
        continuity: new.continuity,
        quota_hold_until: None,
        quota_hold_cron_expr: None,
        unreachable_retry: None,
        last_output_path: None,
    };
    if job.grace_minutes.is_none() && new.grace_minutes.is_some() {
        bail!("grace_minutes 不能超过 1440");
    }

    jobs.update(|all| {
        validate_job(&job, all, telegram_configured, jobs.scripts_dir())?;
        if all.iter().any(|other| other.id == job.id) {
            bail!("cron job id 冲突: {}", job.id);
        }
        all.push(job.clone());
        Ok(())
    })?;
    Ok(job)
}

pub fn update_job(
    jobs: &Jobs,
    telegram_configured: bool,
    id_or_name: &str,
    patch: JobPatch,
) -> Result<CronJob> {
    let target = jobs.resolve(id_or_name)?.id;
    jobs.update(|all| {
        let index = all
            .iter()
            .position(|job| job.id == target)
            .with_context(|| format!("未找到 cron 任务: {id_or_name}"))?;
        let mut job = all[index].clone();
        let old_kind = job.schedule.kind();

        if let Some(timezone) = patch.timezone.as_deref() {
            job.timezone = clean_option(Some(timezone.to_string()));
        }
        if let Some(name) = patch
            .name
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            job.name = name.to_string();
        }
        if let Some(prompt) = patch.prompt.clone() {
            job.prompt = prompt;
        }
        if let Some(schedule) = patch
            .schedule
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            let zone = job_zone(&job, jobs.default_zone());
            job.schedule = parse_schedule(schedule, zone)?;
            job.schedule_display = job.schedule.display().to_string();
            job.legacy_schedule = None;
        }
        if let Some(skills) = patch.skills.clone() {
            let mut skills = skills;
            skills.retain(|skill| !skill.trim().is_empty());
            job.skill = skills.first().cloned();
            job.skills = skills;
        }
        if let Some(deliver) = patch.deliver.as_deref() {
            let normalized = normalize_deliver(deliver);
            job.deliver = if normalized.is_empty() {
                default_deliver_for_origin(&job.origin_channel)
            } else {
                normalized
            };
        }
        if let Some(failure) = patch.failure_deliver.as_deref() {
            job.failure_deliver = clean_option(Some(normalize_deliver(failure)));
        }
        if let Some(repeat) = patch.repeat {
            job.repeat.times = if repeat > 0 {
                Some(repeat_count(repeat)?)
            } else {
                None
            };
        }
        if let Some(catch_up) = patch.catch_up {
            job.catch_up = Some(catch_up);
        }
        if let Some(wrap) = patch.wrap_response {
            job.wrap_response = wrap;
        }
        if let Some(script) = patch.script.as_deref() {
            job.script = clean_option(Some(script.to_string()));
        }
        if let Some(no_agent) = patch.no_agent {
            job.no_agent = no_agent;
        }
        if let Some(monitor) = patch.monitor.as_deref() {
            let (script, url) = split_monitor(Some(monitor));
            job.monitor_script = script;
            job.monitor_url = url;
            if job.monitor_script.is_none() && job.monitor_url.is_none() {
                job.monitor_state = None;
            }
        }
        if let Some(context_from) = patch.context_from.clone() {
            job.context_from = context_from;
        }
        if let Some(continuity) = patch.continuity {
            job.continuity = continuity;
        }
        if patch.clear_enabled_toolsets {
            job.enabled_toolsets = None;
        } else if let Some(names) = patch.enabled_toolsets.clone() {
            job.enabled_toolsets = Some(toolsets::resolve(&names).map_err(anyhow::Error::msg)?);
        }
        if let Some(workdir) = patch.workdir.as_deref() {
            job.workdir = clean_option(Some(workdir.to_string()));
        }
        if let Some(minutes) = patch.grace_minutes {
            if minutes > 1440 {
                bail!("grace_minutes 不能超过 1440");
            }
            job.grace_minutes = Some(minutes);
        }
        if let Some(reason) = patch.paused_reason.as_deref() {
            job.paused_reason = clean_option(Some(reason.to_string()));
        }
        if let Some(paused) = patch.paused {
            if paused {
                pause_record(&mut job, patch.paused_reason.clone());
            } else {
                resume_record(&mut job, jobs.default_zone())?;
            }
        }

        let new_kind = job.schedule.kind();
        if old_kind != new_kind {
            if new_kind == "once" {
                job.repeat.times = Some(1);
                job.repeat.completed = 0;
            } else if old_kind == "once" && job.repeat.times == Some(1) {
                job.repeat.times = None;
            }
        }

        let zone = job_zone(&job, jobs.default_zone());
        if let Some(run_at) = patch.run_at.as_deref() {
            let instant = if run_at.trim().eq_ignore_ascii_case("now") {
                chrono::Utc::now()
            } else {
                parse_instant(Some(run_at)).with_context(|| format!("无法解析时间: {run_at}"))?
            };
            job.next_run_at = Some(zone.render(instant));
            job.state = "scheduled".to_string();
            job.enabled = true;
            job.paused_at = None;
            job.paused_reason = None;
        } else if job.is_runnable() {
            job.next_run_at = next_run_for_update(&job, zone)?;
            if job.next_run_at.is_none() {
                // A one-shot whose scheduled time has passed has no next
                // occurrence; without this it would stay scheduled forever.
                job.state = "completed".to_string();
                job.enabled = false;
            }
        }

        validate_job(&job, all, telegram_configured, jobs.scripts_dir())?;
        normalize_record(&mut job, jobs.default_zone());
        all[index] = job.clone();
        Ok(job)
    })
}

fn repeat_count(times: i64) -> Result<u32> {
    u32::try_from(times).map_err(|_| anyhow!("repeat 不能超过 {}", u32::MAX))
}

pub fn pause_job(jobs: &Jobs, id_or_name: &str, reason: Option<String>) -> Result<CronJob> {
    let target = jobs.resolve(id_or_name)?.id;
    jobs.update(|all| {
        let job = all
            .iter_mut()
            .find(|job| job.id == target)
            .with_context(|| format!("未找到 cron 任务: {id_or_name}"))?;
        pause_record(job, reason);
        Ok(job.clone())
    })
}

pub fn resume_job(jobs: &Jobs, id_or_name: &str) -> Result<CronJob> {
    let target = jobs.resolve(id_or_name)?.id;
    jobs.update(|all| {
        let index = all
            .iter()
            .position(|job| job.id == target)
            .with_context(|| format!("未找到 cron 任务: {id_or_name}"))?;
        let zone = jobs.default_zone();
        let mut job = all[index].clone();
        resume_record(&mut job, zone)?;
        all[index] = job.clone();
        Ok(job)
    })
}

fn pause_record(job: &mut CronJob, reason: Option<String>) {
    job.enabled = false;
    job.state = "paused".to_string();
    job.paused_at = Some(chrono::Utc::now().to_rfc3339());
    job.paused_reason = reason.filter(|value| !value.trim().is_empty());
}

fn resume_record(job: &mut CronJob, default_zone: JobZone) -> Result<()> {
    job.enabled = true;
    job.state = "scheduled".to_string();
    job.paused_at = None;
    job.paused_reason = None;
    job.last_error = None;
    let zone = job_zone(job, default_zone);
    if let Some(legacy) = job.legacy_schedule.clone() {
        job.schedule = parse_schedule(&legacy, zone)
            .with_context(|| format!("无法解析计划 {legacy}；请先修改 schedule"))?;
        job.schedule_display = job.schedule.display().to_string();
        job.legacy_schedule = None;
    }
    job.next_run_at = super::record::next_run_for_update(job, zone)?;
    if job.next_run_at.is_none() {
        if job.schedule.is_once() {
            job.enabled = false;
            job.state = "completed".to_string();
        } else {
            bail!("无法计算下一次运行时间");
        }
    }
    Ok(())
}

/// Remove a job and return the removed record.
pub fn remove_job(jobs: &Jobs, id_or_name: &str) -> Result<CronJob> {
    let target = jobs.resolve(id_or_name)?.id;
    jobs.update(|all| {
        let index = all
            .iter()
            .position(|job| job.id == target)
            .with_context(|| format!("未找到 cron 任务: {id_or_name}"))?;
        Ok(all.remove(index))
    })
}

/// Split a `monitor` argument into (script, url).
pub fn split_monitor(value: Option<&str>) -> (Option<String>, Option<String>) {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return (None, None);
    };
    if value.starts_with("http://") || value.starts_with("https://") {
        (None, Some(value.to_string()))
    } else {
        (Some(value.to_string()), None)
    }
}

fn clean_option(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn default_name(prompt: &str, skill: Option<&String>, script: Option<&str>, id: &str) -> String {
    if let Some(skill) = skill.filter(|value| !value.trim().is_empty()) {
        return skill.trim().chars().take(50).collect();
    }
    let prompt = prompt.trim();
    if !prompt.is_empty() {
        let line = prompt.lines().next().unwrap_or("").trim();
        return line.chars().take(50).collect();
    }
    if let Some(name) = script
        .and_then(|script| Path::new(script).file_stem())
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
    {
        return name.chars().take(50).collect();
    }
    format!("job-{id}")
}
