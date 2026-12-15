use anyhow::{Context, Result, bail};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::sync::{Notify, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::config::{Config, CronConfig};
use crate::cron::jobs::Jobs;
use crate::cron::schedule::JobZone;
use crate::cron::store::CronStore;
use crate::paths::PishPaths;

/// A manual run request, handed to the scheduler task.
#[derive(Debug, Clone)]
pub struct CronTrigger {
    pub job_id: String,
    pub prompt: Option<String>,
    pub source: String,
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
    pub trigger_tx: UnboundedSender<CronTrigger>,
    pub in_flight: Mutex<HashMap<String, InFlight>>,
    pub parallel: Option<Arc<Semaphore>>,
    deleting: Mutex<HashSet<String>>,
    cancel_root: CancellationToken,
    shutting_down: std::sync::atomic::AtomicBool,
}

impl CronService {
    pub async fn new(
        paths: &PishPaths,
        config: &Config,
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
            trigger_tx,
            in_flight: Mutex::new(HashMap::new()),
            parallel,
            deleting: Mutex::new(HashSet::new()),
            cancel_root: CancellationToken::new(),
            shutting_down: std::sync::atomic::AtomicBool::new(false),
        });
        Ok((service, trigger_rx))
    }

    pub fn zone(&self) -> JobZone {
        self.jobs.default_zone()
    }

    /// Register a run and hand back its cancellation token.
    pub fn begin(&self, job_id: &str, execution_id: &str) -> Result<CancellationToken> {
        let mut in_flight = self.in_flight.lock().expect("lock poisoned");
        if self
            .deleting
            .lock()
            .expect("lock poisoned")
            .contains(job_id)
        {
            bail!("job is being deleted");
        }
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

    /// Mark a run finished and wake anyone waiting on it. Only the execution
    /// that owns the slot may release it; a losing concurrent dispatch must
    /// never remove the winner's in-flight entry.
    pub fn finish(&self, job_id: &str, execution_id: &str) {
        let removed = {
            let mut in_flight = self.in_flight.lock().expect("lock poisoned");
            let owned = in_flight
                .get(job_id)
                .is_some_and(|entry| entry.execution_id == execution_id);
            owned.then(|| in_flight.remove(job_id)).flatten()
        };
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

    /// Prevent new dispatches while a job is being deleted.
    pub fn mark_deleting(&self, job_id: &str) {
        self.deleting
            .lock()
            .expect("lock poisoned")
            .insert(job_id.to_string());
    }

    pub fn unmark_deleting(&self, job_id: &str) {
        self.deleting.lock().expect("lock poisoned").remove(job_id);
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
        let Some(notified) = ({
            let in_flight = self.in_flight.lock().expect("lock poisoned");
            match in_flight.get(job_id) {
                Some(entry) => {
                    entry.cancel.cancel();
                    // Register the waiter while still holding the registry lock:
                    // a finish between lock release and first poll would otherwise
                    // wake nobody and stall deletion for the full timeout.
                    Some(entry.done.clone().notified_owned())
                }
                None => None,
            }
        }) else {
            return false;
        };
        tokio::time::timeout(timeout, notified).await.is_ok()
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

    /// Incident de-duplication window for repeated failure alerts.
    pub fn repeat_alert_after(&self) -> Option<std::time::Duration> {
        let hours = self.cfg.failure_repeat_alert_hours;
        if !hours.is_finite() || hours <= 0.0 {
            return None;
        }
        std::time::Duration::try_from_secs_f64(hours * 3600.0).ok()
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
        let (cron, _trigger_rx) = CronService::new(&paths, &config).await.unwrap();

        let token = cron.begin("job-1", "exec-1").unwrap();
        assert!(cron.is_running("job-1"));
        assert_eq!(cron.running_ids(), vec!["job-1".to_string()]);
        assert!(cron.begin("job-1", "exec-2").is_err());
        assert!(cron.cancel("job-1"));
        assert!(token.is_cancelled());
        assert!(!cron.cancel("missing"));
        cron.finish("job-1", "exec-1");
        assert!(!cron.is_running("job-1"));

        let _ = std::fs::remove_dir_all(root);
    }
}
