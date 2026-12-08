//! Single-channel cron delivery (Telegram whitelist user or local-only).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::config::TelegramConfig;
use crate::cron::jobs::CronJob;

pub type DeliveryFuture<'a> = Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + 'a>>;

/// Anything that can push a message to the whitelisted chat.
pub trait CronDelivery: Send + Sync {
    fn send<'a>(&'a self, chat_id: i64, text: &'a str) -> DeliveryFuture<'a>;
}

pub struct TelegramDelivery {
    client: Arc<crate::telegram::TelegramClient>,
    config: TelegramConfig,
}

impl TelegramDelivery {
    pub fn new(client: Arc<crate::telegram::TelegramClient>, config: TelegramConfig) -> Self {
        Self { client, config }
    }
}

impl CronDelivery for TelegramDelivery {
    fn send<'a>(&'a self, chat_id: i64, text: &'a str) -> DeliveryFuture<'a> {
        Box::pin(async move {
            crate::telegram::send_text(&self.client, &self.config, chat_id, text).await
        })
    }
}

/// Test double: records every message instead of calling Telegram.
#[cfg(test)]
#[derive(Default)]
pub struct RecordingDelivery {
    pub sent: std::sync::Mutex<Vec<(i64, String)>>,
}

#[cfg(test)]
impl RecordingDelivery {
    pub fn messages(&self) -> Vec<(i64, String)> {
        self.sent.lock().expect("lock poisoned").clone()
    }
}

#[cfg(test)]
impl CronDelivery for RecordingDelivery {
    fn send<'a>(&'a self, chat_id: i64, text: &'a str) -> DeliveryFuture<'a> {
        self.sent
            .lock()
            .expect("lock poisoned")
            .push((chat_id, text.to_string()));
        Box::pin(async { Ok(()) })
    }
}

/// The only outbound chat for cron: the Telegram whitelist user.
pub fn chat_id(telegram: &TelegramConfig) -> Option<i64> {
    telegram
        .allowed_user_id
        .map(|id| id as i64)
        .filter(|id| *id > 0)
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
        "Cronjob Response: {}\nJob ID: {}\n----------------\n{}\n----------------\nTo stop or manage this job: pish cron pause {id} | pish cron resume {id} | pish cron remove {id}",
        job.name,
        job.id,
        content.trim(),
        id = job.id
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
        "⚠ Cron job '{}' failed\n\n{}\n\nJob: {}\nTime: {}\nRun again: pish cron run {}\nPause: pish cron pause {}",
        job.name,
        error.trim(),
        job.id,
        chrono::Utc::now().to_rfc3339(),
        job.id,
        job.id
    );
    if let Some(extra) = extra.filter(|value| !value.trim().is_empty()) {
        text.push_str("\n\n");
        text.push_str(extra.trim());
    }
    if nudge_threshold > 0 && streak >= nudge_threshold {
        text.push_str(&format!(
            "\nThis job has failed {streak} runs in a row — worth a review. Fix its prompt/config, or pause it with pish cron pause {id} (resume/remove also available) to stop the noise.",
            id = job.id
        ));
    }
    text
}

/// Delivery used when no channel is configured: a cron run still records its
/// output in the ledger, it just does not push it anywhere.
pub struct NoopDelivery;

impl CronDelivery for NoopDelivery {
    fn send<'a>(&'a self, _chat_id: i64, _text: &'a str) -> DeliveryFuture<'a> {
        Box::pin(async { Err(anyhow::anyhow!("未配置投递通道")) })
    }
}

/// Delivery over the daemon's shared client. Cron never builds its own `Bot`:
/// the connection pool belongs to the process, not to one delivery.
pub fn delivery(
    client: Option<&Arc<crate::telegram::TelegramClient>>,
    telegram: &TelegramConfig,
) -> Arc<dyn CronDelivery> {
    match client.filter(|_| telegram.enabled()) {
        Some(client) => Arc::new(TelegramDelivery::new(client.clone(), telegram.clone())),
        None => Arc::new(NoopDelivery),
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
        assert!(text.contains("pish cron pause abc123"), "{text}");
        assert!(
            text.trim_end().ends_with("pish cron remove abc123"),
            "{text}"
        );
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

    #[test]
    fn chat_id_requires_whitelist_user() {
        let mut config = TelegramConfig {
            bot_token: "t".to_string(),
            allowed_user_id: Some(42),
            ..TelegramConfig::default()
        };
        assert_eq!(chat_id(&config), Some(42));
        config.allowed_user_id = None;
        assert_eq!(chat_id(&config), None);
    }
}
