//! Shared cron state: job store, ledger, delivery, in-flight registry, and the
//! trigger channel used by IPC and tools.

use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::sync::{Notify, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::config::{Config, CronConfig, TelegramConfig};
use crate::cron::delivery::{self, CronDelivery, DeliveryOutcome};
use crate::cron::jobs::{CronJob, Jobs};
use crate::cron::schedule::JobZone;
use crate::cron::store::CronStore;
use crate::paths::PishPaths;
use crate::session::SessionNotice;

/// A manual run request, handed to the scheduler task.
#[derive(Debug, Clone)]
pub struct CronTrigger {
    pub job_id: String,
    pub prompt: Option<String>,
    pub source: String,
    /// Where to post the result summary when the run was triggered by a tool.
    pub notify_session: Option<(String, Option<String>)>,
}

#[derive(Debug)]
pub struct InFlight {
    pub execution_id: String,
    pub cancel: CancellationToken,
    pub done: Arc<Notify>,
}

pub struct CronService {
    pub jobs: Jobs,
    pub store: CronStore,
    pub cfg: CronConfig,
    pub telegram: TelegramConfig,
    pub notice_tx: UnboundedSender<SessionNotice>,
    pub trigger_tx: UnboundedSender<CronTrigger>,
    pub in_flight: Mutex<HashMap<String, InFlight>>,
    pub delivery: Arc<dyn CronDelivery>,
    pub parallel: Option<Arc<Semaphore>>,
    cancel_root: CancellationToken,
    shutting_down: std::sync::atomic::AtomicBool,
}

impl CronService {
    pub async fn new(
        paths: &PishPaths,
        config: &Config,
        notice_tx: UnboundedSender<SessionNotice>,
        telegram_client: Option<&Arc<crate::telegram::TelegramClient>>,
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<CronTrigger>)> {
        let delivery = delivery::delivery(telegram_client, &config.telegram);
        Self::build(paths, config, notice_tx, delivery).await
    }

    #[cfg(test)]
    pub async fn new_with_delivery(
        paths: &PishPaths,
        config: &Config,
        notice_tx: UnboundedSender<SessionNotice>,
        delivery: Arc<dyn CronDelivery>,
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<CronTrigger>)> {
        Self::build(paths, config, notice_tx, delivery).await
    }

    async fn build(
        paths: &PishPaths,
        config: &Config,
        notice_tx: UnboundedSender<SessionNotice>,
        delivery: Arc<dyn CronDelivery>,
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<CronTrigger>)> {
        let zone = JobZone::from_config(config.cron.timezone.as_deref())
            .context("cron.timezone 配置非法")?;
        let jobs = Jobs::new(paths, zone);
        let store = CronStore::open(paths).await?;
        let parallel = config
            .cron
            .max_parallel()
            .map(|limit| Arc::new(Semaphore::new(limit)));
        let (trigger_tx, trigger_rx) = mpsc::unbounded_channel();
        let service = Arc::new(Self {
            jobs,
            store,
            cfg: config.cron.clone(),
            telegram: config.telegram.clone(),
            notice_tx,
            trigger_tx,
            in_flight: Mutex::new(HashMap::new()),
            delivery,
            parallel,
            cancel_root: CancellationToken::new(),
            shutting_down: std::sync::atomic::AtomicBool::new(false),
        });
        Ok((service, trigger_rx))
    }

    pub fn zone(&self) -> JobZone {
        self.jobs.default_zone()
    }

    pub fn chat_id(&self) -> Option<i64> {
        delivery::chat_id(&self.telegram)
    }

    /// Register a run and hand back its cancellation token.
    pub fn begin(&self, job_id: &str, execution_id: &str) -> Result<CancellationToken> {
        let mut in_flight = self.in_flight.lock().expect("lock poisoned");
        if in_flight.contains_key(job_id) {
            bail!("job is already running");
        }
        let cancel = self.cancel_root.child_token();
        in_flight.insert(
            job_id.to_string(),
            InFlight {
                execution_id: execution_id.to_string(),
                cancel: cancel.clone(),
                done: Arc::new(Notify::new()),
            },
        );
        Ok(cancel)
    }

    /// Mark a run finished and wake anyone waiting on it.
    pub fn finish(&self, job_id: &str) {
        let removed = self.in_flight.lock().expect("lock poisoned").remove(job_id);
        if let Some(in_flight) = removed {
            log::debug!(
                "cron job {job_id} finished (execution {})",
                in_flight.execution_id
            );
            in_flight.done.notify_waiters();
        }
    }

    pub fn is_running(&self, job_id: &str) -> bool {
        self.in_flight
            .lock()
            .expect("lock poisoned")
            .contains_key(job_id)
    }

    pub fn running_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .in_flight
            .lock()
            .expect("lock poisoned")
            .keys()
            .cloned()
            .collect();
        ids.sort();
        ids
    }

    pub fn cancel(&self, job_id: &str) -> bool {
        let in_flight = self.in_flight.lock().expect("lock poisoned");
        match in_flight.get(job_id) {
            Some(entry) => {
                entry.cancel.cancel();
                true
            }
            None => false,
        }
    }

    /// Cancel a run and wait up to `timeout` for it to record its outcome.
    pub async fn cancel_and_wait(&self, job_id: &str, timeout: std::time::Duration) -> bool {
        let Some(done) = ({
            let in_flight = self.in_flight.lock().expect("lock poisoned");
            match in_flight.get(job_id) {
                Some(entry) => {
                    entry.cancel.cancel();
                    Some(entry.done.clone())
                }
                None => None,
            }
        }) else {
            return false;
        };
        tokio::time::timeout(timeout, done.notified()).await.is_ok()
    }

    /// Cancel every run; used when the daemon is shutting down.
    pub fn cancel_all(&self) {
        self.shutting_down
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let in_flight = self.in_flight.lock().expect("lock poisoned");
        for entry in in_flight.values() {
            entry.cancel.cancel();
        }
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Deliver a run's final response according to the job's channel settings.
    pub async fn deliver_text(&self, job: &CronJob, content: &str) -> DeliveryOutcome {
        let body = if job.wraps_response(&self.cfg) {
            delivery::wrap_response(job, content)
        } else {
            content.trim().to_string()
        };
        self.deliver_to(job.deliver_target(), &body).await
    }

    /// Deliver a failure notice to the job's failure channel.
    pub async fn deliver_failure(&self, job: &CronJob, text: &str) -> DeliveryOutcome {
        let body = if job.wraps_response(&self.cfg) {
            delivery::wrap_response(job, text)
        } else {
            text.to_string()
        };
        self.deliver_to(job.failure_target(), &body).await
    }

    async fn deliver_to(&self, target: &str, text: &str) -> DeliveryOutcome {
        match target {
            "local" => DeliveryOutcome::Local,
            "telegram" => {
                let Some(chat_id) = self.chat_id() else {
                    return DeliveryOutcome::Failed(
                        "Telegram 白名单用户未配置（telegram.allowed_user_id）".to_string(),
                    );
                };
                match self.delivery.send(chat_id, text).await {
                    Ok(()) => DeliveryOutcome::Delivered,
                    Err(err) => DeliveryOutcome::Failed(format!("{err:#}")),
                }
            }
            other => DeliveryOutcome::Failed(format!("未知投递目标: {other}")),
        }
    }

    /// Incident de-duplication window for repeated failure alerts.
    pub fn repeat_alert_after(&self) -> Option<std::time::Duration> {
        let hours = self.cfg.failure_repeat_alert_hours;
        (hours > 0.0).then(|| std::time::Duration::from_secs_f64(hours * 3600.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn in_flight_registry_tracks_cancel_and_finish() {
        let root = std::env::temp_dir().join(format!("pish-cron-service-{}", uuid::Uuid::new_v4()));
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
        let config = Config {
            api_base: "http://127.0.0.1:1/v1".to_string(),
            api_key: "k".to_string(),
            model: "m".to_string(),
            context_window: 1024,
            workspace: root.join("ws"),
            ..Config::default()
        };
        let (tx, _rx) = mpsc::unbounded_channel();
        let delivery = Arc::new(delivery::RecordingDelivery::default());
        let (cron, _trigger_rx) =
            CronService::new_with_delivery(&paths, &config, tx, delivery.clone())
                .await
                .unwrap();

        let token = cron.begin("job-1", "exec-1").unwrap();
        assert!(cron.is_running("job-1"));
        assert_eq!(cron.running_ids(), vec!["job-1".to_string()]);
        assert!(cron.begin("job-1", "exec-2").is_err());
        assert!(cron.cancel("job-1"));
        assert!(token.is_cancelled());
        assert!(!cron.cancel("missing"));
        cron.finish("job-1");
        assert!(!cron.is_running("job-1"));

        let job = crate::cron::jobs::create_job(
            &cron.jobs,
            false,
            crate::cron::jobs::NewJob {
                schedule: "every 5m".to_string(),
                prompt: Some("hi".to_string()),
                ..crate::cron::jobs::NewJob::default()
            },
        )
        .unwrap();
        let outcome = cron.deliver_text(&job, "hello").await;
        assert_eq!(outcome, DeliveryOutcome::Local);
        assert!(delivery.messages().is_empty());

        let mut telegram = config.clone();
        telegram.telegram = TelegramConfig {
            bot_token: "t".to_string(),
            allowed_user_id: Some(7),
            ..TelegramConfig::default()
        };
        let (tx, _rx) = mpsc::unbounded_channel();
        let delivery = Arc::new(delivery::RecordingDelivery::default());
        let (cron, _trigger_rx) =
            CronService::new_with_delivery(&paths, &telegram, tx, delivery.clone())
                .await
                .unwrap();
        let job = crate::cron::jobs::create_job(
            &cron.jobs,
            true,
            crate::cron::jobs::NewJob {
                schedule: "every 5m".to_string(),
                prompt: Some("hi".to_string()),
                deliver: Some("telegram".to_string()),
                ..crate::cron::jobs::NewJob::default()
            },
        )
        .unwrap();
        let outcome = cron.deliver_text(&job, "hello").await;
        assert_eq!(outcome, DeliveryOutcome::Delivered);
        let messages = delivery.messages();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].0, 7);
        assert!(
            messages[0].1.contains("Cronjob Response"),
            "{}",
            messages[0].1
        );

        let _ = std::fs::remove_dir_all(root);
    }
}
