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
    /// `user`, `cron` or `ephemeral`.
    pub kind: String,
    /// Newest active message sequence at the moment this snapshot was read.
    pub last_seq: i64,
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
            kind: row.kind.clone(),
            last_seq: row.last_seq.max(0),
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

/// One question waiting for a surface answer. The session owns the slot, so a
/// turn (which serializes tool calls) has at most one question in flight and
/// the answer needs no global registry. Dropping the slot drops the sender,
/// which wakes the tool as a cancellation.
pub struct PendingClarify {
    pub id: String,
    pub question: String,
    pub choices: Option<Vec<String>>,
    pub multi_select: bool,
    pub index: usize,
    pub total: usize,
    /// Chat that asked, for transports that can address more than one.
    pub chat_id: Option<i64>,
    /// Multi-select toggles, as option indices.
    pub selected: std::collections::HashSet<usize>,
    /// Set when the surface asked for free text (the "Other" row).
    pub awaiting_text: bool,
    /// The message that shows the question, once a surface rendered it: a reply
    /// pointing there is an answer, not a new question.
    pub card_message_id: Option<i32>,
    answer: Option<tokio::sync::oneshot::Sender<Vec<String>>>,
}

impl PendingClarify {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        question: String,
        choices: Option<Vec<String>>,
        multi_select: bool,
        index: usize,
        total: usize,
        chat_id: Option<i64>,
        answer: tokio::sync::oneshot::Sender<Vec<String>>,
    ) -> Self {
        Self {
            id,
            question,
            choices,
            multi_select,
            index,
            total,
            chat_id,
            selected: std::collections::HashSet::new(),
            awaiting_text: false,
            card_message_id: None,
            answer: Some(answer),
        }
    }
}

/// The wire/UI view of a pending question: enough to re-render it after a CLI
/// reconnect, without exposing the answer channel.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PendingClarifyInfo {
    pub id: String,
    pub question: String,
    pub choices: Option<Vec<String>>,
    pub multi_select: bool,
    pub index: usize,
    pub total: usize,
    pub chat_id: Option<i64>,
    pub selected: Vec<usize>,
    pub awaiting_text: bool,
    /// The message that carries the question, when a surface rendered one.
    pub card_message_id: Option<i32>,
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
    messages: Mutex<Vec<Arc<MessageRow>>>,
    /// Parsed `tool_calls` per message id, populated on load and on write so a
    /// turn never re-parses the transcript (see `transcript::ToolCallCache`).
    tool_calls: Mutex<crate::transcript::ToolCallCache>,
    state: Mutex<SessionState>,
    notices: Mutex<Vec<SessionNotice>>,
    /// Corrections queued by `/steer`; appended only at round boundaries so a
    /// user row can never split an assistant tool-call group.
    steering: Mutex<Vec<String>>,
    current_turn: Mutex<Option<CurrentTurn>>,
    /// The one question a live turn may be blocked on (see `PendingClarify`).
    pending_clarify: Mutex<Option<PendingClarify>>,
    /// True while an interactive client is attached to this session's turns.
    /// A turn snapshots it at start: only a viewer that renders and answers
    /// questions may leave the model waiting for one.
    clarify_available: std::sync::atomic::AtomicBool,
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
    /// `user`, `cron` or `ephemeral`; persisted with the row.
    kind: String,
    /// Skill names the current system prompt was built from; `None` until the
    /// first skill tool call establishes it.
    skills_baseline: Mutex<Option<std::collections::HashSet<String>>>,
    turns_since_memory_review: std::sync::atomic::AtomicU32,
    iters_since_skill_review: std::sync::atomic::AtomicU32,
    review_counters_seeded: std::sync::atomic::AtomicBool,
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
        let tool_calls = messages
            .iter()
            .filter_map(|message| {
                message.tool_calls.as_ref().map(|_| {
                    (
                        message.id.clone(),
                        Arc::new(crate::transcript::parse_tool_calls(
                            message.tool_calls.as_deref(),
                        )),
                    )
                })
            })
            .collect::<crate::transcript::ToolCallCache>();
        Self {
            id: row.id.clone(),
            system_prompt: Mutex::new(row.system_prompt.clone()),
            shell: tokio::sync::Mutex::new(ShellSession::new(workspace.clone(), shell_dir)),
            info: Mutex::new(SessionInfo::from(&row)),
            messages: Mutex::new(messages.into_iter().map(Arc::new).collect()),
            tool_calls: Mutex::new(tool_calls),
            state: Mutex::new(SessionState {
                activity: SessionActivity::Idle,
                queue: VecDeque::new(),
                paused,
            }),
            notices: Mutex::new(Vec::new()),
            steering: Mutex::new(Vec::new()),
            current_turn: Mutex::new(None),
            pending_clarify: Mutex::new(None),
            clarify_available: std::sync::atomic::AtomicBool::new(false),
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
            kind: row.kind.clone(),
            skills_baseline: Mutex::new(None),
            turns_since_memory_review: std::sync::atomic::AtomicU32::new(0),
            iters_since_skill_review: std::sync::atomic::AtomicU32::new(0),
            review_counters_seeded: std::sync::atomic::AtomicBool::new(false),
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
        self.kind == "cron"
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

    /// A snapshot that clones only `Arc` pointers: the row bodies stay shared
    /// with the session until a prune rewrites them.
    pub fn messages_snapshot(&self) -> Vec<Arc<MessageRow>> {
        self.messages.lock().unwrap().clone()
    }

    /// Borrow the parsed-call cache for a synchronous request rebuild.
    pub(crate) fn tool_call_cache(
        &self,
    ) -> std::sync::MutexGuard<'_, crate::transcript::ToolCallCache> {
        self.tool_calls.lock().unwrap()
    }

    /// Rough prompt size of the stored history, without cloning it.
    pub fn estimated_tokens(&self) -> usize {
        let messages = self.messages.lock().unwrap();
        messages
            .iter()
            .map(|message| crate::compress::message_tokens(message))
            .fold(0usize, usize::saturating_add)
    }

    /// One page of the in-memory history for the wire/UI, without copying the
    /// whole transcript. Returns `(rows, total, filtered_total)`.
    pub fn page_messages(
        &self,
        limit: usize,
        before_seq: Option<i64>,
    ) -> (Vec<Arc<MessageRow>>, usize, usize) {
        let messages = self.messages.lock().unwrap();
        let total = messages.len();
        let matching = messages
            .iter()
            .filter(|message| before_seq.is_none_or(|before| message.seq < before))
            .collect::<Vec<_>>();
        let filtered_total = matching.len();
        let start = filtered_total.saturating_sub(limit);
        let page = matching[start..]
            .iter()
            .map(|row| Arc::clone(row))
            .collect();
        (page, total, filtered_total)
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
        history: &[Arc<MessageRow>],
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
        let tool_calls = messages
            .iter()
            .filter_map(|message| {
                message.tool_calls.as_ref().map(|_| {
                    (
                        message.id.clone(),
                        Arc::new(crate::transcript::parse_tool_calls(
                            message.tool_calls.as_deref(),
                        )),
                    )
                })
            })
            .collect::<crate::transcript::ToolCallCache>();
        let last_seq = messages
            .iter()
            .map(|message| message.seq)
            .max()
            .unwrap_or(0);
        *self.messages.lock().unwrap() = messages.into_iter().map(Arc::new).collect();
        *self.tool_calls.lock().unwrap() = tool_calls;
        self.info.lock().unwrap().last_seq = last_seq;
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

    pub fn messages_len(&self) -> usize {
        self.messages.lock().unwrap().len()
    }

    /// A session the cache may drop without losing anything a caller could
    /// observe: no turn, no compaction, no queued prompt, no live review.
    pub fn is_evictable(&self) -> bool {
        let (idle, queue_empty, paused) = {
            let state = self.state.lock().unwrap();
            (
                state.activity == SessionActivity::Idle,
                state.queue.is_empty(),
                state.paused,
            )
        };
        idle && queue_empty
            && !paused
            && self.current_turn.lock().unwrap().is_none()
            && self
                .review
                .lock()
                .unwrap()
                .as_ref()
                .is_none_or(|run| run.is_done())
    }

    /// Rough resident size of this session, used only for cache accounting.
    /// It covers the replayable transcript, the decoded image cache and the
    /// system prompt; per-row struct overhead is approximated.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = self.system_prompt.lock().unwrap().len();
        {
            let messages = self.messages.lock().unwrap();
            for message in messages.iter() {
                total = total
                    .saturating_add(message.content.len())
                    .saturating_add(message.tool_calls.as_deref().map_or(0, str::len))
                    .saturating_add(message.tool_call_id.as_deref().map_or(0, str::len))
                    .saturating_add(message.name.as_deref().map_or(0, str::len))
                    .saturating_add(message.reasoning_content.as_deref().map_or(0, str::len))
                    .saturating_add(message.attachments_json.as_deref().map_or(0, str::len))
                    .saturating_add(96);
            }
        }
        total.saturating_add(self.image_cache.lock().unwrap().bytes)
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
            // A question belongs to the turn that asked it; a late finisher
            // must not leave a sender behind for the next turn to trip over.
            *self.pending_clarify.lock().unwrap() = None;
        }
    }

    /// The live turn's id and event stream for a reconnecting viewer. The
    /// receiver is a new subscriber; events sent while nobody listened are not
    /// replayed (the session's question slot covers the one blocking state).
    pub fn current_turn_events(&self) -> Option<(String, TurnEvents)> {
        self.current_turn
            .lock()
            .unwrap()
            .as_ref()
            .map(|turn| (turn.turn_id.clone(), turn.events.clone()))
    }

    /// Queued admissions keep their event sender. A reconnecting viewer that
    /// missed the submit response can still attach before they start.
    pub fn queued_turn_events(&self) -> Vec<(String, TurnEvents)> {
        let state = self.state.lock().unwrap();
        state
            .queue
            .iter()
            .map(|queued| (queued.turn_id.clone(), queued.events.clone()))
            .collect()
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

    pub fn set_clarify_available(&self, available: bool) {
        self.clarify_available
            .store(available, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn clarify_available(&self) -> bool {
        self.clarify_available
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Install the turn's one waiting question. False means another question
    /// is still pending (a bug: tool calls are serial), never "replaced".
    pub fn begin_clarify(&self, pending: PendingClarify) -> bool {
        let mut slot = self.pending_clarify.lock().unwrap();
        if slot.is_some() {
            return false;
        }
        *slot = Some(pending);
        true
    }

    /// Resolve the pending question. `values` is empty for a skip; the answer
    /// channel decides whether the tool sees an answer or `skipped`.
    pub fn answer_clarify(&self, id: &str, values: Vec<String>) -> std::result::Result<(), String> {
        let mut slot = self.pending_clarify.lock().unwrap();
        let Some(pending) = slot.as_ref() else {
            return Err("提问已结束或已过期".to_string());
        };
        if pending.id != id {
            return Err("提问已更新，请重新回答".to_string());
        }
        let Some(mut pending) = slot.take() else {
            return Err("提问已结束或已过期".to_string());
        };
        let Some(sender) = pending.answer.take() else {
            return Err("提问已结束或已过期".to_string());
        };
        sender
            .send(values)
            .map_err(|_| "提问已结束或已过期".to_string())
    }

    /// Flip one multi-select option and return the checked indices. Single
    /// select surfaces never call this; the tool still accepts one value.
    pub fn toggle_clarify(
        &self,
        id: &str,
        option: usize,
    ) -> std::result::Result<Vec<usize>, String> {
        let mut slot = self.pending_clarify.lock().unwrap();
        let Some(pending) = slot.as_mut() else {
            return Err("提问已结束或已过期".to_string());
        };
        if pending.id != id {
            return Err("提问已更新，请重新回答".to_string());
        }
        if pending
            .choices
            .as_ref()
            .is_none_or(|choices| option >= choices.len())
        {
            return Err(format!("选项不存在: {option}"));
        }
        if !pending.selected.remove(&option) {
            pending.selected.insert(option);
        }
        let mut selected = pending.selected.iter().copied().collect::<Vec<_>>();
        selected.sort_unstable();
        Ok(selected)
    }

    /// Switch the pending question into free-text capture (the "Other" row).
    pub fn await_clarify_text(&self, id: &str) -> std::result::Result<(), String> {
        let mut slot = self.pending_clarify.lock().unwrap();
        let Some(pending) = slot.as_mut() else {
            return Err("提问已结束或已过期".to_string());
        };
        if pending.id != id {
            return Err("提问已更新，请重新回答".to_string());
        }
        pending.awaiting_text = true;
        Ok(())
    }

    /// Abandon the question: the waiter wakes as `cancelled`, exactly as if
    /// the turn had been interrupted. Used when the surface switches away and
    /// no one can answer any more.
    pub fn cancel_clarify(&self, id: &str) -> bool {
        let mut slot = self.pending_clarify.lock().unwrap();
        if slot.as_ref().is_some_and(|pending| pending.id == id) {
            *slot = None;
            return true;
        }
        false
    }

    /// Drop the question only when it still belongs to `id`; a stale clear
    /// must not cancel the next question.
    pub fn clear_clarify(&self, id: &str) {
        let mut slot = self.pending_clarify.lock().unwrap();
        if slot.as_ref().is_some_and(|pending| pending.id == id) {
            *slot = None;
        }
    }

    /// Record the message that shows the question, so a reply to it can be read
    /// as an answer instead of a new turn.
    pub fn set_clarify_card(&self, id: &str, message_id: i32) {
        let mut slot = self.pending_clarify.lock().unwrap();
        if let Some(pending) = slot.as_mut()
            && pending.id == id
        {
            pending.card_message_id = Some(message_id);
        }
    }

    pub fn pending_clarify_info(&self) -> Option<PendingClarifyInfo> {
        let slot = self.pending_clarify.lock().unwrap();
        slot.as_ref().map(|pending| PendingClarifyInfo {
            id: pending.id.clone(),
            question: pending.question.clone(),
            choices: pending.choices.clone(),
            multi_select: pending.multi_select,
            index: pending.index,
            total: pending.total,
            chat_id: pending.chat_id,
            selected: {
                let mut selected = pending.selected.iter().copied().collect::<Vec<_>>();
                selected.sort_unstable();
                selected
            },
            awaiting_text: pending.awaiting_text,
            card_message_id: pending.card_message_id,
        })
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
        self.messages.lock().unwrap().push(Arc::new(row.clone()));
        self.info.lock().unwrap().last_seq = row.seq;
        if row.tool_calls.is_some() {
            self.tool_calls.lock().unwrap().insert(
                row.id.clone(),
                Arc::new(crate::transcript::parse_tool_calls(
                    row.tool_calls.as_deref(),
                )),
            );
        }
        Ok(row)
    }

    /// Queue a mid-turn correction. History is mutated only by
    /// [`Self::drain_steering`] at a round boundary, so a user row can never
    /// split an assistant tool-call group.
    pub fn queue_steering(&self, text: &str) -> usize {
        let mut pending = self.steering.lock().unwrap();
        pending.push(format!("[Steering instruction]\n{text}"));
        pending.len()
    }

    /// Append queued corrections at a safe boundary. Returns how many were
    /// inserted. A failed write leaves the remaining corrections queued.
    pub async fn drain_steering(&self, store: &Store) -> Result<usize> {
        let mut inserted = 0;
        loop {
            let text = self.steering.lock().unwrap().first().cloned();
            let Some(text) = text else {
                break;
            };
            let last_role = self
                .messages
                .lock()
                .unwrap()
                .last()
                .map(|message| message.role.clone());
            if last_role.as_deref() == Some("user") {
                // Keep role alternation for strict ChatML endpoints: an appended
                // user correction after the accepted user row would merge into
                // one request. The checkpoint is model-authored, not a user
                // message.
                self.push_message_meta(
                    store,
                    "assistant",
                    "[Steering checkpoint]",
                    None,
                    None,
                    None,
                    MessageMeta {
                        finish_reason: Some("steering".to_string()),
                        ..Default::default()
                    },
                )
                .await?;
            }
            self.push_message_meta(
                store,
                "user",
                &text,
                None,
                None,
                None,
                MessageMeta::default(),
            )
            .await?;
            self.steering.lock().unwrap().remove(0);
            inserted += 1;
        }
        Ok(inserted)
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
            Arc::make_mut(message).content = content.to_string();
        }
    }

    pub async fn set_title(&self, store: &Store, title: &str) -> Result<()> {
        store.update_title(&self.id, title).await?;
        self.info.lock().unwrap().title = title.to_string();
        Ok(())
    }
}

/// Defaults mirror `Config::default()`; tests and embedders that call
/// `SessionManager::new` get the same bound as the daemon.
#[cfg(test)]
const DEFAULT_MAX_CACHED_SESSIONS: usize = 32;
#[cfg(test)]
const DEFAULT_MAX_CACHED_SESSION_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
struct CacheLimits {
    max_sessions: usize,
    max_bytes: usize,
}

#[derive(Default)]
struct SessionCache {
    entries: HashMap<String, Arc<Session>>,
    /// Least-recently-used order; the front is the first eviction candidate.
    order: VecDeque<String>,
}

impl SessionCache {
    fn get(&mut self, id: &str) -> Option<Arc<Session>> {
        let session = self.entries.get(id)?.clone();
        self.touch(id);
        Some(session)
    }

    fn touch(&mut self, id: &str) {
        self.order.retain(|key| key != id);
        self.order.push_back(id.to_string());
    }

    fn insert(&mut self, session: Arc<Session>) {
        let id = session.id.clone();
        self.entries.insert(id.clone(), session);
        self.touch(&id);
    }

    fn remove(&mut self, id: &str) -> Option<Arc<Session>> {
        self.order.retain(|key| key != id);
        self.entries.remove(id)
    }
}

pub struct SessionManager {
    store: Store,
    workspace: PathBuf,
    shell_dir: PathBuf,
    attachments_dir: PathBuf,
    limits: CacheLimits,
    sessions: Mutex<SessionCache>,
    /// Serializes `resume` misses, so two callers can never materialize two
    /// `Session` values for one id (their in-memory histories would diverge).
    resume_lock: tokio::sync::Mutex<()>,
    /// Serializes cron retention passes run by parallel cron jobs.
    cron_prune: tokio::sync::Mutex<()>,
}

impl SessionManager {
    #[cfg(test)]
    pub fn new(
        store: Store,
        workspace: PathBuf,
        shell_dir: PathBuf,
        attachments_dir: PathBuf,
    ) -> Self {
        Self::new_with_limits(
            store,
            workspace,
            shell_dir,
            attachments_dir,
            DEFAULT_MAX_CACHED_SESSIONS,
            DEFAULT_MAX_CACHED_SESSION_BYTES,
        )
    }

    pub fn new_with_limits(
        store: Store,
        workspace: PathBuf,
        shell_dir: PathBuf,
        attachments_dir: PathBuf,
        max_cached_sessions: usize,
        max_cached_session_bytes: usize,
    ) -> Self {
        Self {
            store,
            workspace,
            shell_dir,
            attachments_dir,
            limits: CacheLimits {
                max_sessions: max_cached_sessions,
                max_bytes: max_cached_session_bytes,
            },
            sessions: Mutex::new(SessionCache::default()),
            resume_lock: tokio::sync::Mutex::new(()),
            cron_prune: tokio::sync::Mutex::new(()),
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Cached entry count; tests use this to assert the bound.
    #[cfg(test)]
    pub fn cached_len(&self) -> usize {
        self.sessions.lock().unwrap().entries.len()
    }

    #[cfg(test)]
    pub fn is_cached(&self, id: &str) -> bool {
        self.sessions.lock().unwrap().entries.contains_key(id)
    }

    pub async fn create(&self, model: &str, system_prompt: String) -> Result<Arc<Session>> {
        self.create_kind(model, system_prompt, "user").await
    }

    pub async fn create_kind(
        &self,
        model: &str,
        system_prompt: String,
        kind: &str,
    ) -> Result<Arc<Session>> {
        self.create_with_kind(model, system_prompt, self.workspace.clone(), None, "", kind)
            .await
    }

    pub async fn create_with_kind(
        &self,
        model: &str,
        system_prompt: String,
        workspace: PathBuf,
        toolsets: Option<Vec<String>>,
        title: &str,
        kind: &str,
    ) -> Result<Arc<Session>> {
        let id = Uuid::new_v4().to_string();
        self.store
            .create_session_with_kind(&id, "", model, &system_prompt, kind)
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
        self.cache_session(session.clone());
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
        self.create_with_kind(model, system_prompt, workspace, toolsets, title, "cron")
            .await
    }

    pub async fn resume(&self, id: &str) -> Result<Arc<Session>> {
        if let Some(session) = self.sessions.lock().unwrap().get(id) {
            return Ok(session);
        }
        // A miss must load once: the second caller waits here and then finds
        // the entry. Two live `Session`s for one id would each keep their own
        // message snapshot and silently diverge.
        let _loading = self.resume_lock.lock().await;
        if let Some(session) = self.sessions.lock().unwrap().get(id) {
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
        self.cache_session(session.clone());
        Ok(session)
    }

    pub async fn get(&self, id: &str) -> Result<Arc<Session>> {
        self.resume(id).await
    }

    pub async fn list(&self, limit: i64, include_cron: bool) -> Result<Vec<SessionInfo>> {
        Ok(self
            .store
            .list_sessions(limit, include_cron)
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
            .entries
            .values()
            .filter(|session| session.is_busy())
            .map(|session| session.id.clone())
            .collect();
        busy.sort();
        busy
    }

    /// Drop a cached session without touching its row or files. Used by cron
    /// after a run: the caller owns the only remaining `Arc` by then, and the
    /// durable transcript stays available through `resume`.
    ///
    /// The strong-count check that protects LRU eviction is intentionally not
    /// applied here: a turn task may still hold a clone for a few instructions
    /// after the terminal event, but it never mutates the session again.
    pub fn forget(&self, id: &str) -> bool {
        let mut cache = self.sessions.lock().unwrap();
        let Some(session) = cache.entries.get(id) else {
            return false;
        };
        if session.is_busy() || session.queued_len() > 0 {
            return false;
        }
        cache.remove(id);
        true
    }

    /// Delete cron sessions beyond the retention window, together with their
    /// shell and attachment directories. A running session is left alone: the
    /// next pass (or the next run) will catch it.
    pub async fn prune_cron_sessions(&self, keep: usize) -> Result<usize> {
        if keep == 0 {
            return Ok(0);
        }
        let _guard = self.cron_prune.lock().await;
        let ids = self.store.cron_session_ids_beyond(keep as i64).await?;
        let mut removed = 0;
        for id in ids {
            let cached = self.sessions.lock().unwrap().entries.get(&id).cloned();
            if cached.as_ref().is_some_and(|session| {
                session.is_busy() || session.review_running() || session.queued_len() > 0
            }) {
                continue;
            }
            if let Err(err) = self
                .store
                .cancel_queued_admissions(&id, "cron session expired")
                .await
            {
                log::warn!("取消过期 cron 会话的排队回合失败 {id}: {err:#}");
            }
            if let Err(err) = self.store.delete_session(&id).await {
                log::warn!("删除过期 cron 会话失败 {id}: {err:#}");
                continue;
            }
            self.sessions.lock().unwrap().remove(&id);
            self.remove_session_dirs(&id);
            removed += 1;
        }
        if removed > 0 {
            log::info!("清理 {removed} 个超出保留窗口的 cron 会话");
        }
        Ok(removed)
    }

    fn cache_session(&self, session: Arc<Session>) {
        let mut cache = self.sessions.lock().unwrap();
        cache.insert(session);
        self.evict_locked(&mut cache);
    }

    /// Evict idle, unreferenced sessions until both limits hold.
    ///
    /// `Arc::strong_count == 1` is the safety gate: while it holds, the map is
    /// the only owner, so no request can be mid-turn on this value. A caller
    /// that raced `get` either cloned before the removal (count > 1 → no
    /// eviction) or arrives after it (fresh `resume` from the DB).
    fn evict_locked(&self, cache: &mut SessionCache) {
        if self.limits.max_sessions == 0 && self.limits.max_bytes == 0 {
            return;
        }
        let mut bytes: usize = cache
            .entries
            .values()
            .map(|session| session.estimated_bytes())
            .sum();
        loop {
            let over_count =
                self.limits.max_sessions > 0 && cache.entries.len() > self.limits.max_sessions;
            let over_bytes = self.limits.max_bytes > 0 && bytes > self.limits.max_bytes;
            if !over_count && !over_bytes {
                return;
            }
            let victim = cache
                .order
                .iter()
                .find(|id| {
                    cache.entries.get(*id).is_some_and(|session| {
                        Arc::strong_count(session) == 1 && session.is_evictable()
                    })
                })
                .cloned();
            let Some(id) = victim else {
                return;
            };
            if let Some(session) = cache.remove(&id) {
                bytes = bytes.saturating_sub(session.estimated_bytes());
                log::debug!("逐出空闲会话 {id}（缓存 {} 个）", cache.entries.len());
            }
        }
    }

    fn remove_session_dirs(&self, id: &str) {
        let _ = std::fs::remove_dir_all(self.shell_dir.join(id));
        let attachments = self.attachments_dir.join(id);
        if let Err(err) = std::fs::remove_dir_all(&attachments)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("删除会话附件失败 {}: {err}", attachments.display());
        }
    }

    pub async fn resolve_unknown(&self, session_id: &str) -> Result<usize> {
        let resolved = self.store.resolve_unknown(session_id).await?;
        let session = self.resume(session_id).await?;
        session.set_queue_paused(false);
        Ok(resolved)
    }

    pub async fn delete(&self, id: &str) -> Result<()> {
        let session = self.sessions.lock().unwrap().entries.get(id).cloned();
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
        // The row is already committed: file cleanup is best-effort, like Hermes'
        // post-delete retention work. A failure must not resurrect the session.
        self.remove_session_dirs(id);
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
    async fn steering_inserts_a_user_row_after_an_assistant_row() {
        let server = spawn(Vec::new()).await;
        let harness = harness(server.port, |_| {}).await;
        let store = harness.state.sessions.store().clone();
        harness
            .session
            .push_message(&store, "user", "hello")
            .await
            .unwrap();
        harness
            .session
            .push_message(&store, "assistant", "working")
            .await
            .unwrap();
        assert_eq!(harness.session.queue_steering("use the other file"), 1);
        assert_eq!(
            harness.session.messages_snapshot().len(),
            2,
            "queued steering must not mutate history before a safe boundary"
        );
        harness.session.drain_steering(&store).await.unwrap();
        let messages = harness.session.messages_snapshot();
        assert_eq!(messages.last().unwrap().role, "user");
        assert!(
            messages
                .last()
                .unwrap()
                .content
                .contains("[Steering instruction]")
        );
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn steering_closes_an_open_user_turn_with_a_checkpoint() {
        let server = spawn(Vec::new()).await;
        let harness = harness(server.port, |_| {}).await;
        let store = harness.state.sessions.store().clone();
        harness
            .session
            .push_message(&store, "user", "hello")
            .await
            .unwrap();
        assert_eq!(harness.session.queue_steering("use the other file"), 1);
        assert_eq!(harness.session.drain_steering(&store).await.unwrap(), 1);
        let messages = harness.session.messages_snapshot();
        assert_eq!(messages.len(), 3, "{messages:?}");
        assert_eq!(messages[1].role, "assistant");
        assert_eq!(messages[1].content, "[Steering checkpoint]");
        assert_eq!(messages[2].role, "user");
        assert!(
            messages[2]
                .content
                .contains("[Steering instruction]\nuse the other file")
        );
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

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use crate::turn_loop::test_support::{harness, spawn};

    fn prompt(text: &str, events: &TurnEvents) -> QueuedPrompt {
        QueuedPrompt {
            admission_id: Uuid::new_v4().to_string(),
            turn_id: Uuid::new_v4().to_string(),
            input: TurnInput::text(text),
            kind: PromptKind::User,
            created_at: chrono::Utc::now().to_rfc3339(),
            cancel: CancellationToken::new(),
            events: events.clone(),
        }
    }

    fn manager(state: &crate::daemon::AppState, dir: &Path, max_sessions: usize) -> SessionManager {
        SessionManager::new_with_limits(
            state.sessions.store().clone(),
            state.config.workspace.clone(),
            dir.join("shell"),
            dir.join("attachments"),
            max_sessions,
            0,
        )
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cache_bounds_idle_sessions_and_resume_restores_history() {
        let server = spawn(Vec::new()).await;
        let harness = harness(server.port, |_| {}).await;
        let manager = manager(&harness.state, &harness.dir, 3);

        let mut ids = Vec::new();
        for index in 0..100 {
            let session = manager
                .create("m", format!("system-{index}"))
                .await
                .unwrap();
            session
                .push_message(manager.store(), "user", &format!("hello-{index}"))
                .await
                .unwrap();
            ids.push(session.id.clone());
            drop(session);
        }
        assert!(
            manager.cached_len() <= 3,
            "cache grew to {} entries",
            manager.cached_len()
        );

        // The first ten sessions were evicted; their transcript comes back
        // from the database on resume, not from memory.
        let resumed = manager.resume(&ids[0]).await.unwrap();
        assert_eq!(resumed.messages_len(), 1);
        assert_eq!(resumed.messages_snapshot()[0].content, "hello-0");
        assert_eq!(resumed.info().last_seq, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn eviction_never_drops_a_running_or_queued_session() {
        let server = spawn(Vec::new()).await;
        let harness = harness(server.port, |_| {}).await;
        let manager = manager(&harness.state, &harness.dir, 1);

        let busy = manager.create("m", "busy".to_string()).await.unwrap();
        let (events, _rx) = crate::turn::turn_events();
        assert!(matches!(
            busy.begin_or_enqueue(prompt("go", &events), QueuePlacement::Back, 8),
            Ok(StartOutcome::Started(_))
        ));
        assert!(!busy.is_evictable(), "a running turn is not evictable");
        let weak = Arc::downgrade(&busy);
        drop(busy);

        // Creating more sessions forces eviction passes.
        for index in 0..5 {
            let session = manager.create("m", format!("other-{index}")).await.unwrap();
            drop(session);
        }
        assert!(
            weak.upgrade().is_some(),
            "a session with a live turn must stay in the cache"
        );
        assert!(manager.cached_len() <= 2, "busy entry plus the current one");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn forget_only_removes_idle_sessions() {
        let server = spawn(Vec::new()).await;
        let harness = harness(server.port, |_| {}).await;
        let manager = manager(&harness.state, &harness.dir, 0);

        let session = manager.create("m", "idle".to_string()).await.unwrap();
        let id = session.id.clone();
        drop(session);
        assert!(manager.forget(&id));
        assert_eq!(manager.cached_len(), 0);
        assert!(manager.resume(&id).await.is_ok());

        let busy = manager.resume(&id).await.unwrap();
        let (events, _rx) = crate::turn::turn_events();
        assert!(
            busy.begin_or_enqueue(prompt("go", &events), QueuePlacement::Back, 8)
                .is_ok()
        );
        drop(busy);
        assert!(!manager.forget(&id), "a running session is not forgotten");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cron_retention_trims_rows_and_directories() {
        let server = spawn(Vec::new()).await;
        let harness = harness(server.port, |_| {}).await;
        let manager = manager(&harness.state, &harness.dir, 1);
        let shell_root = harness.dir.join("shell");
        let attachments_root = harness.dir.join("attachments");
        let workspace = harness.state.config.workspace.clone();

        let mut ids = Vec::new();
        for index in 0..5 {
            let session = manager
                .create_cron(
                    "m",
                    "system".to_string(),
                    workspace.clone(),
                    None,
                    &format!("cron: job-{index}"),
                )
                .await
                .unwrap();
            assert!(session.cron(), "cron kind must survive the DB round-trip");
            std::fs::create_dir_all(shell_root.join(&session.id)).unwrap();
            std::fs::create_dir_all(attachments_root.join(&session.id)).unwrap();
            ids.push(session.id.clone());
            drop(session);
        }
        assert!(
            manager.cached_len() <= 1,
            "idle sessions were evicted ({} left)",
            manager.cached_len()
        );

        let removed = manager.prune_cron_sessions(2).await.unwrap();
        assert_eq!(removed, 3);
        let rows = manager.list(50, true).await.unwrap();
        assert_eq!(rows.iter().filter(|row| row.kind == "cron").count(), 2);
        assert!(
            manager
                .list(50, false)
                .await
                .unwrap()
                .iter()
                .all(|row| row.kind != "cron"),
            "cron rows stay hidden from the default picker"
        );

        let mut survivors = 0;
        for id in &ids {
            if manager.store().session_exists(id).await.unwrap() {
                survivors += 1;
            }
        }
        assert_eq!(survivors, 2);
        let shell_dirs = std::fs::read_dir(&shell_root).unwrap().count();
        let attachment_dirs = std::fs::read_dir(&attachments_root).unwrap().count();
        assert_eq!(shell_dirs, 2);
        assert_eq!(attachment_dirs, 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pages_and_token_estimate_never_copy_the_whole_history() {
        let server = spawn(Vec::new()).await;
        let harness = harness(server.port, |_| {}).await;
        for index in 0..6 {
            harness
                .session
                .push_message(
                    harness.state.sessions.store(),
                    "user",
                    &format!("message-{index}"),
                )
                .await
                .unwrap();
        }
        let info = harness.session.info();
        assert_eq!(info.last_seq, 6, "info tracks the newest row");

        let (page, total, filtered) = harness.session.page_messages(2, None);
        assert_eq!((page.len(), total, filtered), (2, 6, 6));
        assert_eq!(page[1].content, "message-5");
        let (page, _, filtered) = harness.session.page_messages(10, Some(5));
        assert_eq!(filtered, 4);
        assert_eq!(page.last().unwrap().seq, 4);
        assert!(harness.session.estimated_tokens() > 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn list_rows_omit_the_system_prompt_and_filter_cron() {
        let server = spawn(Vec::new()).await;
        let harness = harness(server.port, |_| {}).await;
        let store = harness.state.sessions.store().clone();

        let user = haness_create_user(&store).await;
        store
            .create_session_with_kind(
                &Uuid::new_v4().to_string(),
                "cron: x",
                "m",
                "prompt",
                "cron",
            )
            .await
            .unwrap();

        let rows = store.list_sessions(50, false).await.unwrap();
        assert!(!rows.iter().any(|row| row.kind == "cron"));
        let user_row = rows
            .iter()
            .find(|row| row.id == user)
            .expect("the user session is listed");
        assert!(
            user_row.system_prompt.is_empty(),
            "the summary query must not read the largest column"
        );

        let all = store.list_sessions(50, true).await.unwrap();
        assert!(all.iter().any(|row| row.kind == "cron"));
        assert_eq!(all.len(), rows.len() + 1);
    }

    async fn haness_create_user(store: &Store) -> String {
        let id = Uuid::new_v4().to_string();
        store
            .create_session(&id, "", "m", "a very long system prompt")
            .await
            .unwrap();
        id
    }
}
