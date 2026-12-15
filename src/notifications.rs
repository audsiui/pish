use std::sync::Arc;

use anyhow::Result;

use crate::attachments::StoredFile;
use crate::channel::{ChannelKind, DeliveryTarget};
use crate::cron::jobs::CronJob;
use crate::daemon::AppState;
use crate::store::NotificationRow;

/// A notification ready to be persisted before any channel delivery.
#[derive(Debug, Clone)]
pub struct NewNotification {
    pub channel: String,
    pub target: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub source_session_id: Option<String>,
    pub source_job_id: Option<String>,
    pub source_run_id: Option<String>,
    pub files: Vec<StoredFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryOutcome {
    Delivered,
    Local,
    Skipped,
    Failed(String),
}

impl DeliveryOutcome {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::Local => "local",
            Self::Skipped => "skipped",
            Self::Failed(_) => "failed",
        }
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            Self::Failed(error) => Some(error),
            _ => None,
        }
    }
}

/// Wrap a delivered body with the cron header/footer.
pub fn wrap_response(job: &CronJob, content: &str) -> String {
    format!(
        "Cronjob Response: {}\nJob ID: {}\n----------------\n{}\n----------------\nTo pause, resume, or remove this job, ask the assistant in chat.",
        job.name,
        job.id,
        content.trim()
    )
}

/// Failure notification text, optionally nudging after repeated failures.
pub fn failure_text(
    job: &CronJob,
    error: &str,
    streak: u32,
    nudge_threshold: u32,
    extra: Option<&str>,
) -> String {
    let mut text = format!(
        "⚠ Cron job '{}' failed\n\n{}\n\nJob: {}\nTime: {}\nAsk the assistant to run this job again, or to pause it.",
        job.name,
        error.trim(),
        job.id,
        chrono::Utc::now().to_rfc3339()
    );
    if let Some(extra) = extra.filter(|value| !value.trim().is_empty()) {
        text.push_str("\n\n");
        text.push_str(extra.trim());
    }
    if nudge_threshold > 0 && streak >= nudge_threshold {
        text.push_str(&format!(
            "\nThis job has failed {streak} runs in a row — worth a review. Fix its prompt/config, or ask the assistant to pause it (resume/remove also available) to stop the noise."
        ));
    }
    text
}

/// Persist a WebUI inbox notification and broadcast its arrival.
pub async fn publish_webui(state: &Arc<AppState>, new: NewNotification) -> Result<NotificationRow> {
    let row = state.sessions.store().insert_notification(new).await?;
    let info = crate::webui::view::notification_info(&row);
    let unread = state
        .sessions
        .store()
        .unread_notification_count(ChannelKind::WebUi.as_str())
        .await?
        .max(0) as u64;
    state.webui.publish_notification(info, unread);
    Ok(row)
}

/// Route one cron run result through its configured delivery target.
pub async fn deliver_cron(
    state: &Arc<AppState>,
    job: &CronJob,
    execution_id: &str,
    body: &str,
    files: &[StoredFile],
    failure: bool,
) -> DeliveryOutcome {
    deliver_cron_inner(state, job, execution_id, body, files, failure, None).await
}

#[cfg(test)]
pub(crate) async fn deliver_cron_with_sender(
    state: &Arc<AppState>,
    job: &CronJob,
    execution_id: &str,
    body: &str,
    files: &[StoredFile],
    failure: bool,
    sender: &dyn crate::telegram::outbox::TelegramSender,
) -> DeliveryOutcome {
    deliver_cron_inner(state, job, execution_id, body, files, failure, Some(sender)).await
}

async fn deliver_cron_inner(
    state: &Arc<AppState>,
    job: &CronJob,
    execution_id: &str,
    body: &str,
    files: &[StoredFile],
    failure: bool,
    sender: Option<&dyn crate::telegram::outbox::TelegramSender>,
) -> DeliveryOutcome {
    let target = if failure {
        job.failure_target()
    } else {
        job.delivery_target()
    };
    let kind = if failure {
        "cron_failure"
    } else {
        "cron_result"
    };
    let source_session_id = state
        .cron
        .store
        .get_execution(execution_id)
        .await
        .ok()
        .flatten()
        .and_then(|row| row.session_id);
    let notification = |channel: ChannelKind, target: String| NewNotification {
        channel: channel.as_str().to_string(),
        target,
        kind: kind.to_string(),
        title: job.name.clone(),
        body: body.to_string(),
        source_session_id: source_session_id.clone(),
        source_job_id: Some(job.id.clone()),
        source_run_id: Some(execution_id.to_string()),
        files: files.to_vec(),
    };

    match target {
        DeliveryTarget::WebUi => {
            let new = notification(ChannelKind::WebUi, "inbox".to_string());
            match publish_webui(state, new).await {
                Ok(_) => DeliveryOutcome::Delivered,
                Err(err) => DeliveryOutcome::Failed(format!("{err:#}")),
            }
        }
        DeliveryTarget::Telegram => {
            if !state.config.telegram.enabled() {
                return DeliveryOutcome::Failed("Telegram 未启用".to_string());
            }
            let Some(chat_id) = state
                .config
                .telegram
                .allowed_user_id
                .map(|id| id as i64)
                .filter(|id| *id > 0)
            else {
                return DeliveryOutcome::Failed(
                    "Telegram 白名单用户未配置（telegram.allowed_user_id）".to_string(),
                );
            };
            let result = match sender {
                Some(sender) => {
                    crate::telegram::outbox::enqueue_and_send_with(
                        state, chat_id, body, None, sender,
                    )
                    .await
                }
                None => crate::telegram::outbox::enqueue_and_send(state, chat_id, body, None).await,
            };
            match result {
                Ok(_) => DeliveryOutcome::Delivered,
                Err(err) => DeliveryOutcome::Failed(format!("{err:#}")),
            }
        }
        DeliveryTarget::Local => {
            let new = notification(ChannelKind::Local, "local".to_string());
            if let Err(err) = state.sessions.store().insert_notification(new).await {
                log::warn!("写入本地通知失败: {err:#}");
            }
            DeliveryOutcome::Local
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cron::jobs::CronJob;
    use crate::cron::schedule::{JobZone, parse_schedule};

    fn job() -> CronJob {
        CronJob {
            id: "abc123".to_string(),
            name: "daily".to_string(),
            prompt: "p".to_string(),
            skills: Vec::new(),
            skill: None,
            schedule: parse_schedule("every 5m", JobZone::Local).unwrap(),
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
            origin_channel: "telegram".to_string(),
            deliver: "telegram".to_string(),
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

    #[test]
    fn wrap_has_header_and_footer() {
        let text = wrap_response(&job(), "hello");
        assert!(text.starts_with("Cronjob Response: daily"), "{text}");
        assert!(text.contains("Job ID: abc123"), "{text}");
        assert!(text.contains("\nhello\n"), "{text}");
        assert!(text.contains("ask the assistant in chat"), "{text}");
        assert!(!text.contains("pish cron"), "{text}");
    }

    #[test]
    fn failure_text_nudges_only_after_threshold() {
        let text = failure_text(&job(), "boom", 2, 3, None);
        assert!(text.contains("⚠ Cron job 'daily' failed"), "{text}");
        assert!(text.contains("boom"), "{text}");
        assert!(!text.contains("worth a review"), "{text}");

        let text = failure_text(
            &job(),
            "boom",
            3,
            3,
            Some("Provider usage window closed; held until 2026-01-01T00:00:00Z."),
        );
        assert!(text.contains("failed 3 runs in a row"), "{text}");
        assert!(text.contains("held until"), "{text}");

        let text = failure_text(&job(), "boom", 9, 0, None);
        assert!(!text.contains("worth a review"), "{text}");
    }
}
