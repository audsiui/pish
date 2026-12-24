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

const MAX_LAST_TEXT_CHARS: usize = 1_024;
const MAX_TOOL_PREVIEW_CHARS: usize = 200;
const MAX_RETRY_REASON_CHARS: usize = 200;

/// The provider retry a child is waiting on, if any.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct SubagentRetry {
    pub attempt: u32,
    pub max_attempts: u32,
    pub delay_ms: u64,
    pub reason: String,
}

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
    pub requests: AtomicU32,
    pub iteration: AtomicU32,
    pub max_iterations: AtomicU32,
    pub last_text: Mutex<String>,
    pub last_tool_preview: Mutex<String>,
    pub retry: Mutex<Option<SubagentRetry>>,
}

/// Everything one snapshot needs that lives behind the registry lock.
struct SnapshotSeed {
    subagent_id: String,
    delegation_id: String,
    parent_session_id: String,
    child_session_id: String,
    goal: String,
    status: String,
    started_at: Instant,
    session: Arc<Session>,
    requests: u32,
    iteration: u32,
    max_iterations: u32,
    tool_count: u32,
    last_tool: String,
    last_tool_preview: String,
    last_text: String,
    retry: Option<SubagentRetry>,
}

/// Serialized view of one child's live state for `delegate_task` list/result.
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
    pub model: String,
    pub requests: u32,
    pub iteration: u32,
    pub max_iterations: u32,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cached_tokens: u64,
    pub estimated_cost_usd: f64,
    pub context_tokens: u64,
    pub last_tool_preview: String,
    pub last_text: String,
    pub retry: Option<SubagentRetry>,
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

    /// Admit a whole batch atomically: either every child gets its own permit or
    /// none start. Each permit travels with one child task and is dropped as
    /// soon as that child finishes, so a fast sibling frees its slot while a
    /// slow sibling is still running.
    pub(crate) fn try_acquire_each(
        &self,
        count: usize,
    ) -> Result<Vec<OwnedSemaphorePermit>, String> {
        let count = count.max(1);
        let mut permits: Vec<OwnedSemaphorePermit> = Vec::with_capacity(count);
        for _ in 0..count {
            match self.permits.clone().try_acquire_owned() {
                Ok(permit) => permits.push(permit),
                Err(_) => {
                    // Releasing the already-acquired permits happens on drop.
                    drop(permits);
                    return Err(format!(
                        "后台子代理已达并发上限（{}）；等有子代理完成释放名额后再派。",
                        self.max_children
                    ));
                }
            }
        }
        Ok(permits)
    }

    /// Concurrent children the semaphore can ever admit. A batch must fit that
    /// many permits at spawn time, so this is also the per-call task ceiling.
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
        record
            .last_tool_preview
            .lock()
            .expect("lock poisoned")
            .clear();
        *record.retry.lock().expect("lock poisoned") = None;
    }

    /// Count a finished call and keep one line of its output for `list`. The
    /// counter moves only here: a single call emits both `ToolStarted` and
    /// `ToolCompleted`, so counting either one elsewhere would report twice the
    /// real number.
    pub(crate) fn note_tool_completed(&self, subagent_id: &str, preview: &str) {
        let inner = self.inner.lock().expect("lock poisoned");
        let Some(record) = inner.get(subagent_id) else {
            return;
        };
        record.tool_count.fetch_add(1, Ordering::Relaxed);
        *record.last_tool_preview.lock().expect("lock poisoned") =
            single_line_preview(preview, MAX_TOOL_PREVIEW_CHARS);
        *record.retry.lock().expect("lock poisoned") = None;
    }

    pub(crate) fn note_step(&self, subagent_id: &str, iteration: u32, max_iterations: u32) {
        let inner = self.inner.lock().expect("lock poisoned");
        let Some(record) = inner.get(subagent_id) else {
            return;
        };
        record.iteration.store(iteration, Ordering::Relaxed);
        record
            .max_iterations
            .store(max_iterations, Ordering::Relaxed);
        *record.retry.lock().expect("lock poisoned") = None;
    }

    pub(crate) fn note_text(&self, subagent_id: &str, text: &str) {
        let inner = self.inner.lock().expect("lock poisoned");
        let Some(record) = inner.get(subagent_id) else {
            return;
        };
        push_tail(
            &mut record.last_text.lock().expect("lock poisoned"),
            text,
            MAX_LAST_TEXT_CHARS,
        );
        *record.retry.lock().expect("lock poisoned") = None;
    }

    pub(crate) fn note_usage(&self, subagent_id: &str) {
        let inner = self.inner.lock().expect("lock poisoned");
        let Some(record) = inner.get(subagent_id) else {
            return;
        };
        record.requests.fetch_add(1, Ordering::Relaxed);
        *record.retry.lock().expect("lock poisoned") = None;
    }

    pub(crate) fn note_retry(
        &self,
        subagent_id: &str,
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        reason: &str,
    ) {
        let inner = self.inner.lock().expect("lock poisoned");
        let Some(record) = inner.get(subagent_id) else {
            return;
        };
        *record.retry.lock().expect("lock poisoned") = Some(SubagentRetry {
            attempt,
            max_attempts,
            delay_ms,
            reason: reason.chars().take(MAX_RETRY_REASON_CHARS).collect(),
        });
    }

    pub(crate) fn list(&self, parent_session_id: &str) -> Vec<SubagentSnapshot> {
        let seeds = {
            let inner = self.inner.lock().expect("lock poisoned");
            inner
                .values()
                .filter(|record| record.parent_session_id == parent_session_id)
                .map(|record| SnapshotSeed {
                    subagent_id: record.subagent_id.clone(),
                    delegation_id: record.delegation_id.clone(),
                    parent_session_id: record.parent_session_id.clone(),
                    child_session_id: record.child_session_id.clone(),
                    goal: record.goal.clone(),
                    status: record.status.clone(),
                    started_at: record.started_at,
                    session: record.session.clone(),
                    requests: record.requests.load(Ordering::Relaxed),
                    iteration: record.iteration.load(Ordering::Relaxed),
                    max_iterations: record.max_iterations.load(Ordering::Relaxed),
                    tool_count: record.tool_count.load(Ordering::Relaxed),
                    last_tool: record.last_tool.lock().expect("lock poisoned").clone(),
                    last_tool_preview: record
                        .last_tool_preview
                        .lock()
                        .expect("lock poisoned")
                        .clone(),
                    last_text: record.last_text.lock().expect("lock poisoned").clone(),
                    retry: record.retry.lock().expect("lock poisoned").clone(),
                })
                .collect::<Vec<_>>()
        };
        // Session snapshots are taken after the registry lock is released: a
        // child may be mid-turn, and holding the registry while waiting on its
        // own locks would stall every other caller.
        let mut snapshots = seeds.into_iter().map(snapshot).collect::<Vec<_>>();
        snapshots.sort_by(|left, right| left.subagent_id.cmp(&right.subagent_id));
        snapshots
    }

    pub(crate) fn send_notice(&self, notice: SessionNotice) -> bool {
        self.notice_tx
            .as_ref()
            .is_some_and(|tx| tx.send(notice).is_ok())
    }

    /// Queue a correction into a running child. The child applies it at its
    /// next round boundary, exactly like a foreground mid-turn correction.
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

fn snapshot(seed: SnapshotSeed) -> SubagentSnapshot {
    let info = seed.session.info();
    let context_tokens = (crate::compress::estimate_tokens_rough(&seed.session.system_prompt())
        .saturating_add(seed.session.estimated_tokens())) as u64;
    SubagentSnapshot {
        subagent_id: seed.subagent_id,
        delegation_id: seed.delegation_id,
        parent_session_id: seed.parent_session_id,
        child_session_id: seed.child_session_id,
        goal: seed.goal,
        status: seed.status,
        running_seconds: seed.started_at.elapsed().as_secs(),
        tool_count: seed.tool_count,
        last_tool: seed.last_tool,
        model: info.model,
        requests: seed.requests,
        iteration: seed.iteration,
        max_iterations: seed.max_iterations,
        prompt_tokens: info.prompt_tokens,
        completion_tokens: info.completion_tokens,
        cached_tokens: info.cached_tokens,
        estimated_cost_usd: info.estimated_cost_usd,
        context_tokens,
        last_tool_preview: seed.last_tool_preview,
        last_text: seed.last_text,
        retry: seed.retry,
    }
}

/// Append streaming deltas while keeping only the last `max_chars` of them.
fn push_tail(target: &mut String, text: &str, max_chars: usize) {
    target.push_str(text);
    let excess = target.chars().count().saturating_sub(max_chars);
    if excess == 0 {
        return;
    }
    let cut = target
        .char_indices()
        .nth(excess)
        .map(|(index, _)| index)
        .unwrap_or(target.len());
    target.drain(..cut);
}

/// Collapse a tool result to one line so `list` stays compact.
fn single_line_preview(preview: &str, max_chars: usize) -> String {
    preview
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max_chars)
        .collect()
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
        let permit = registry.try_acquire_each(1).unwrap();
        let err = registry.try_acquire_each(1).unwrap_err();
        assert!(err.contains("并发上限"), "{err}");
        drop(permit);
        assert!(registry.try_acquire_each(1).is_ok());
    }

    #[tokio::test]
    async fn failed_batch_admission_releases_the_permits_it_took() {
        let registry = SubagentRegistry::new(2, None);
        let held = registry.try_acquire_each(1).unwrap();
        assert!(registry.try_acquire_each(2).is_err());
        drop(held);
        // The one permit taken before the failure must not leak.
        let batch = registry.try_acquire_each(2).unwrap();
        assert_eq!(batch.len(), 2);
        drop(batch);
    }

    #[tokio::test]
    async fn each_child_permit_is_released_independently() {
        let registry = SubagentRegistry::new(2, None);
        let mut batch = registry.try_acquire_each(2).unwrap();
        let first = batch.pop().unwrap();
        drop(first);
        // One sibling is still running, but the finished child's slot is free.
        let extra = registry.try_acquire_each(1).unwrap();
        assert!(registry.try_acquire_each(1).is_err());
        drop(extra);
        drop(batch);
        assert_eq!(registry.try_acquire_each(2).unwrap().len(), 2);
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
