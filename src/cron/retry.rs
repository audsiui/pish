//! Retry ladder for runs that never reached the model, and provider quota holds.

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use regex::Regex;
use std::sync::LazyLock;
use std::time::Duration;

use crate::cron::jobs::{CronJob, RetryState};
use crate::cron::schedule::{JobZone, Schedule, compute_next_run};
use crate::session::Session;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryCause {
    ModelUnreachable,
    StorageBusy,
}

impl RetryCause {
    pub fn label(self) -> &'static str {
        match self {
            Self::ModelUnreachable => "model_unreachable",
            Self::StorageBusy => "storage_busy",
        }
    }

    pub fn delays(self) -> &'static [u64] {
        match self {
            Self::ModelUnreachable => &[300, 900, 1800],
            Self::StorageBusy => &[60, 300],
        }
    }
}

/// Covers provider/reqwest strings plus pish's own Chinese timeout error.
pub fn looks_unreachable(error: &str) -> bool {
    static UNREACHABLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)timeout|timed out|connect|connection|dns|network|unreachable|temporarily|sending request|client error|5\d\d|超时|连接|网络",
        ).expect("static regex is valid")
    });
    UNREACHABLE.is_match(error)
}

/// Only classify failures that happened before the model produced anything.
pub fn classify_failure(error: &str, session: Option<&Session>) -> Option<RetryCause> {
    let lower = error.to_ascii_lowercase();
    if lower.contains("database is locked") || lower.contains("database is busy") {
        return Some(RetryCause::StorageBusy);
    }
    if !looks_unreachable(error) {
        return None;
    }
    let session = session?;
    let touched_model = session
        .messages_snapshot()
        .iter()
        .any(|message| matches!(message.role.as_str(), "assistant" | "tool"));
    if touched_model {
        return None;
    }
    Some(RetryCause::ModelUnreachable)
}

/// Delay before the next attempt for `attempt` (1-based), if any remain.
pub fn retry_delay(cause: RetryCause, attempt: u32) -> Option<Duration> {
    let delays = cause.delays();
    let index = usize::try_from(attempt.checked_sub(1)?).ok()?;
    delays
        .get(index)
        .map(|seconds| Duration::from_secs(*seconds))
}

/// Park a recurring job on the retry instant unless its natural run comes first.
pub fn plan_retry(
    job: &CronJob,
    cause: RetryCause,
    attempt: u32,
    zone: JobZone,
) -> Option<(RetryState, String)> {
    if job.schedule.is_once() || !job.enabled || job.is_paused() {
        return None;
    }
    let delay = retry_delay(cause, attempt)?;
    let now = Utc::now();
    let at = now + ChronoDuration::from_std(delay).ok()?;
    let natural = compute_next_run(&job.schedule, Some(&now.to_rfc3339()), zone)
        .ok()
        .flatten()
        .and_then(|value| crate::cron::schedule::parse_instant(Some(&value)));
    if natural.is_some_and(|natural| natural <= at) {
        return None;
    }
    let at_text = zone.render(at);
    Some((
        RetryState {
            attempt,
            at: at_text.clone(),
            expr: job.schedule.fingerprint(),
            cause: cause.label().to_string(),
        },
        at_text,
    ))
}

/// Seconds requested by a `retry after Ns` provider error.
pub fn quota_hold_seconds(error: &str) -> Option<u64> {
    static RETRY_AFTER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)retry after\s+(\d+)\s*s").expect("static regex is valid")
    });
    RETRY_AFTER
        .captures(error)
        .and_then(|captures| captures.get(1))
        .and_then(|value| value.as_str().parse::<u64>().ok())
        .map(|seconds| seconds.clamp(30, 3600))
}

/// Where to schedule a job once the provider's usage window reopens.
pub fn quota_hold_plan(
    schedule: &Schedule,
    seconds: u64,
    zone: JobZone,
) -> Option<(String, String)> {
    let seconds = seconds.clamp(30, 3600);
    let delta = i64::try_from(seconds).ok()?.checked_add(60)?;
    let until = Utc::now() + ChronoDuration::try_seconds(delta)?;
    let next = match schedule {
        Schedule::Once { .. } => return None,
        Schedule::Interval { .. } => zone.render(until),
        Schedule::Cron { expr, .. } => zone.next_cron(expr, until).ok().flatten()?.to_rfc3339(),
    };
    Some((zone.render(until), next))
}

/// True when the stored hold instant is still in the future.
pub fn hold_active(hold_until: Option<&str>, now: DateTime<Utc>) -> bool {
    crate::cron::schedule::parse_instant(hold_until).is_some_and(|until| until > now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cron::jobs::{CronJob, Repeat};
    use crate::cron::schedule::parse_schedule;
    use crate::paths::PishPaths;
    use crate::store::Store;

    fn job(schedule: &str) -> CronJob {
        let zone = JobZone::from_config(Some("UTC")).unwrap();
        CronJob {
            id: "job-1".to_string(),
            name: "watch".to_string(),
            prompt: "p".to_string(),
            skills: Vec::new(),
            skill: None,
            schedule: parse_schedule(schedule, zone).unwrap(),
            legacy_schedule: None,
            schedule_display: schedule.to_string(),
            repeat: Repeat::default(),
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

    fn paths(root: &std::path::Path) -> PishPaths {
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

    #[tokio::test]
    async fn retry_ladder_and_quota_hold() {
        let root = std::env::temp_dir().join(format!("pish-retry-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let paths = paths(&root);
        paths.ensure().unwrap();
        let store = Store::open(&paths).await.unwrap();
        let session = {
            // No session at all: still classified by the error text.
            let cause = classify_failure("connection refused", None);
            assert!(
                cause.is_none(),
                "without a session we cannot prove it never reached the model"
            );
            None::<Session>
        };
        let _ = session;

        // A session with only the initial user message qualifies.
        let sessions = crate::session::SessionManager::new(
            store.clone(),
            root.join("ws"),
            root.join("shell"),
            root.join("attachments"),
        );
        std::fs::create_dir_all(root.join("ws")).unwrap();
        let created = sessions.create("m", "system".to_string()).await.unwrap();
        created
            .push_message(&store, "user", "run it")
            .await
            .unwrap();
        let cause = classify_failure("connection reset by peer", Some(&created)).unwrap();
        assert_eq!(cause, RetryCause::ModelUnreachable);
        assert_eq!(retry_delay(cause, 1), Some(Duration::from_secs(300)));
        assert_eq!(retry_delay(cause, 3), Some(Duration::from_secs(1800)));
        assert_eq!(retry_delay(cause, 4), None);

        // Once the model answered, it is not an unreachable failure.
        created
            .push_message(&store, "assistant", "hi")
            .await
            .unwrap();
        assert!(classify_failure("connection reset", Some(&created)).is_none());

        let zone = JobZone::from_config(Some("UTC")).unwrap();
        let interval_job = job("every 1h");
        let (retry, at) = plan_retry(&interval_job, cause, 1, zone).unwrap();
        assert_eq!(retry.attempt, 1);
        assert_eq!(retry.at, at);
        assert_eq!(retry.expr, interval_job.schedule.fingerprint());
        assert!(
            crate::cron::schedule::parse_instant(Some(&at)).unwrap()
                > Utc::now() + ChronoDuration::seconds(240)
        );

        // A natural run sooner than the retry delay is not parked.
        let soon = job("every 1m");
        assert!(plan_retry(&soon, cause, 1, zone).is_none());

        assert_eq!(quota_hold_seconds("429 retry after 120s"), Some(120));
        assert_eq!(quota_hold_seconds("429 retry after 1s"), Some(30));
        assert_eq!(
            quota_hold_seconds("429 retry after 18446744073709551615s"),
            Some(3600)
        );
        assert_eq!(quota_hold_seconds("no limit here"), None);
        let (huge_until, _) = quota_hold_plan(&interval_job.schedule, u64::MAX, zone).unwrap();
        let huge_until = crate::cron::schedule::parse_instant(Some(&huge_until)).unwrap();
        assert!(huge_until <= Utc::now() + ChronoDuration::seconds(3700));
        let (until, next) = quota_hold_plan(&interval_job.schedule, 120, zone).unwrap();
        let until_instant = crate::cron::schedule::parse_instant(Some(&until)).unwrap();
        assert!(until_instant >= Utc::now() + ChronoDuration::seconds(170));
        let next_instant = crate::cron::schedule::parse_instant(Some(&next)).unwrap();
        assert!(next_instant >= until_instant);
        assert!(hold_active(Some(&until), Utc::now()));
        assert!(!hold_active(None, Utc::now()));

        drop(created);
        drop(store);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn unreachable_error_texts_are_recognised() {
        // Exactly what pish records when the provider is down.
        assert!(looks_unreachable(
            "http error: error sending request for url (http://127.0.0.1:1/v1/chat/completions)"
        ));
        assert!(looks_unreachable("模型请求超时: 30s"));
        assert!(looks_unreachable("HTTP 503 service unavailable"));
        assert!(!looks_unreachable("model returned garbage"));
    }

    #[test]
    fn storage_busy_is_classified_first() {
        assert_eq!(
            classify_failure("database is locked", None),
            Some(RetryCause::StorageBusy)
        );
        assert_eq!(
            retry_delay(RetryCause::StorageBusy, 2),
            Some(Duration::from_secs(300))
        );
        assert_eq!(retry_delay(RetryCause::StorageBusy, 3), None);
        assert!(classify_failure("model returned garbage", None).is_none());
        assert_eq!(
            classify_failure("HTTP 503 service unavailable", None),
            None,
            "without a session the unreachable cause needs a session snapshot"
        );
    }
}
