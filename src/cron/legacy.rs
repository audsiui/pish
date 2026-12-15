//! One-way migration from the OS-task cron format, plus cleanup of the old
//! per-minute OS scheduler entries.

use anyhow::Result;
use serde_json::Value;
use std::process::Command;

use crate::cron::jobs::{CronJob, CronJobsFile, Repeat, new_id, normalize_deliver};
use crate::cron::schedule::{JobZone, Schedule, compute_next_run, parse_schedule};
use crate::paths::PishPaths;

/// Migrate a whole legacy `jobs.json` document.
pub fn migrate_file(value: &Value, zone: JobZone) -> Result<CronJobsFile> {
    let entries = value
        .get("jobs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut jobs = Vec::with_capacity(entries.len());
    for entry in &entries {
        jobs.push(migrate_job(entry, zone));
    }
    Ok(CronJobsFile { version: 1, jobs })
}

fn migrate_job(value: &Value, zone: JobZone) -> CronJob {
    let id = value
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(new_id);
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("job-{}", &id[..id.len().min(8)]));
    let prompt = value
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let raw_schedule = value
        .get("schedule")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let enabled = value
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let (schedule, legacy_schedule, state, enabled) = match parse_schedule(&raw_schedule, zone) {
        Ok(schedule) => {
            let state = if enabled { "scheduled" } else { "paused" };
            (schedule, None, state.to_string(), enabled)
        }
        Err(err) => {
            log::warn!("cron 任务 {name} 的计划无法解析（{raw_schedule}）: {err:#}");
            (
                Schedule::Interval {
                    seconds: 3600,
                    display: raw_schedule.clone(),
                },
                Some(raw_schedule.clone()),
                "error".to_string(),
                false,
            )
        }
    };
    let deliver = match value.get("deliver").and_then(Value::as_str) {
        Some(raw) => {
            let normalized = normalize_deliver(raw);
            if matches!(normalized.as_str(), "telegram" | "local" | "webui") {
                normalized
            } else {
                log::warn!("cron 任务 {name} 的投递目标 {raw} 不再支持，改为 local");
                "local".to_string()
            }
        }
        None => "local".to_string(),
    };
    let origin_channel = match deliver.as_str() {
        "telegram" => "telegram",
        "webui" => "webui",
        _ => "local",
    }
    .to_string();
    let schedule_display = schedule.display().to_string();
    let next_run_at = value
        .get("next_run")
        .or_else(|| value.get("next_run_at"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let last_run_at = value
        .get("last_run")
        .or_else(|| value.get("last_run_at"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let last_output_path = value
        .get("last_output")
        .or_else(|| value.get("last_output_path"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let created_at = value
        .get("created_at")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let last_status = value
        .get("last_status")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let mut job = CronJob {
        id,
        name,
        prompt,
        skills: Vec::new(),
        skill: None,
        schedule,
        legacy_schedule,
        schedule_display,
        repeat: Repeat {
            times: None,
            completed: 0,
        },
        enabled,
        state,
        paused_at: None,
        paused_reason: None,
        created_at,
        next_run_at,
        last_run_at,
        last_status,
        last_error: None,
        last_delivery_error: None,
        last_failure: None,
        failure_streak: 0,
        origin_channel,
        deliver,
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
        last_output_path,
    };
    if job.schedule.is_once() {
        job.repeat.times = Some(1);
    }
    if job.next_run_at.is_none() && job.legacy_schedule.is_none() {
        job.next_run_at = compute_next_run(&job.schedule, job.last_run_at.as_deref(), zone)
            .ok()
            .flatten();
    }
    job
}

/// Best-effort removal of the old OS-level tick task. Idempotent.
pub fn remove_os_tick_tasks(paths: &PishPaths) {
    #[cfg(windows)]
    {
        let task = task_id(paths);
        let result = Command::new("schtasks")
            .args(["/Delete", "/F", "/TN", &task])
            .output();
        match result {
            Ok(output) if output.status.success() => {
                log::info!("已删除旧的 Windows cron tick 计划任务 {task}");
            }
            Ok(_) => {}
            Err(err) => log::debug!("清理旧 cron tick 计划任务失败: {err}"),
        }
    }
    #[cfg(target_os = "linux")]
    {
        let _ = paths;
        let _ = Command::new("systemctl")
            .args(["--user", "disable", "--now", "pish-cron.timer"])
            .output();
        if let Some(config) = dirs::config_dir() {
            let unit_dir = config.join("systemd/user");
            let service = unit_dir.join("pish-cron.service");
            let timer = unit_dir.join("pish-cron.timer");
            let removed = [service, timer]
                .iter()
                .filter(|path| std::fs::remove_file(path).is_ok())
                .count();
            if removed > 0 {
                log::info!("已删除旧的 systemd cron tick 单元");
            }
            let _ = Command::new("systemctl")
                .args(["--user", "daemon-reload"])
                .output();
        }
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = paths;
    }
}

/// The hash the old installer used, so cleanup targets the same task name.
#[cfg(windows)]
fn task_id(paths: &PishPaths) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    paths.home.hash(&mut hasher);
    format!("pish-cron-{:016x}", hasher.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn zone() -> JobZone {
        JobZone::from_config(Some("UTC")).unwrap()
    }

    #[test]
    fn legacy_entry_with_string_schedule_becomes_typed_schedule() {
        let value = json!({
            "jobs": [{
                "name": "hourly",
                "schedule": "every 2h",
                "prompt": "check",
                "deliver": "telegram:7",
                "enabled": true,
                "next_run": "2026-01-01T00:00:00+00:00"
            }]
        });
        let file = migrate_file(&value, zone()).unwrap();
        let job = &file.jobs[0];
        assert_eq!(job.schedule.kind(), "interval");
        assert_eq!(job.deliver, "telegram");
        assert_eq!(job.state, "scheduled");
        assert_eq!(
            job.next_run_at.as_deref(),
            Some("2026-01-01T00:00:00+00:00")
        );
        assert!(job.legacy_schedule.is_none());
    }

    #[test]
    fn unparseable_legacy_schedule_is_kept_and_disabled() {
        let value = json!({
            "jobs": [{
                "name": "broken",
                "schedule": "每天",
                "prompt": "check",
                "deliver": "local",
                "enabled": true
            }]
        });
        let file = migrate_file(&value, zone()).unwrap();
        let job = &file.jobs[0];
        assert_eq!(job.legacy_schedule.as_deref(), Some("每天"));
        assert_eq!(job.state, "error");
        assert!(!job.enabled);
        assert_eq!(job.schedule_display, "每天");
    }

    #[test]
    fn unknown_deliver_falls_back_to_local() {
        let value = json!({
            "jobs": [{
                "name": "old",
                "schedule": "30m",
                "prompt": "check",
                "deliver": "slack:#general",
                "enabled": true
            }]
        });
        let file = migrate_file(&value, zone()).unwrap();
        assert_eq!(file.jobs[0].deliver, "local");
    }

    #[test]
    fn cleanup_is_idempotent() {
        let root = std::env::temp_dir().join(format!("pish-legacy-clean-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let paths = PishPaths {
            home: root.clone(),
            config: root.join("config.json"),
            db: root.join("state.db"),
            lock: root.join("pish.lock"),
            socket: root.join("pish.sock"),
            logs: root.join("logs"),
            memories: root.join("memories"),
            skills: root.join("skills"),
            attachments: root.join("attachments"),
        };
        remove_os_tick_tasks(&paths);
        remove_os_tick_tasks(&paths);
        let _ = std::fs::remove_dir_all(root);
    }
}
