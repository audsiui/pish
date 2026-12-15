use std::path::{Path, PathBuf};

use crate::cron::schedule::JobZone;

use super::*;
use crate::channel::DeliveryTarget;
use crate::cron::schedule::parse_schedule;
use crate::paths::PishPaths;

fn test_paths(root: &Path) -> PishPaths {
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

fn temp_root(label: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("pish-{label}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("cron")).unwrap();
    std::fs::create_dir_all(root.join("scripts")).unwrap();
    root
}

fn zone() -> JobZone {
    JobZone::from_config(Some("UTC")).unwrap()
}

fn new_prompt_job(schedule: &str, prompt: &str) -> NewJob {
    NewJob {
        schedule: schedule.to_string(),
        prompt: Some(prompt.to_string()),
        ..NewJob::default()
    }
}

#[test]
fn legacy_jobs_file_is_migrated() {
    let root = temp_root("legacy-cron");
    let paths = test_paths(&root);
    let legacy = serde_json::json!({
        "jobs": [{
            "name": "daily",
            "schedule": "0 9 * * *",
            "prompt": "do it",
            "deliver": "telegram:42",
            "enabled": true,
            "next_run": "2026-01-01T01:00:00+00:00",
            "last_run": "2025-12-31T01:00:00+00:00",
            "last_status": "ok",
            "last_output": "/tmp/out.md",
            "created_at": "2025-12-01T00:00:00+00:00"
        }]
    });
    std::fs::write(root.join("cron").join("jobs.json"), legacy.to_string()).unwrap();

    let jobs = Jobs::new(&paths, zone());
    let file = jobs.load().unwrap();
    assert_eq!(file.version, 1);
    assert_eq!(file.jobs.len(), 1);
    let job = &file.jobs[0];
    assert_eq!(job.id.len(), 12, "{job:?}");
    assert_eq!(job.schedule.kind(), "cron");
    assert_eq!(job.deliver, "telegram");
    assert_eq!(
        job.next_run_at.as_deref(),
        Some("2026-01-01T01:00:00+00:00")
    );
    assert_eq!(job.last_output_path.as_deref(), Some("/tmp/out.md"));
    assert_eq!(job.last_status.as_deref(), Some("ok"));
    assert_eq!(job.state, "scheduled");

    // Migration is persisted once, and the file now parses as the new shape.
    let raw = std::fs::read_to_string(root.join("cron").join("jobs.json")).unwrap();
    assert!(raw.contains("\"version\": 1"), "{raw}");
    assert!(raw.contains("\"kind\": \"cron\""), "{raw}");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn origin_channel_controls_default_delivery() {
    let root = temp_root("origin-cron");
    let paths = test_paths(&root);
    let jobs = Jobs::new(&paths, zone());

    let webui = create_job(
        &jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("hello".to_string()),
            origin_channel: Some("webui".to_string()),
            ..NewJob::default()
        },
        true,
    )
    .unwrap();
    assert_eq!(webui.origin_channel, "webui");
    assert_eq!(webui.deliver, "webui");
    assert_eq!(webui.delivery_target(), DeliveryTarget::WebUi);
    assert_eq!(webui.failure_target(), DeliveryTarget::WebUi);

    let telegram = create_job(
        &jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("hello".to_string()),
            origin_channel: Some("telegram".to_string()),
            ..NewJob::default()
        },
        true,
    )
    .unwrap();
    assert_eq!(telegram.origin_channel, "telegram");
    assert_eq!(telegram.deliver, "telegram");
    assert_eq!(telegram.delivery_target(), DeliveryTarget::Telegram);

    let local = create_job(
        &jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("hello".to_string()),
            ..NewJob::default()
        },
        true,
    )
    .unwrap();
    assert_eq!(local.origin_channel, "local");
    assert_eq!(local.deliver, "local");
    assert_eq!(local.delivery_target(), DeliveryTarget::Local);

    let failure_override = create_job(
        &jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("hello".to_string()),
            origin_channel: Some("webui".to_string()),
            failure_deliver: Some("webui:old-session".to_string()),
            ..NewJob::default()
        },
        true,
    )
    .unwrap();
    assert_eq!(failure_override.failure_deliver.as_deref(), Some("webui"));
    assert_eq!(failure_override.failure_target(), DeliveryTarget::WebUi);

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn legacy_webui_delivery_normalizes_to_channel_and_origin() {
    let root = temp_root("legacy-webui-deliver");
    let paths = test_paths(&root);
    let jobs = Jobs::new(&paths, zone());
    let created = create_job(
        &jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("hello".to_string()),
            origin_channel: Some("webui".to_string()),
            ..NewJob::default()
        },
        false,
    )
    .unwrap();

    let path = root.join("cron").join("jobs.json");
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let job = value["jobs"][0].as_object_mut().unwrap();
    job.insert(
        "deliver".to_string(),
        serde_json::Value::String("webui:old-session".to_string()),
    );
    job.remove("origin_channel");
    std::fs::write(&path, serde_json::to_string_pretty(&value).unwrap()).unwrap();

    let loaded = jobs.get(&created.id).unwrap().unwrap();
    assert_eq!(loaded.origin_channel, "webui");
    assert_eq!(loaded.deliver, "webui");
    assert_eq!(loaded.delivery_target(), DeliveryTarget::WebUi);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn repeat_beyond_u32_is_rejected() {
    let root = temp_root("repeat-bounds");
    let paths = test_paths(&root);
    let jobs = Jobs::new(&paths, zone());

    let mut new = new_prompt_job("every 10m", "check");
    new.repeat = Some(i64::from(u32::MAX) + 1);
    let err = create_job(&jobs, new, false).unwrap_err().to_string();
    assert!(err.contains("repeat"), "{err}");

    let job = create_job(&jobs, new_prompt_job("every 10m", "check"), false).unwrap();
    let err = update_job(
        &jobs,
        false,
        &job.id,
        JobPatch {
            repeat: Some(i64::from(u32::MAX) + 1),
            ..JobPatch::default()
        },
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("repeat"), "{err}");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn pause_resume_update_and_repeat() {
    let root = temp_root("lifecycle-cron");
    let paths = test_paths(&root);
    let jobs = Jobs::new(&paths, zone());

    let job = create_job(&jobs, new_prompt_job("every 10m", "check"), false).unwrap();
    assert_eq!(job.state, "scheduled");
    assert!(job.next_run_at.is_some());
    assert_eq!(job.repeat.times, None);

    let paused = pause_job(&jobs, &job.id, Some("maintenance".to_string())).unwrap();
    assert!(!paused.enabled);
    assert_eq!(paused.state, "paused");
    assert_eq!(paused.paused_reason.as_deref(), Some("maintenance"));
    assert!(!paused.is_runnable());

    let resumed = resume_job(&jobs, &job.id).unwrap();
    assert!(resumed.enabled);
    assert_eq!(resumed.state, "scheduled");
    assert!(resumed.next_run_at.is_some());

    // once -> recurring clears a times=1 limit.
    let once = create_job(&jobs, new_prompt_job("in 1h", "once"), false).unwrap();
    assert_eq!(once.repeat.times, Some(1));
    let updated = update_job(
        &jobs,
        false,
        &once.id,
        JobPatch {
            schedule: Some("every 5m".to_string()),
            ..JobPatch::default()
        },
    )
    .unwrap();
    assert_eq!(updated.repeat.times, None);
    assert_eq!(updated.schedule.kind(), "interval");

    // one-shot claim is spent after the first dispatch.
    let one_shot = create_job(&jobs, new_prompt_job("in 1h", "once"), false).unwrap();
    assert!(claim_dispatch(&jobs, &one_shot.id).unwrap());
    assert!(!claim_dispatch(&jobs, &one_shot.id).unwrap());
    let stored = jobs.get(&one_shot.id).unwrap().unwrap();
    assert_eq!(stored.state, "completed");
    assert!(!stored.enabled);

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn updating_after_a_manual_run_keeps_the_one_shot_scheduled() {
    let root = temp_root("once-update");
    let paths = test_paths(&root);
    let jobs = Jobs::new(&paths, zone());

    let job = create_job(&jobs, new_prompt_job("in 1h", "once"), false).unwrap();
    let original_next = job.next_run_at.clone();
    let stamp = RunStamp {
        success: true,
        manual: true,
        ladder_rung: false,
        cancelled: false,
        error: None,
        delivery_error: None,
    };
    mark_job_run(&jobs, &job.id, stamp).unwrap();

    // A manual run does not consume the one-shot; editing the prompt must
    // leave the original scheduled run in place.
    let updated = update_job(
        &jobs,
        false,
        &job.id,
        JobPatch {
            prompt: Some("updated".to_string()),
            ..JobPatch::default()
        },
    )
    .unwrap();
    assert_eq!(updated.state, "scheduled");
    assert!(updated.enabled);
    assert_eq!(updated.next_run_at, original_next);
    assert_eq!(updated.repeat.completed, 0);

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn pausing_and_resuming_after_a_manual_run_keeps_the_one_shot_scheduled() {
    let root = temp_root("once-pause-resume");
    let paths = test_paths(&root);
    let jobs = Jobs::new(&paths, zone());

    let job = create_job(&jobs, new_prompt_job("in 1h", "once"), false).unwrap();
    let original_next = job.next_run_at.clone();
    mark_job_run(
        &jobs,
        &job.id,
        RunStamp {
            success: true,
            manual: true,
            ladder_rung: false,
            cancelled: false,
            error: None,
            delivery_error: None,
        },
    )
    .unwrap();
    pause_job(&jobs, &job.id, Some("maintenance".to_string())).unwrap();
    let resumed = resume_job(&jobs, &job.id).unwrap();
    assert_eq!(resumed.state, "scheduled");
    assert!(resumed.enabled);
    assert_eq!(resumed.next_run_at, original_next);
    assert_eq!(resumed.repeat.completed, 0);

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn normalize_reports_a_schedule_error_instead_of_completing() {
    let root = temp_root("once-normalize-error");
    let paths = test_paths(&root);
    let jobs = Jobs::new(&paths, zone());

    let mut job = create_job(&jobs, new_prompt_job("every 5m", "check"), false).unwrap();
    job.schedule = crate::cron::schedule::Schedule::Interval {
        seconds: u64::MAX,
        display: "every huge".to_string(),
    };
    job.next_run_at = None;
    job.state = "scheduled".to_string();
    job.enabled = true;
    normalize_record(&mut job, zone());
    assert_eq!(job.state, "error");
    assert!(!job.enabled);
    assert!(
        job.last_error
            .as_deref()
            .is_some_and(|error| error.contains("间隔")),
        "{:?}",
        job.last_error
    );

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn normalize_restores_a_manual_run_one_shot() {
    let root = temp_root("once-normalize");
    let paths = test_paths(&root);
    let jobs = Jobs::new(&paths, zone());

    let mut job = create_job(&jobs, new_prompt_job("in 1h", "once"), false).unwrap();
    job.next_run_at = None;
    job.last_run_at = Some(chrono::Utc::now().to_rfc3339());
    job.state = "scheduled".to_string();
    job.enabled = true;
    normalize_record(&mut job, zone());

    assert!(job.next_run_at.is_some());
    assert_eq!(job.state, "scheduled");
    assert!(job.enabled);

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn create_rejects_past_one_shot_and_bad_config() {
    let root = temp_root("validate-cron");
    let paths = test_paths(&root);
    let jobs = Jobs::new(&paths, zone());
    let err = create_job(&jobs, new_prompt_job("2020-01-01T00:00:00", "past"), false).unwrap_err();
    assert!(err.to_string().contains("一次性时间"), "{err}");

    let mut missing_script = new_prompt_job("every 5m", "run");
    missing_script.no_agent = true;
    let err = create_job(&jobs, missing_script, false).unwrap_err();
    assert!(err.to_string().contains("script"), "{err}");

    let err = create_job(
        &jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("hi".to_string()),
            deliver: Some("telegram".to_string()),
            ..NewJob::default()
        },
        false,
    )
    .unwrap_err();
    assert!(err.to_string().contains("Telegram"), "{err}");

    let err = create_job(
        &jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("hi".to_string()),
            timezone: Some("Mars/Olympus".to_string()),
            ..NewJob::default()
        },
        false,
    )
    .unwrap_err();
    assert!(err.to_string().contains("未知时区"), "{err}");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn mark_job_run_tracks_streaks_and_completion() {
    let root = temp_root("mark-cron");
    let paths = test_paths(&root);
    let jobs = Jobs::new(&paths, zone());
    let job = create_job(&jobs, new_prompt_job("every 5m", "check"), false).unwrap();

    let failed = mark_job_run(
        &jobs,
        &job.id,
        RunStamp {
            success: false,
            manual: false,
            ladder_rung: false,
            cancelled: false,
            error: Some("boom"),
            delivery_error: None,
        },
    )
    .unwrap();
    assert_eq!(failed.last_status.as_deref(), Some("error"));
    assert_eq!(failed.failure_streak, 1);
    assert!(failed.last_failure.is_some());
    assert_eq!(failed.repeat.completed, 1);

    let ok = mark_job_run(
        &jobs,
        &job.id,
        RunStamp {
            success: true,
            manual: false,
            ladder_rung: false,
            cancelled: false,
            error: None,
            delivery_error: None,
        },
    )
    .unwrap();
    assert_eq!(ok.last_status.as_deref(), Some("ok"));
    assert_eq!(ok.failure_streak, 0);
    assert!(ok.last_failure.is_some(), "last_failure survives success");

    let delivery = mark_job_run(
        &jobs,
        &job.id,
        RunStamp {
            success: true,
            manual: false,
            ladder_rung: false,
            cancelled: false,
            error: None,
            delivery_error: Some("chat not found"),
        },
    )
    .unwrap();
    assert_eq!(delivery.last_status.as_deref(), Some("delivery_failed"));
    assert_eq!(delivery.failure_streak, 0);
    assert_eq!(
        delivery.last_delivery_error.as_deref(),
        Some("chat not found")
    );

    // A failed run stays `error` even when its notice could not be sent.
    let failed_notice = mark_job_run(
        &jobs,
        &job.id,
        RunStamp {
            success: false,
            manual: false,
            ladder_rung: false,
            cancelled: false,
            error: Some("provider down"),
            delivery_error: Some("telegram unavailable"),
        },
    )
    .unwrap();
    assert_eq!(failed_notice.last_status.as_deref(), Some("error"));
    assert_eq!(failed_notice.failure_streak, 1);
    assert_eq!(
        failed_notice.last_delivery_error.as_deref(),
        Some("telegram unavailable")
    );

    // A manual run does not advance repeat or the next run.
    let before = jobs.get(&job.id).unwrap().unwrap();
    let manual = mark_job_run(
        &jobs,
        &job.id,
        RunStamp {
            success: true,
            manual: true,
            ladder_rung: false,
            cancelled: false,
            error: None,
            delivery_error: None,
        },
    )
    .unwrap();
    assert_eq!(manual.repeat.completed, before.repeat.completed);
    assert_eq!(manual.next_run_at, before.next_run_at);
    assert_eq!(manual.state, before.state);

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn advance_skips_jobs_edited_after_scan() {
    let root = temp_root("advance-cron");
    let paths = test_paths(&root);
    let jobs = Jobs::new(&paths, zone());
    let job = create_job(&jobs, new_prompt_job("every 5m", "check"), false).unwrap();
    let next = job.next_run_at.clone().unwrap();
    let fingerprint = job.schedule.fingerprint();

    let skipped = advance_next_runs(
        &jobs,
        &[(job.id.clone(), next.clone(), "interval:999".to_string())],
    )
    .unwrap();
    assert_eq!(skipped, vec![job.id.clone()]);
    assert_eq!(
        jobs.get(&job.id).unwrap().unwrap().next_run_at,
        Some(next.clone())
    );

    let skipped = advance_next_runs(&jobs, &[(job.id.clone(), next, fingerprint)]).unwrap();
    assert!(skipped.is_empty());
    let stored = jobs.get(&job.id).unwrap().unwrap();
    assert_ne!(stored.next_run_at, job.next_run_at);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn legacy_schedule_parse_is_kept_for_doctor() {
    let mut job = CronJob {
        id: "abc".to_string(),
        name: "broken".to_string(),
        prompt: "x".to_string(),
        skills: Vec::new(),
        skill: None,
        schedule: parse_schedule("every 5m", zone()).unwrap(),
        legacy_schedule: Some("每天".to_string()),
        schedule_display: "every 5m".to_string(),
        repeat: Repeat::default(),
        enabled: true,
        state: "error".to_string(),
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
    };
    normalize_record(&mut job, zone());
    assert_eq!(job.legacy_schedule.as_deref(), Some("每天"));
    assert_eq!(job.state, "error");
    assert_eq!(job.schedule_display, "every 5m");
}
