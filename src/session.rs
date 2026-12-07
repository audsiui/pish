use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::shell::ShellSession;
use crate::store::{MessageMeta, MessageRow, NewMessage, SessionRow, Store};
use crate::turn::{ImageData, TurnEvents, TurnInput};
use crate::usage::TokenUsage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    User,
    Notice,
}

impl PromptKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Notice => "notice",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "notice" => Self::Notice,
            _ => Self::User,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueuePlacement {
    Back,
    FrontNotice,
}

#[derive(Debug)]
pub struct QueuedPrompt {
    pub admission_id: String,
    /// Turn generation the admission was assigned at submit time.
    pub turn_id: String,
    pub input: TurnInput,
    pub kind: PromptKind,
    pub created_at: String,
    pub cancel: CancellationToken,
    /// Broadcast source every subscriber (wire, Telegram, cron) attaches to.
    pub events: TurnEvents,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub title: String,
    pub model: String,
    pub created_at: String,
    pub updated_at: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cached_tokens: u64,
    pub reasoning_tokens: u64,
    pub estimated_cost_usd: f64,
    pub interrupted_at: Option<String>,
    pub last_exit_reason: Option<String>,
    pub last_error: Option<String>,
    pub queue_paused: bool,
    pub compression_failures: u32,
    pub compression_cooldown_until: Option<String>,
    pub compression_ineffective: u32,
    pub compression_verdict_pending: bool,
    pub compression_last_error: Option<String>,
    /// Turn generation currently owning the session, if any.
    pub active_turn: Option<String>,
    /// Session-level thinking budget override; `None` inherits the global one.
    pub reasoning_effort: Option<String>,
}

impl From<&SessionRow> for SessionInfo {
    fn from(row: &SessionRow) -> Self {
        Self {
            id: row.id.clone(),
            title: row.title.clone(),
            model: row.model.clone(),
            created_at: row.created_at.clone(),
            updated_at: row.updated_at.clone(),
            prompt_tokens: row.prompt_tokens.max(0) as u64,
            completion_tokens: row.completion_tokens.max(0) as u64,
            total_tokens: row.total_tokens.max(0) as u64,
            cached_tokens: row.cached_tokens.max(0) as u64,
            reasoning_tokens: row.reasoning_tokens.max(0) as u64,
            estimated_cost_usd: row.estimated_cost_usd,
            interrupted_at: row.interrupted_at.clone(),
            last_exit_reason: row.last_exit_reason.clone(),
            last_error: row.last_error.clone(),
            queue_paused: row.queue_paused != 0,
            compression_failures: row.compression_failures.max(0) as u32,
            compression_cooldown_until: row.compression_cooldown_until.clone(),
            compression_ineffective: row.compression_ineffective.max(0) as u32,
            compression_verdict_pending: row.compression_verdict_pending != 0,
            compression_last_error: row.compression_last_error.clone(),
            active_turn: row.active_turn.clone(),
            reasoning_effort: row.reasoning_effort.clone(),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum InterruptOutcome {
    Interrupted { turn_id: String },
    Stale { current_turn_id: String },
    ReviewCancelled { review_id: String },
    NotRunning,
    Starting,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct QueueItem {
    pub admission_id: String,
    pub position: usize,
    pub text_preview: String,
    pub origin: Option<String>,
    pub kind: String,
    pub created_at: String,
}

pub enum AttachResult {
    Attached {
        events: TurnEvents,
        running: bool,
        turn_id: String,
        admission_id: Option<String>,
        receiver_count: usize,
    },
    Finished {
        status: String,
        turn_id: Option<String>,
    },
    Paused,
    NotFound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressionVerdict {
    Effective,
    Ineffective { count: u32 },
    Noop,
}

#[derive(Debug, Clone)]
pub struct SessionNotice {
    pub session_id: String,
    pub origin: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionActivity {
    Idle,
    Running,
    Compacting,
    Deleted,
}

struct SessionState {
    activity: SessionActivity,
    queue: VecDeque<QueuedPrompt>,
    paused: bool,
}

#[derive(Clone)]
struct CurrentTurn {
    turn_id: String,
    admission_id: Option<String>,
    events: TurnEvents,
    cancel: CancellationToken,
}

impl CurrentTurn {
    fn from_prompt(prompt: &QueuedPrompt) -> Self {
        Self {
            turn_id: prompt.turn_id.clone(),
            admission_id: Some(prompt.admission_id.clone()),
            events: prompt.events.clone(),
            cancel: prompt.cancel.clone(),
        }
    }
}

#[derive(Debug)]
pub enum StartOutcome {
    Started(QueuedPrompt),
    Queued,
}

/// One detached background review. The session owns the cancel/done tokens so
/// `/stop`, session deletion and daemon shutdown can reach the task without
/// touching its future.
#[derive(Clone)]
pub struct ReviewRun {
    id: String,
    cancel: CancellationToken,
    done: CancellationToken,
}

impl ReviewRun {
    pub fn new(id: String, cancel: CancellationToken) -> Self {
        Self {
            id,
            cancel,
            done: CancellationToken::new(),
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn cancel_token(&self) -> CancellationToken {
        self.cancel.clone()
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub fn is_done(&self) -> bool {
        self.done.is_cancelled()
    }

    pub fn finish(&self) {
        self.done.cancel();
    }

    pub async fn wait_done(&self) {
        self.done.cancelled().await;
    }
}

/// Bounded cache of decoded replay images, keyed by message id.
///
/// One turn builds its request once per iteration, and every iteration replays
/// the same few newest images. Caching them turns that into one disk read per
/// image per session instead of one per request.
#[derive(Default)]
struct ImageCache {
    entries: HashMap<String, (Arc<Vec<ImageData>>, usize)>,
    order: VecDeque<String>,
    bytes: usize,
}

const IMAGE_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;
const IMAGE_CACHE_MAX_ENTRIES: usize = 64;

impl ImageCache {
    fn get(&mut self, id: &str) -> Option<Arc<Vec<ImageData>>> {
        let (images, _) = self.entries.get(id)?;
        let images = images.clone();
        self.order.retain(|key| key != id);
        self.order.push_back(id.to_string());
        Some(images)
    }

    fn insert(&mut self, id: String, images: Vec<ImageData>) -> Arc<Vec<ImageData>> {
        let size = images.iter().map(|image| image.data.len()).sum::<usize>();
        if let Some((old, old_size)) = self.entries.remove(&id) {
            self.bytes = self.bytes.saturating_sub(old_size);
            drop(old);
            self.order.retain(|key| key != &id);
        }
        let images = Arc::new(images);
        self.entries.insert(id.clone(), (images.clone(), size));
        self.order.push_back(id);
        self.bytes = self.bytes.saturating_add(size);
        while (self.bytes > IMAGE_CACHE_MAX_BYTES || self.entries.len() > IMAGE_CACHE_MAX_ENTRIES)
            && let Some(victim) = self.order.pop_front()
            && let Some((_, freed)) = self.entries.remove(&victim)
        {
            self.bytes = self.bytes.saturating_sub(freed);
        }
        images
    }
}

pub struct Session {
    pub id: String,
    system_prompt: Mutex<String>,
    pub shell: tokio::sync::Mutex<ShellSession>,
    info: Mutex<SessionInfo>,
    messages: Mutex<Vec<MessageRow>>,
    state: Mutex<SessionState>,
    notices: Mutex<Vec<SessionNotice>>,
    current_turn: Mutex<Option<CurrentTurn>>,
    review: Mutex<Option<ReviewRun>>,
    last_review_summary: Mutex<Option<String>>,
    read_files: Mutex<HashMap<PathBuf, u64>>,
    compression_failures: Mutex<u32>,
    compression_cooldown_until: Mutex<Option<DateTime<Utc>>>,
    compression_ineffective: Mutex<u32>,
    compression_verdict_pending: Mutex<bool>,
    compression_last_error: Mutex<Option<String>>,
    usage_anchor: Mutex<Option<crate::compression::UsageAnchor>>,
    image_cache: Mutex<ImageCache>,
    workspace: PathBuf,
    toolsets: Option<Vec<String>>,
    /// Skill names the current system prompt was built from; `None` until the
    /// first skill tool call establishes it.
    skills_baseline: Mutex<Option<std::collections::HashSet<String>>>,
    turns_since_memory_review: std::sync::atomic::AtomicU32,
    iters_since_skill_review: std::sync::atomic::AtomicU32,
    review_counters_seeded: std::sync::atomic::AtomicBool,
    cron: std::sync::atomic::AtomicBool,
}

impl Session {
    fn from_row(
        row: SessionRow,
        messages: Vec<MessageRow>,
        workspace: PathBuf,
        shell_dir: PathBuf,
    ) -> Self {
        Self::from_row_with(row, messages, workspace, shell_dir, None)
    }

    fn from_row_with(
        row: SessionRow,
        messages: Vec<MessageRow>,
        workspace: PathBuf,
        shell_dir: PathBuf,
        toolsets: Option<Vec<String>>,
    ) -> Self {
        let paused = row.queue_paused != 0;
        let compression_failures = row.compression_failures.max(0) as u32;
        let compression_cooldown_until = row
            .compression_cooldown_until
            .as_deref()
            .and_then(|value| value.parse::<DateTime<Utc>>().ok());
        let compression_ineffective = row.compression_ineffective.max(0) as u32;
        let compression_verdict_pending = row.compression_verdict_pending != 0;
        let compression_last_error = row.compression_last_error.clone();
        let usage_anchor = row
            .usage_anchor_json
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok());
        Self {
            id: row.id.clone(),
            system_prompt: Mutex::new(row.system_prompt.clone()),
            shell: tokio::sync::Mutex::new(ShellSession::new(workspace.clone(), shell_dir)),
            info: Mutex::new(SessionInfo::from(&row)),
            messages: Mutex::new(messages),
            state: Mutex::new(SessionState {
                activity: SessionActivity::Idle,
                queue: VecDeque::new(),
                paused,
            }),
            notices: Mutex::new(Vec::new()),
            current_turn: Mutex::new(None),
            review: Mutex::new(None),
            last_review_summary: Mutex::new(None),
            read_files: Mutex::new(HashMap::new()),
            compression_failures: Mutex::new(compression_failures),
            compression_cooldown_until: Mutex::new(compression_cooldown_until),
            compression_ineffective: Mutex::new(compression_ineffective),
            compression_verdict_pending: Mutex::new(compression_verdict_pending),
            compression_last_error: Mutex::new(compression_last_error),
            usage_anchor: Mutex::new(usage_anchor),
            image_cache: Mutex::new(ImageCache::default()),
            workspace,
            toolsets,
            skills_baseline: Mutex::new(None),
            turns_since_memory_review: std::sync::atomic::AtomicU32::new(0),
            iters_since_skill_review: std::sync::atomic::AtomicU32::new(0),
            review_counters_seeded: std::sync::atomic::AtomicBool::new(false),
            cron: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Directory this session's tools operate in (cron jobs may override it).
    pub fn workspace(&self) -> PathBuf {
        self.workspace.clone()
    }

    /// Restrict the tool surface for this session; `None` means every tool.
    pub fn toolsets(&self) -> Option<Vec<String>> {
        self.toolsets.clone()
    }

    /// Whether this session was created by a cron run.
    pub fn cron(&self) -> bool {
        self.cron.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn mark_cron(&self) {
        self.cron.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn skills_baseline(&self) -> Option<std::collections::HashSet<String>> {
        self.skills_baseline.lock().unwrap().clone()
    }

    pub fn set_skills_baseline(&self, names: std::collections::HashSet<String>) {
        *self.skills_baseline.lock().unwrap() = Some(names);
    }

    pub fn clear_skills_baseline(&self) {
        *self.skills_baseline.lock().unwrap() = None;
    }

    /// Count one completed user turn; true when a memory review is due.
    /// A due counter is reset by the review task after it finishes, not here:
    /// a review that is preempted or cannot start must retry next turn.
    pub fn tick_memory_review(&self, interval: u32) -> bool {
        if interval == 0 {
            return false;
        }
        self.turns_since_memory_review
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1
            >= interval
    }

    /// Count tool iterations; true when a skill review is due. The counter is
    /// reset by the review task after it finishes (see `tick_memory_review`).
    /// A pending skill review stays due even on a turn with no tool iterations,
    /// so a preempted review retries instead of waiting for the next tool use.
    pub fn add_skill_iterations(&self, n: u32, interval: u32) -> bool {
        if interval == 0 {
            return false;
        }
        let counter = &self.iters_since_skill_review;
        if n > 0 {
            counter.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
        }
        counter.load(std::sync::atomic::Ordering::Relaxed) >= interval
    }

    /// Seed the review cadence from persisted history, once per loaded session.
    /// Without this a daemon restart resets both counters to zero and can defer
    /// the next review indefinitely.
    pub fn seed_review_counters(&self, memory_turns: u32, skill_iterations: u32) {
        if self
            .review_counters_seeded
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        self.turns_since_memory_review
            .store(memory_turns, std::sync::atomic::Ordering::Relaxed);
        self.iters_since_skill_review
            .store(skill_iterations, std::sync::atomic::Ordering::Relaxed);
    }

    /// `(user turns, assistant tool rounds)` currently persisted for this session.
    pub fn review_history_counts(&self) -> (u32, u32) {
        let messages = self.messages.lock().unwrap();
        let mut user_turns = 0u32;
        let mut tool_rounds = 0u32;
        for message in messages.iter() {
            match message.role.as_str() {
                "user" => user_turns = user_turns.saturating_add(1),
                "assistant"
                    if message.tool_calls.as_deref().is_some_and(|calls| {
                        let calls = calls.trim();
                        !calls.is_empty() && calls != "[]"
                    }) =>
                {
                    tool_rounds = tool_rounds.saturating_add(1);
                }
                _ => {}
            }
        }
        (user_turns, tool_rounds)
    }

    /// A memory write this turn satisfies the memory nudge; start the next
    /// interval from zero instead of reviewing again immediately.
    pub fn reset_memory_review(&self) {
        self.turns_since_memory_review
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn reset_skill_iterations(&self) {
        self.iters_since_skill_review
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn review_counters(&self) -> (u32, u32) {
        (
            self.turns_since_memory_review
                .load(std::sync::atomic::Ordering::Relaxed),
            self.iters_since_skill_review
                .load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    pub fn info(&self) -> SessionInfo {
        self.info.lock().unwrap().clone()
    }

    pub fn model(&self) -> String {
        self.info.lock().unwrap().model.clone()
    }

    pub fn system_prompt(&self) -> String {
        self.system_prompt.lock().unwrap().clone()
    }

    pub async fn seed_shell(&self, cwd: PathBuf, env: Option<HashMap<String, String>>) {
        self.shell.lock().await.seed_state(cwd, env);
    }

    pub fn messages_snapshot(&self) -> Vec<MessageRow> {
        self.messages.lock().unwrap().clone()
    }

    /// Load the images the replay window asks for, cached per message.
    ///
    /// The returned map is keyed by message id; `transcript::build_api_messages`
    /// takes the slots the plan replays and leaves a text marker for the rest. A
    /// failed load is logged and skipped — a broken attachment never fails a
    /// turn, the model just sees the marker.
    pub async fn load_replay_images(
        &self,
        paths: &crate::paths::PishPaths,
        history: &[MessageRow],
        plan: crate::attachments::ImageReplayPlan,
    ) -> HashMap<String, Arc<Vec<ImageData>>> {
        let mut out: HashMap<String, Arc<Vec<ImageData>>> = HashMap::new();
        let mut wanted: Vec<(String, String, String)> = Vec::new();
        {
            let mut cache = self.image_cache.lock().unwrap();
            let mut slot = 0usize;
            for row in history {
                let count = crate::attachments::count_images(row.attachments_json.as_deref());
                if count == 0 {
                    continue;
                }
                let start = slot;
                slot += count;
                if !(start..slot).any(|index| plan.should_replay(index)) {
                    continue;
                }
                if let Some(images) = cache.get(&row.id) {
                    out.insert(row.id.clone(), images);
                } else if let Some(json) = row.attachments_json.clone() {
                    wanted.push((row.id.clone(), row.session_id.clone(), json));
                }
            }
        }
        if wanted.is_empty() {
            return out;
        }
        let attachments = paths.attachments.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            let mut loaded = Vec::with_capacity(wanted.len());
            for (id, session_id, json) in wanted {
                match crate::attachments::load_images(&attachments, &session_id, Some(&json)) {
                    Ok(images) if !images.is_empty() => loaded.push((id, images)),
                    Ok(_) => {}
                    Err(err) => log::warn!("加载图片附件失败: {err:#}"),
                }
            }
            loaded
        })
        .await
        .unwrap_or_default();
        let mut cache = self.image_cache.lock().unwrap();
        for (id, images) in loaded {
            let images = cache.insert(id.clone(), images);
            out.insert(id, images);
        }
        out
    }

    pub async fn reload_messages(&self, store: &Store) -> Result<()> {
        let messages = store.load_messages(&self.id).await?;
        *self.messages.lock().unwrap() = messages;
        Ok(())
    }

    pub async fn set_system_prompt(&self, store: &Store, prompt: &str) -> Result<()> {
        store.update_system_prompt(&self.id, prompt).await?;
        *self.system_prompt.lock().unwrap() = prompt.to_string();
        self.clear_skills_baseline();
        // The cached prompt size described the previous system prompt.
        self.clear_usage_anchor(store).await?;
        Ok(())
    }

    /// The provider prompt-size anchor for this session, if any.
    pub fn usage_anchor(&self) -> Option<crate::compression::UsageAnchor> {
        self.usage_anchor.lock().unwrap().clone()
    }

    /// Record the provider's authoritative prompt size for the request that was
    /// just answered, so the next budget is a delta instead of a full walk.
    pub async fn set_usage_anchor(
        &self,
        store: &Store,
        anchor: &crate::compression::UsageAnchor,
    ) -> Result<()> {
        let json = serde_json::to_string(anchor).context("序列化 usage anchor 失败")?;
        store.set_usage_anchor(&self.id, Some(&json)).await?;
        *self.usage_anchor.lock().unwrap() = Some(anchor.clone());
        Ok(())
    }

    /// Any mutation of the prompt before the anchor position invalidates it.
    pub async fn clear_usage_anchor(&self, store: &Store) -> Result<()> {
        if self.usage_anchor.lock().unwrap().is_none() {
            return Ok(());
        }
        store.set_usage_anchor(&self.id, None).await?;
        *self.usage_anchor.lock().unwrap() = None;
        Ok(())
    }

    pub fn is_busy(&self) -> bool {
        self.state.lock().unwrap().activity != SessionActivity::Idle
    }

    /// Pause the durable queue until an unknown turn is resolved (`/discard`).
    pub fn set_queue_paused(&self, paused: bool) {
        let mut state = self.state.lock().unwrap();
        state.paused = paused;
        self.info.lock().unwrap().queue_paused = paused;
    }

    pub fn is_queue_paused(&self) -> bool {
        self.state.lock().unwrap().paused
    }

    pub fn queued_len(&self) -> usize {
        self.state.lock().unwrap().queue.len()
    }

    /// Start the next queued prompt only when this session is truly idle.
    /// A paused or busy session keeps its queue untouched.
    pub fn take_next_if_idle(&self) -> Option<QueuedPrompt> {
        let mut state = self.state.lock().unwrap();
        if state.activity != SessionActivity::Idle || state.paused {
            return None;
        }
        if let Some(queued) = state.queue.pop_front() {
            *self.current_turn.lock().unwrap() = Some(CurrentTurn::from_prompt(&queued));
            state.activity = SessionActivity::Running;
            Some(queued)
        } else {
            None
        }
    }

    /// Start the next queued prompt, or go idle. A paused session keeps its
    /// queue untouched: those admissions wait for `/discard`.
    pub fn take_next(&self) -> Option<QueuedPrompt> {
        let mut state = self.state.lock().unwrap();
        if state.paused {
            state.activity = SessionActivity::Idle;
            return None;
        }
        if let Some(queued) = state.queue.pop_front() {
            *self.current_turn.lock().unwrap() = Some(CurrentTurn::from_prompt(&queued));
            state.activity = SessionActivity::Running;
            Some(queued)
        } else {
            state.activity = SessionActivity::Idle;
            None
        }
    }

    /// Drop every in-memory queued prompt (session deletion). Callers mark the
    /// matching admissions cancelled in the database.
    pub fn clear_queue(&self) -> Vec<QueuedPrompt> {
        self.state
            .lock()
            .unwrap()
            .queue
            .drain(..)
            .collect::<Vec<_>>()
    }

    pub fn queue_snapshot(&self) -> Vec<QueueItem> {
        let state = self.state.lock().unwrap();
        state
            .queue
            .iter()
            .enumerate()
            .map(|(index, queued)| {
                let preview = queued
                    .input
                    .text
                    .chars()
                    .take(120)
                    .collect::<String>()
                    .replace(['\n', '\r'], " ");
                QueueItem {
                    admission_id: queued.admission_id.clone(),
                    position: index + 1,
                    text_preview: preview,
                    origin: queued.input.origin.clone(),
                    kind: queued.kind.as_str().to_string(),
                    created_at: queued.created_at.clone(),
                }
            })
            .collect()
    }

    pub fn remove_queued(&self, admission_id: &str) -> Option<(usize, QueuedPrompt)> {
        let mut state = self.state.lock().unwrap();
        let index = state
            .queue
            .iter()
            .position(|queued| queued.admission_id == admission_id)?;
        state.queue.remove(index).map(|prompt| (index, prompt))
    }

    pub fn restore_queued_at(&self, index: usize, prompt: QueuedPrompt) {
        let mut state = self.state.lock().unwrap();
        let index = index.min(state.queue.len());
        state.queue.insert(index, prompt);
    }

    pub async fn clear_interrupted(&self, store: &Store) -> Result<()> {
        store.clear_interrupted(&self.id).await?;
        self.info.lock().unwrap().interrupted_at = None;
        Ok(())
    }

    pub fn begin_or_enqueue(
        &self,
        prompt: QueuedPrompt,
        placement: QueuePlacement,
        max_queue: usize,
    ) -> std::result::Result<StartOutcome, String> {
        let mut state = self.state.lock().unwrap();
        match state.activity {
            SessionActivity::Idle if !state.paused => {
                *self.current_turn.lock().unwrap() = Some(CurrentTurn::from_prompt(&prompt));
                state.activity = SessionActivity::Running;
                Ok(StartOutcome::Started(prompt))
            }
            SessionActivity::Running | SessionActivity::Compacting | SessionActivity::Idle => {
                if prompt.kind == PromptKind::User && state.queue.len() >= max_queue {
                    return Err(format!("队列已满（最多 {max_queue} 条）"));
                }
                match placement {
                    QueuePlacement::Back => state.queue.push_back(prompt),
                    QueuePlacement::FrontNotice => {
                        let index = state
                            .queue
                            .iter()
                            .position(|queued| queued.kind != PromptKind::Notice)
                            .unwrap_or(state.queue.len());
                        state.queue.insert(index, prompt);
                    }
                }
                Ok(StartOutcome::Queued)
            }
            SessionActivity::Deleted => Err("会话已删除".to_string()),
        }
    }

    pub fn begin_compaction(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.activity != SessionActivity::Idle || !state.queue.is_empty() || state.paused {
            return false;
        }
        state.activity = SessionActivity::Compacting;
        true
    }

    pub fn finish_turn(&self) -> Option<QueuedPrompt> {
        self.take_next()
    }

    pub fn finish_compaction(&self) -> Option<QueuedPrompt> {
        self.take_next()
    }

    pub fn mark_deleted_if_idle(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.activity != SessionActivity::Idle {
            return false;
        }
        state.activity = SessionActivity::Deleted;
        true
    }

    pub fn restore_after_failed_delete(&self) {
        let mut state = self.state.lock().unwrap();
        if state.activity == SessionActivity::Deleted {
            state.activity = SessionActivity::Idle;
        }
    }

    pub fn push_notice(&self, notice: SessionNotice) {
        self.notices.lock().unwrap().push(notice);
    }

    pub fn take_notices(&self) -> Vec<SessionNotice> {
        std::mem::take(&mut *self.notices.lock().unwrap())
    }

    pub fn register_turn(
        &self,
        turn_id: &str,
        admission_id: Option<&str>,
        events: TurnEvents,
        cancel: CancellationToken,
    ) {
        *self.current_turn.lock().unwrap() = Some(CurrentTurn {
            turn_id: turn_id.to_string(),
            admission_id: admission_id.map(ToString::to_string),
            events,
            cancel,
        });
    }

    /// Clear the generation only when it still matches: a late finisher must
    /// never wipe the turn that replaced it.
    pub fn finish_turn_state(&self, turn_id: &str) {
        let mut current = self.current_turn.lock().unwrap();
        if current.as_ref().is_some_and(|turn| turn.turn_id == turn_id) {
            *current = None;
        }
    }

    #[allow(dead_code)] // Diagnostics/tests; interrupt(None) is the production stop path.
    pub fn active_turn_id(&self) -> Option<String> {
        self.current_turn
            .lock()
            .unwrap()
            .as_ref()
            .map(|turn| turn.turn_id.clone())
    }

    /// Attach a new subscriber to a live turn, or to a queued admission that
    /// has not started yet. A queued prompt keeps its broadcast sender, so a
    /// reconnect can stream the answer once the queue drains.
    pub fn attach(&self, admission_id: Option<&str>, turn_id: Option<&str>) -> AttachResult {
        let current = self.current_turn.lock().unwrap().clone();
        if let Some(current) = current {
            let matches = turn_id.is_some_and(|expected| expected == current.turn_id)
                || admission_id
                    .is_some_and(|expected| current.admission_id.as_deref() == Some(expected));
            if matches {
                return AttachResult::Attached {
                    receiver_count: current.events.receiver_count(),
                    events: current.events,
                    running: true,
                    turn_id: current.turn_id,
                    admission_id: current.admission_id,
                };
            }
        }
        if let Some(admission_id) = admission_id {
            let state = self.state.lock().unwrap();
            if let Some(queued) = state
                .queue
                .iter()
                .find(|queued| queued.admission_id == admission_id)
            {
                return AttachResult::Attached {
                    receiver_count: queued.events.receiver_count(),
                    events: queued.events.clone(),
                    running: false,
                    turn_id: queued.turn_id.clone(),
                    admission_id: Some(queued.admission_id.clone()),
                };
            }
        }
        AttachResult::NotFound
    }

    /// Stop the current generation. `expected` is the turn the caller believes
    /// is running; a mismatch reports the newer turn instead of killing it.
    pub fn interrupt(&self, expected: Option<&str>) -> InterruptOutcome {
        let current = self.current_turn.lock().unwrap().clone();
        match current {
            Some(turn) => {
                if let Some(expected) = expected
                    && expected != turn.turn_id
                {
                    return InterruptOutcome::Stale {
                        current_turn_id: turn.turn_id,
                    };
                }
                turn.cancel.cancel();
                // A review normally belongs to a finished turn, but a timed-out
                // preemption can leave one alive beside a live turn. Stop both.
                self.cancel_review();
                InterruptOutcome::Interrupted {
                    turn_id: turn.turn_id,
                }
            }
            None => {
                if let Some(review_id) = self.cancel_review() {
                    return InterruptOutcome::ReviewCancelled { review_id };
                }
                if self.is_busy() {
                    InterruptOutcome::Starting
                } else {
                    InterruptOutcome::NotRunning
                }
            }
        }
    }

    /// Install a detached review. A finished-but-not-yet-cleared slot may be
    /// replaced; a live review is never superseded here (callers preempt first).
    pub fn install_review(&self, run: ReviewRun) -> bool {
        if self.state.lock().unwrap().activity == SessionActivity::Deleted {
            return false;
        }
        let mut slot = self.review.lock().unwrap();
        if slot.as_ref().is_some_and(|existing| !existing.is_done()) {
            return false;
        }
        *slot = Some(run);
        true
    }

    pub fn review_running(&self) -> bool {
        self.review
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|run| !run.is_done())
    }

    /// Cancel the live review and report its id. Waiting is the caller's
    /// bounded job; `/stop` must not block on a wedged provider call.
    pub fn cancel_review(&self) -> Option<String> {
        let slot = self.review.lock().unwrap();
        let run = slot.as_ref()?;
        if run.is_done() || run.is_cancelled() {
            return None;
        }
        run.cancel();
        Some(run.id().to_string())
    }

    /// Cancel and wait, bounded. Returns true when no review is running or it
    /// acknowledged promptly; false when the caller should proceed anyway.
    pub async fn preempt_review(&self, timeout: Duration) -> bool {
        let run = self.review.lock().unwrap().clone();
        let Some(run) = run else {
            return true;
        };
        if run.is_done() {
            return true;
        }
        run.cancel();
        if tokio::time::timeout(timeout, run.wait_done()).await.is_ok() {
            true
        } else {
            log::warn!("背景自审未在 {timeout:?} 内停止；前台继续");
            false
        }
    }

    /// Identity-scoped cleanup: a late finisher must never wipe a newer review.
    pub fn finish_review(&self, id: &str) {
        let mut slot = self.review.lock().unwrap();
        if slot.as_ref().is_some_and(|run| run.id() == id)
            && let Some(run) = slot.take()
        {
            run.finish();
        }
    }

    #[cfg(test)]
    pub async fn wait_review_done(&self) {
        let run = self.review.lock().unwrap().clone();
        if let Some(run) = run {
            run.wait_done().await;
        }
    }

    pub fn record_review_summary(&self, summary: String) {
        *self.last_review_summary.lock().unwrap() = Some(summary);
    }

    pub fn last_review_summary(&self) -> Option<String> {
        self.last_review_summary.lock().unwrap().clone()
    }

    /// Remember the content hash a full read saw for `path`, so `write_file`
    /// can refuse to overwrite content the model never saw. A partial read
    /// never establishes the baseline.
    pub fn mark_read(&self, path: &Path, hash: u64, full: bool) {
        if full {
            self.read_files
                .lock()
                .unwrap()
                .insert(path.to_path_buf(), hash);
        }
    }

    /// Drop the baseline: after an edit the model no longer holds the full
    /// content it would need to rewrite the file safely.
    pub fn clear_read(&self, path: &Path) {
        self.read_files.lock().unwrap().remove(path);
    }

    pub fn read_hash(&self, path: &Path) -> Option<u64> {
        self.read_files.lock().unwrap().get(path).copied()
    }

    /// Thinking budget for this session: a session override wins, `auto`
    /// inherits the global config value.
    pub fn reasoning_level(
        &self,
        global: Option<crate::reasoning::ReasoningLevel>,
    ) -> Option<crate::reasoning::ReasoningLevel> {
        let stored = self.info.lock().unwrap().reasoning_effort.clone();
        match stored {
            Some(value) => match crate::reasoning::ReasoningLevel::parse(&value) {
                Ok(level) if !level.is_auto() => Some(level),
                _ => global,
            },
            None => global,
        }
    }

    pub async fn set_reasoning_effort(
        &self,
        store: &Store,
        level: Option<crate::reasoning::ReasoningLevel>,
    ) -> Result<()> {
        let level = level.filter(|level| !level.is_auto());
        let stored = level.map(|level| level.as_str().to_string());
        store
            .update_reasoning_effort(&self.id, stored.as_deref())
            .await?;
        self.info.lock().unwrap().reasoning_effort = stored;
        Ok(())
    }

    pub async fn push_message(
        &self,
        store: &Store,
        role: &str,
        content: &str,
    ) -> Result<MessageRow> {
        self.push_message_full(store, role, content, None, None, None)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn push_message_full(
        &self,
        store: &Store,
        role: &str,
        content: &str,
        tool_calls: Option<&str>,
        tool_call_id: Option<&str>,
        name: Option<&str>,
    ) -> Result<MessageRow> {
        self.push_message_meta(
            store,
            role,
            content,
            tool_calls,
            tool_call_id,
            name,
            MessageMeta::default(),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn push_message_meta(
        &self,
        store: &Store,
        role: &str,
        content: &str,
        tool_calls: Option<&str>,
        tool_call_id: Option<&str>,
        name: Option<&str>,
        meta: MessageMeta,
    ) -> Result<MessageRow> {
        let id = Uuid::new_v4().to_string();
        let row = store
            .insert_message_with_meta(
                &id,
                &self.id,
                NewMessage {
                    role,
                    content,
                    tool_calls,
                    tool_call_id,
                    name,
                },
                meta,
            )
            .await?;
        self.messages.lock().unwrap().push(row.clone());
        Ok(row)
    }

    pub async fn set_model(&self, store: &Store, model: &str) -> Result<()> {
        store.update_model(&self.id, model).await?;
        self.info.lock().unwrap().model = model.to_string();
        Ok(())
    }

    pub async fn add_usage(&self, store: &Store, usage: &TokenUsage, cost: f64) -> Result<()> {
        store.add_usage(&self.id, usage, cost).await?;
        let mut info = self.info.lock().unwrap();
        info.prompt_tokens = info.prompt_tokens.saturating_add(usage.prompt_tokens);
        info.completion_tokens = info
            .completion_tokens
            .saturating_add(usage.completion_tokens);
        info.total_tokens = info
            .total_tokens
            .saturating_add(usage.prompt_tokens.saturating_add(usage.completion_tokens));
        info.cached_tokens = info.cached_tokens.saturating_add(usage.cached_tokens);
        info.reasoning_tokens = info.reasoning_tokens.saturating_add(usage.reasoning_tokens);
        info.estimated_cost_usd += cost;
        Ok(())
    }

    pub fn compression_state(&self) -> (u32, Option<DateTime<Utc>>) {
        (
            *self.compression_failures.lock().unwrap(),
            *self.compression_cooldown_until.lock().unwrap(),
        )
    }

    pub async fn set_compression_state(
        &self,
        store: &Store,
        failures: u32,
        cooldown_until: Option<DateTime<Utc>>,
    ) -> Result<()> {
        *self.compression_failures.lock().unwrap() = failures;
        *self.compression_cooldown_until.lock().unwrap() = cooldown_until;
        {
            let mut info = self.info.lock().unwrap();
            info.compression_failures = failures;
            info.compression_cooldown_until = cooldown_until
                .map(|value| value.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
        }
        let cooldown =
            cooldown_until.map(|value| value.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
        store
            .set_compression_state(&self.id, failures, cooldown.as_deref())
            .await
    }

    pub fn compression_quality_state(&self) -> (u32, bool, Option<String>) {
        (
            *self.compression_ineffective.lock().unwrap(),
            *self.compression_verdict_pending.lock().unwrap(),
            self.compression_last_error.lock().unwrap().clone(),
        )
    }

    pub async fn set_compression_quality(
        &self,
        store: &Store,
        ineffective: u32,
        verdict_pending: bool,
        last_error: Option<&str>,
    ) -> Result<()> {
        *self.compression_ineffective.lock().unwrap() = ineffective;
        *self.compression_verdict_pending.lock().unwrap() = verdict_pending;
        *self.compression_last_error.lock().unwrap() = last_error.map(ToString::to_string);
        {
            let mut info = self.info.lock().unwrap();
            info.compression_ineffective = ineffective;
            info.compression_verdict_pending = verdict_pending;
            info.compression_last_error = last_error.map(ToString::to_string);
        }
        store
            .set_compression_quality(&self.id, ineffective, verdict_pending, last_error)
            .await
    }

    /// The next real provider usage decides whether the last summary helped.
    pub async fn apply_compression_verdict(
        &self,
        store: &Store,
        prompt_tokens: u64,
        threshold_tokens: usize,
    ) -> Result<CompressionVerdict> {
        let (mut ineffective, pending, _) = self.compression_quality_state();
        if !pending {
            return Ok(CompressionVerdict::Noop);
        }
        if prompt_tokens < threshold_tokens as u64 {
            self.set_compression_quality(store, 0, false, None).await?;
            return Ok(CompressionVerdict::Effective);
        }
        ineffective = ineffective.saturating_add(1);
        if ineffective >= 2 {
            let (failures, _) = self.compression_state();
            self.set_compression_state(
                store,
                failures,
                Some(Utc::now() + chrono::Duration::seconds(600)),
            )
            .await?;
        }
        self.set_compression_quality(
            store,
            ineffective,
            false,
            Some(&format!(
                "compression ineffective: prompt {prompt_tokens} >= threshold {threshold_tokens}"
            )),
        )
        .await?;
        Ok(CompressionVerdict::Ineffective { count: ineffective })
    }

    /// Replace one message's content in the in-memory snapshot after a prune.
    pub fn replace_message_content(&self, id: &str, content: &str) {
        let mut messages = self.messages.lock().unwrap();
        if let Some(message) = messages.iter_mut().find(|message| message.id == id) {
            message.content = content.to_string();
        }
    }

    pub async fn set_title(&self, store: &Store, title: &str) -> Result<()> {
        store.update_title(&self.id, title).await?;
        self.info.lock().unwrap().title = title.to_string();
        Ok(())
    }
}

pub struct SessionManager {
    store: Store,
    workspace: PathBuf,
    shell_dir: PathBuf,
    attachments_dir: PathBuf,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
}

impl SessionManager {
    pub fn new(
        store: Store,
        workspace: PathBuf,
        shell_dir: PathBuf,
        attachments_dir: PathBuf,
    ) -> Self {
        Self {
            store,
            workspace,
            shell_dir,
            attachments_dir,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub async fn create(&self, model: &str, system_prompt: String) -> Result<Arc<Session>> {
        self.create_with(model, system_prompt, self.workspace.clone(), None, "")
            .await
    }

    /// Create a session with an explicit workspace, tool subset and title.
    pub async fn create_with(
        &self,
        model: &str,
        system_prompt: String,
        workspace: PathBuf,
        toolsets: Option<Vec<String>>,
        title: &str,
    ) -> Result<Arc<Session>> {
        let id = Uuid::new_v4().to_string();
        self.store
            .create_session(&id, "", model, &system_prompt)
            .await?;
        let row = self
            .store
            .get_session(&id)
            .await?
            .context("创建会话后读取失败")?;
        let session = Arc::new(Session::from_row_with(
            row,
            Vec::new(),
            workspace,
            self.shell_dir.join(&id),
            toolsets,
        ));
        self.sessions
            .lock()
            .unwrap()
            .insert(id.clone(), session.clone());
        if !title.is_empty() {
            session.set_title(&self.store, title).await?;
        }
        Ok(session)
    }

    /// Create a session bound to an explicit workspace and tool subset (cron).
    pub async fn create_cron(
        &self,
        model: &str,
        system_prompt: String,
        workspace: PathBuf,
        toolsets: Option<Vec<String>>,
        title: &str,
    ) -> Result<Arc<Session>> {
        let session = self
            .create_with(model, system_prompt, workspace, toolsets, title)
            .await?;
        session.mark_cron();
        Ok(session)
    }

    pub async fn resume(&self, id: &str) -> Result<Arc<Session>> {
        if let Some(session) = self.sessions.lock().unwrap().get(id).cloned() {
            return Ok(session);
        }

        let row = self
            .store
            .get_session(id)
            .await?
            .with_context(|| format!("会话不存在: {id}"))?;
        let messages = self.store.load_messages(id).await?;
        let session = Arc::new(Session::from_row(
            row,
            messages,
            self.workspace.clone(),
            self.shell_dir.join(id),
        ));
        self.sessions
            .lock()
            .unwrap()
            .insert(id.to_string(), session.clone());
        Ok(session)
    }

    pub async fn get(&self, id: &str) -> Result<Arc<Session>> {
        self.resume(id).await
    }

    pub async fn list(&self, limit: i64) -> Result<Vec<SessionInfo>> {
        Ok(self
            .store
            .list_sessions(limit)
            .await?
            .iter()
            .map(SessionInfo::from)
            .collect())
    }

    /// In-memory sessions with a running turn or compression. Queued prompts are
    /// durable and will be restored after restart, so they do not count as busy.
    pub fn busy_sessions(&self) -> Vec<String> {
        let mut busy: Vec<String> = self
            .sessions
            .lock()
            .unwrap()
            .values()
            .filter(|session| session.is_busy())
            .map(|session| session.id.clone())
            .collect();
        busy.sort();
        busy
    }

    pub async fn resolve_unknown(&self, session_id: &str) -> Result<usize> {
        let resolved = self.store.resolve_unknown(session_id).await?;
        let session = self.resume(session_id).await?;
        session.set_queue_paused(false);
        Ok(resolved)
    }

    pub async fn delete(&self, id: &str) -> Result<()> {
        let session = self.sessions.lock().unwrap().get(id).cloned();
        if session.is_none() && self.store.get_session(id).await?.is_none() {
            bail!("会话不存在: {id}");
        }
        if let Some(session) = &session {
            if session.is_busy() {
                bail!("会话正忙，请先停止当前回合或等待压缩结束");
            }
            // A detached review is not part of the session's turn state; stop
            // it before the row and files disappear underneath it.
            session.preempt_review(crate::review::CANCEL_TIMEOUT).await;
            if !session.mark_deleted_if_idle() {
                bail!("会话正忙，请先停止当前回合或等待压缩结束");
            }
            // `maybe_spawn` installs before spawning. If one slipped in between
            // preempt and the Deleted transition, cancel it; new installs now
            // fail on the Deleted check.
            session.cancel_review();
            session.clear_queue();
        }
        // Queued admissions leave only through deletion; the FK cascade would
        // otherwise drop them silently without a terminal state.
        if let Err(err) = self
            .store
            .cancel_queued_admissions(id, "session deleted")
            .await
        {
            if let Some(session) = &session {
                session.restore_after_failed_delete();
            }
            return Err(err);
        }
        if let Err(err) = self.store.delete_session(id).await {
            if let Some(session) = &session {
                session.restore_after_failed_delete();
            }
            return Err(err);
        }
        self.sessions.lock().unwrap().remove(id);
        let _ = std::fs::remove_dir_all(self.shell_dir.join(id));
        // The row is already committed: file cleanup is best-effort, like Hermes'
        // post-delete retention work. A failure must not resurrect the session.
        let attachments = self.attachments_dir.join(id);
        if let Err(err) = std::fs::remove_dir_all(&attachments)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("删除会话附件失败 {}: {err}", attachments.display());
        }
        Ok(())
    }

    pub async fn get_or_create_route(
        &self,
        route: &str,
        model: &str,
        system_prompt: String,
    ) -> Result<Arc<Session>> {
        if let Some(session_id) = self.store.get_route(route).await?
            && let Ok(session) = self.resume(&session_id).await
        {
            return Ok(session);
        }
        let session = self.create(model, system_prompt).await?;
        self.store.set_route(route, &session.id).await?;
        Ok(session)
    }

    pub async fn set_route(&self, route: &str, session_id: &str) -> Result<()> {
        self.store.set_route(route, session_id).await
    }
}

#[cfg(test)]
mod interrupt_tests {
    use super::*;
    use crate::turn_loop::test_support::{harness, spawn};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn interrupt_stale_turn_does_not_cancel_current() {
        let server = spawn(Vec::new()).await;
        let harness = harness(server.port, |_| {}).await;
        let cancel = CancellationToken::new();
        let (events, _rx) = crate::turn::turn_events();
        harness
            .session
            .register_turn("turn-b", None, events, cancel.clone());
        let outcome = harness.session.interrupt(Some("turn-a"));
        assert!(
            matches!(
                outcome,
                InterruptOutcome::Stale { ref current_turn_id } if current_turn_id == "turn-b"
            ),
            "{outcome:?}"
        );
        assert!(
            !cancel.is_cancelled(),
            "a stale stop must not kill the newer turn"
        );
        assert_eq!(harness.session.active_turn_id().as_deref(), Some("turn-b"));
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn interrupt_cancels_a_detached_review_when_idle() {
        let server = spawn(Vec::new()).await;
        let harness = harness(server.port, |_| {}).await;
        let cancel = CancellationToken::new();
        let run = ReviewRun::new("review-1".to_string(), cancel.clone());
        assert!(harness.session.install_review(run.clone()));

        let outcome = harness.session.interrupt(Some("turn-x"));
        assert!(
            matches!(
                outcome,
                InterruptOutcome::ReviewCancelled { ref review_id } if review_id == "review-1"
            ),
            "{outcome:?}"
        );
        assert!(cancel.is_cancelled());
        assert!(!harness.session.is_busy());
        assert!(matches!(
            harness.session.interrupt(None),
            InterruptOutcome::NotRunning
        ));

        harness.session.finish_review("review-1");
        assert!(!harness.session.review_running());
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn review_install_is_exclusive_and_cleanup_is_identity_scoped() {
        let server = spawn(Vec::new()).await;
        let harness = harness(server.port, |_| {}).await;
        let first = ReviewRun::new("first".to_string(), CancellationToken::new());
        assert!(harness.session.install_review(first.clone()));
        assert!(!harness.session.install_review(ReviewRun::new(
            "second".to_string(),
            CancellationToken::new()
        )));

        harness.session.finish_review("second");
        assert!(
            harness.session.review_running(),
            "a late guard must not clear a newer review"
        );
        harness.session.finish_review("first");
        assert!(!harness.session.review_running());
        assert!(harness.session.mark_deleted_if_idle());
        assert!(
            !harness.session.install_review(ReviewRun::new(
                "after-delete".to_string(),
                CancellationToken::new()
            )),
            "a deleted session must not accept a review"
        );
        harness.session.restore_after_failed_delete();
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn review_cadence_stays_pending_until_reset() {
        let server = spawn(Vec::new()).await;
        let harness = harness(server.port, |_| {}).await;
        assert!(!harness.session.tick_memory_review(2));
        assert!(harness.session.tick_memory_review(2));
        assert!(
            harness.session.tick_memory_review(2),
            "a due counter must stay due until the review resets it"
        );
        assert!(harness.session.review_counters().0 >= 2);
        harness.session.reset_memory_review();
        assert!(!harness.session.tick_memory_review(2));

        assert!(!harness.session.add_skill_iterations(1, 2));
        assert!(harness.session.add_skill_iterations(1, 2));
        assert!(
            harness.session.add_skill_iterations(0, 2),
            "a due skill counter must stay due even with no new tool iterations"
        );
        harness.session.reset_skill_iterations();
        assert!(!harness.session.add_skill_iterations(1, 2));
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn delete_cancels_a_detached_review_before_removing_the_session() {
        let server = spawn(Vec::new()).await;
        let harness = harness(server.port, |_| {}).await;
        let cancel = CancellationToken::new();
        let run = ReviewRun::new("review-delete".to_string(), cancel.clone());
        assert!(harness.session.install_review(run));

        let session = harness.session.clone();
        tokio::spawn(async move {
            cancel.cancelled().await;
            session.finish_review("review-delete");
        });

        let result = harness.state.sessions.delete(&harness.session.id).await;
        assert!(result.is_ok(), "{result:?}");
        assert!(!harness.session.review_running());
        harness.cleanup();
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;
    use crate::turn_loop::test_support::{harness, spawn};

    fn prompt(kind: PromptKind, text: &str, events: &TurnEvents) -> QueuedPrompt {
        QueuedPrompt {
            admission_id: Uuid::new_v4().to_string(),
            turn_id: Uuid::new_v4().to_string(),
            input: TurnInput::text(text),
            kind,
            created_at: chrono::Utc::now().to_rfc3339(),
            cancel: CancellationToken::new(),
            events: events.clone(),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn queue_front_notice_preserves_order() {
        let server = spawn(Vec::new()).await;
        let harness = harness(server.port, |_| {}).await;
        let (events, _rx) = crate::turn::turn_events();
        assert!(matches!(
            harness
                .session
                .begin_or_enqueue(
                    prompt(PromptKind::User, "blocker", &events),
                    QueuePlacement::Back,
                    32
                )
                .unwrap(),
            StartOutcome::Started(_)
        ));
        harness
            .session
            .begin_or_enqueue(
                prompt(PromptKind::User, "user-1", &events),
                QueuePlacement::Back,
                32,
            )
            .unwrap();
        harness
            .session
            .begin_or_enqueue(
                prompt(PromptKind::Notice, "notice-1", &events),
                QueuePlacement::FrontNotice,
                32,
            )
            .unwrap();
        harness
            .session
            .begin_or_enqueue(
                prompt(PromptKind::Notice, "notice-2", &events),
                QueuePlacement::FrontNotice,
                32,
            )
            .unwrap();
        let items = harness.session.queue_snapshot();
        let kinds = items
            .iter()
            .map(|item| item.kind.as_str())
            .collect::<Vec<_>>();
        let previews = items
            .iter()
            .map(|item| item.text_preview.as_str())
            .collect::<Vec<_>>();
        assert_eq!(kinds, vec!["notice", "notice", "user"], "{items:?}");
        assert_eq!(previews, vec!["notice-1", "notice-2", "user-1"]);
        assert_eq!(items[0].position, 1);
        assert_eq!(items[2].position, 3);
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn queue_cap_rejects_33rd_user() {
        let server = spawn(Vec::new()).await;
        let harness = harness(server.port, |_| {}).await;
        let (events, _rx) = crate::turn::turn_events();
        harness
            .session
            .begin_or_enqueue(
                prompt(PromptKind::User, "blocker", &events),
                QueuePlacement::Back,
                32,
            )
            .unwrap();
        for index in 0..32 {
            harness
                .session
                .begin_or_enqueue(
                    prompt(PromptKind::User, &format!("user-{index}"), &events),
                    QueuePlacement::Back,
                    32,
                )
                .unwrap();
        }
        let rejected = harness.session.begin_or_enqueue(
            prompt(PromptKind::User, "user-32", &events),
            QueuePlacement::Back,
            32,
        );
        assert!(
            matches!(rejected, Err(ref err) if err.contains("队列已满（最多 32 条）")),
            "{rejected:?}"
        );
        assert_eq!(harness.session.queued_len(), 32);
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn queue_cap_allows_notice() {
        let server = spawn(Vec::new()).await;
        let harness = harness(server.port, |_| {}).await;
        let (events, _rx) = crate::turn::turn_events();
        harness
            .session
            .begin_or_enqueue(
                prompt(PromptKind::User, "blocker", &events),
                QueuePlacement::Back,
                1,
            )
            .unwrap();
        harness
            .session
            .begin_or_enqueue(
                prompt(PromptKind::User, "user-0", &events),
                QueuePlacement::Back,
                1,
            )
            .unwrap();
        let rejected = harness.session.begin_or_enqueue(
            prompt(PromptKind::User, "user-1", &events),
            QueuePlacement::Back,
            1,
        );
        assert!(rejected.is_err());
        harness
            .session
            .begin_or_enqueue(
                prompt(PromptKind::Notice, "notice", &events),
                QueuePlacement::FrontNotice,
                1,
            )
            .unwrap();
        let items = harness.session.queue_snapshot();
        assert_eq!(items[0].kind, "notice");
        harness.cleanup();
    }
}
