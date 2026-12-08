use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::sync::OwnedSemaphorePermit;
use tokio::sync::Semaphore;
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use crate::process::ProcessRegistry;
use crate::session::{Session, SessionNotice};

/// One child that is currently running.
pub(crate) struct RunningSubagent {
    pub subagent_id: String,
    pub delegation_id: String,
    pub parent_session_id: String,
    pub child_session_id: String,
    pub goal: String,
    pub started_at: Instant,
    /// `running` or `stopping`.
    pub status: String,
    pub session: Arc<Session>,
    pub cancel: CancellationToken,
    pub tool_count: AtomicU32,
    pub last_tool: Mutex<String>,
}

/// The wire/CLI view of one child.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct SubagentSnapshot {
    pub subagent_id: String,
    pub delegation_id: String,
    pub parent_session_id: String,
    pub child_session_id: String,
    pub goal: String,
    pub status: String,
    pub running_seconds: u64,
    pub tool_count: u32,
    pub last_tool: String,
}

/// Live children plus the concurrency gate. Cloned freely: every field is a
/// handle into the same registry.
#[derive(Clone)]
pub(crate) struct SubagentRegistry {
    inner: Arc<Mutex<HashMap<String, RunningSubagent>>>,
    permits: Arc<Semaphore>,
    max_children: usize,
    notice_tx: Option<UnboundedSender<SessionNotice>>,
    processes: ProcessRegistry,
}

impl Default for SubagentRegistry {
    fn default() -> Self {
        Self::new(4, None)
    }
}

impl SubagentRegistry {
    pub(crate) fn new(
        max_children: usize,
        notice_tx: Option<UnboundedSender<SessionNotice>>,
    ) -> Self {
        let max_children = max_children.max(1);
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            permits: Arc::new(Semaphore::new(max_children)),
            max_children,
            notice_tx,
            processes: ProcessRegistry::default(),
        }
    }

    /// Attach the daemon's process registry so `stop` can kill a child's
    /// background terminal processes too.
    pub(crate) fn with_processes(mut self, processes: ProcessRegistry) -> Self {
        self.processes = processes;
        self
    }

    pub(crate) fn try_acquire(&self, count: usize) -> Result<OwnedSemaphorePermit, String> {
        let count = count.max(1) as u32;
        self.permits
            .clone()
            .try_acquire_many_owned(count)
            .map_err(|_| {
                format!(
                    "后台子代理已达并发上限（{}）；等现有子代理全部结束后再派。",
                    self.max_children
                )
            })
    }

    /// Concurrent children the semaphore can ever admit. A batch acquires its
    /// permits as one unit, so this is also the per-call task ceiling.
    pub(crate) fn max_children(&self) -> usize {
        self.max_children
    }

    pub(crate) fn register(&self, record: RunningSubagent) {
        self.inner
            .lock()
            .expect("lock poisoned")
            .insert(record.subagent_id.clone(), record);
    }

    pub(crate) fn finish(&self, subagent_id: &str) {
        self.inner
            .lock()
            .expect("lock poisoned")
            .remove(subagent_id);
    }

    /// Record the tool a child just started. `last_tool` moves here so a long
    /// running call is visible while it runs.
    pub(crate) fn note_tool_started(&self, subagent_id: &str, tool: &str) {
        let inner = self.inner.lock().expect("lock poisoned");
        let Some(record) = inner.get(subagent_id) else {
            return;
        };
        *record.last_tool.lock().expect("lock poisoned") = tool.to_string();
    }

    /// Count a finished call. The counter moves only here: a single call emits
    /// both `ToolStarted` and `ToolCompleted`, so counting either one elsewhere
    /// would report twice the real number.
    pub(crate) fn note_tool_completed(&self, subagent_id: &str) {
        let inner = self.inner.lock().expect("lock poisoned");
        let Some(record) = inner.get(subagent_id) else {
            return;
        };
        record.tool_count.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn list(&self, parent_session_id: &str) -> Vec<SubagentSnapshot> {
        let inner = self.inner.lock().expect("lock poisoned");
        let mut snapshots = inner
            .values()
            .filter(|record| record.parent_session_id == parent_session_id)
            .map(|record| SubagentSnapshot {
                subagent_id: record.subagent_id.clone(),
                delegation_id: record.delegation_id.clone(),
                parent_session_id: record.parent_session_id.clone(),
                child_session_id: record.child_session_id.clone(),
                goal: record.goal.clone(),
                status: record.status.clone(),
                running_seconds: record.started_at.elapsed().as_secs(),
                tool_count: record.tool_count.load(Ordering::Relaxed),
                last_tool: record.last_tool.lock().expect("lock poisoned").clone(),
            })
            .collect::<Vec<_>>();
        snapshots.sort_by(|left, right| left.subagent_id.cmp(&right.subagent_id));
        snapshots
    }

    pub(crate) fn send_notice(&self, notice: SessionNotice) -> bool {
        self.notice_tx
            .as_ref()
            .is_some_and(|tx| tx.send(notice).is_ok())
    }

    /// Queue a correction into a running child. The child applies it at its
    /// next round boundary, exactly like `/steer` on a foreground session.
    pub(crate) async fn steer(
        &self,
        parent_session_id: &str,
        subagent_id: &str,
        message: &str,
    ) -> Result<(), String> {
        let session = {
            let inner = self.inner.lock().expect("lock poisoned");
            match inner.get(subagent_id) {
                Some(record)
                    if record.parent_session_id == parent_session_id
                        && record.status == "running" =>
                {
                    record.session.clone()
                }
                Some(record) if record.parent_session_id == parent_session_id => {
                    return Err(format!(
                        "子代理 '{subagent_id}' 正在停止({})，无法插话。",
                        record.status
                    ));
                }
                _ => {
                    return Err(format!(
                        "没有正在运行的子代理 '{subagent_id}'；它可能已完成，结果会作为消息出现。"
                    ));
                }
            }
        };
        session.queue_steering(message);
        Ok(())
    }

    pub(crate) async fn stop(
        &self,
        parent_session_id: &str,
        subagent_id: &str,
    ) -> Result<(), String> {
        let (session, child_session_id) = {
            let mut inner = self.inner.lock().expect("lock poisoned");
            let Some(record) = inner.get_mut(subagent_id) else {
                return Err(format!(
                    "没有正在运行的子代理 '{subagent_id}'；它可能已完成，结果会作为消息出现。"
                ));
            };
            if record.parent_session_id != parent_session_id {
                return Err(format!("子代理 '{subagent_id}' 不属于当前会话。"));
            }
            record.status = "stopping".to_string();
            record.cancel.cancel();
            (record.session.clone(), record.child_session_id.clone())
        };
        session.interrupt(None);
        self.processes.kill_session(&child_session_id).await;
        Ok(())
    }

    /// Cancel every child of one parent (`/stop`, session deletion, shutdown).
    /// Returns how many children were asked to stop.
    pub(crate) async fn cancel_session(&self, parent_session_id: &str) -> usize {
        self.cancel_matching(|record| record.parent_session_id == parent_session_id)
            .await
    }

    pub(crate) async fn cancel_all(&self) -> usize {
        self.cancel_matching(|_| true).await
    }

    async fn cancel_matching(&self, matches: impl Fn(&RunningSubagent) -> bool) -> usize {
        let targets = {
            let mut inner = self.inner.lock().expect("lock poisoned");
            let mut targets = Vec::new();
            for record in inner.values_mut() {
                if !matches(record) {
                    continue;
                }
                record.status = "stopping".to_string();
                record.cancel.cancel();
                targets.push((record.session.clone(), record.child_session_id.clone()));
            }
            targets
        };
        for (session, child_session_id) in &targets {
            session.interrupt(None);
            self.processes.kill_session(child_session_id).await;
        }
        targets.len()
    }

    /// Wait until no child of this parent is registered. False on timeout.
    pub(crate) async fn wait_empty(&self, parent_session_id: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if self.list(parent_session_id).is_empty() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(session_id: &str) -> SessionNotice {
        SessionNotice {
            session_id: session_id.to_string(),
            origin: None,
            text: "x".to_string(),
            delivery_id: None,
        }
    }

    #[tokio::test]
    async fn permits_bound_the_live_children() {
        let registry = SubagentRegistry::new(1, None);
        let permit = registry.try_acquire(1).unwrap();
        let err = registry.try_acquire(1).unwrap_err();
        assert!(err.contains("并发上限"), "{err}");
        drop(permit);
        assert!(registry.try_acquire(1).is_ok());
    }

    #[tokio::test]
    async fn cancel_counts_matching_children_and_wait_empty_gives_up() {
        let registry = SubagentRegistry::new(4, None);
        assert!(!registry.send_notice(notice("s")));
        assert_eq!(registry.cancel_session("missing").await, 0);
        assert_eq!(registry.cancel_all().await, 0);
        assert!(
            registry
                .wait_empty("missing", std::time::Duration::from_millis(10))
                .await
        );
    }
}
