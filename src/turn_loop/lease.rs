use anyhow::Result;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::store::{SessionLease, Store};

const LEASE_TTL: Duration = Duration::from_secs(300);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(60);
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(30);
const ACQUIRE_POLL: Duration = Duration::from_millis(100);

/// Why acquiring the session turn lease failed, kept typed so the turn loop
/// can report cancellation, contention and store failures distinctly.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LeaseAcquireError {
    #[error("session turn lease cancelled")]
    Cancelled,
    #[error("session turn lease busy")]
    Busy,
    #[error(transparent)]
    Store(#[from] anyhow::Error),
}

/// Owns the durable session turn lease while a user-visible turn runs.
///
/// The heartbeat cancels the turn when the lease is lost, so a second process
/// (or a stale generation) can never write to the same session concurrently.
pub(crate) struct TurnLeaseGuard {
    store: Store,
    lease: Option<SessionLease>,
    heartbeat: Option<tokio::task::JoinHandle<()>>,
}

impl TurnLeaseGuard {
    pub(crate) async fn acquire(
        store: &Store,
        session_id: &str,
        holder: &str,
        cancel: CancellationToken,
        cancel_reason: Arc<Mutex<Option<String>>>,
    ) -> Result<Self, LeaseAcquireError> {
        let deadline = Instant::now() + ACQUIRE_TIMEOUT;
        let lease = loop {
            if cancel.is_cancelled() {
                return Err(LeaseAcquireError::Cancelled);
            }
            if let Some(lease) = store
                .acquire_turn_lease(session_id, holder, LEASE_TTL)
                .await
                .map_err(LeaseAcquireError::Store)?
            {
                break lease;
            }
            if Instant::now() >= deadline {
                return Err(LeaseAcquireError::Busy);
            }
            tokio::select! {
                _ = cancel.cancelled() => return Err(LeaseAcquireError::Cancelled),
                _ = tokio::time::sleep(ACQUIRE_POLL) => {}
            }
        };

        log::debug!(
            "已获取回合租约: {}（代次 {}，截止 {}）",
            lease.session_id,
            lease.generation,
            lease.expires_at
        );
        let heartbeat_store = store.clone();
        let heartbeat_lease = lease.clone();
        let heartbeat_cancel = cancel.clone();
        let heartbeat = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(HEARTBEAT_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = heartbeat_cancel.cancelled() => break,
                    _ = ticker.tick() => {}
                }
                match heartbeat_store
                    .refresh_turn_lease(&heartbeat_lease, LEASE_TTL)
                    .await
                {
                    Ok(true) => {}
                    Ok(false) => {
                        log::warn!("回合租约丢失，会话 {}", heartbeat_lease.session_id);
                        set_reason(&cancel_reason, "lease_lost");
                        heartbeat_cancel.cancel();
                        break;
                    }
                    Err(err) => {
                        log::warn!("回合租约刷新失败: {err:#}");
                        set_reason(&cancel_reason, "lease_lost");
                        heartbeat_cancel.cancel();
                        break;
                    }
                }
            }
        });

        Ok(Self {
            store: store.clone(),
            lease: Some(lease),
            heartbeat: Some(heartbeat),
        })
    }

    /// Release the lease. Safe to call once; `Drop` only aborts the heartbeat.
    pub(crate) async fn release(&mut self) {
        if let Some(heartbeat) = self.heartbeat.take() {
            heartbeat.abort();
        }
        if let Some(lease) = self.lease.take()
            && let Err(err) = self.store.release_turn_lease(&lease).await
        {
            log::warn!("释放 turn lease 失败: {err:#}");
        }
    }
}

impl Drop for TurnLeaseGuard {
    fn drop(&mut self) {
        if let Some(heartbeat) = self.heartbeat.take() {
            heartbeat.abort();
        }
    }
}

fn set_reason(reason: &Arc<Mutex<Option<String>>>, value: &str) {
    *reason.lock().expect("lock poisoned") = Some(value.to_string());
}
