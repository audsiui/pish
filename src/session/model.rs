use super::cache::ImageCache;
use crate::channel::ChannelRoute;
use crate::shell::ShellSession;
use crate::store::MessageRow;
use crate::store::SessionRow;
use crate::turn::TurnEvents;
use crate::turn::TurnInput;
use chrono::DateTime;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    User,
    Notice,
    /// A notice turn that carries background subagent results. Only this kind
    /// is mirrored to the session's notice stream; a plain notice stays in
    /// history.
    SubagentNotice,
}

impl PromptKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Notice => "notice",
            Self::SubagentNotice => "subagent_notice",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "notice" => Self::Notice,
            "subagent_notice" => Self::SubagentNotice,
            _ => Self::User,
        }
    }

    /// Both notice kinds jump the queue and batch together; only
    /// `SubagentNotice` is mirrored to the notice stream.
    pub fn is_notice(self) -> bool {
        matches!(self, Self::Notice | Self::SubagentNotice)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueuePlacement {
    Back,
    FrontNotice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryMode {
    Queue,
    Steer,
}

impl DeliveryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queue => "queue",
            Self::Steer => "steer",
        }
    }
}

/// One pending mid-turn correction. Persisted items carry an admission id and
/// survive restarts; subagent steering has no admission and stays in memory.
#[derive(Debug, Clone)]
pub struct SteerItem {
    /// Internal identity for safe removal while draining.
    pub id: String,
    pub admission_id: Option<String>,
    pub input: TurnInput,
    pub kind: PromptKind,
    pub created_at: String,
}

impl SteerItem {
    pub fn new(
        admission_id: Option<String>,
        input: TurnInput,
        kind: PromptKind,
        created_at: String,
    ) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            admission_id,
            input,
            kind,
            created_at,
        }
    }
}

/// Serializable view of one pending steer shown by the WebUI.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SteerItemInfo {
    pub admission_id: String,
    pub position: usize,
    pub text_preview: String,
    pub origin: Option<String>,
    pub kind: String,
    pub created_at: String,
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
    /// Broadcast source every subscriber attaches to.
    pub events: TurnEvents,
    /// True when this turn was promoted from a pending steer (its surface
    /// consumer was not attached at admission time).
    pub from_steer: bool,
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
    /// Owning surface for user conversations: `telegram` or `webui`.
    pub channel: String,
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
            channel: row.channel.clone(),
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
        #[cfg_attr(
            not(test),
            expect(dead_code, reason = "attach tests read these fields")
        )]
        events: TurnEvents,
        #[cfg_attr(
            not(test),
            expect(dead_code, reason = "attach tests read these fields")
        )]
        running: bool,
        turn_id: String,
        receiver_count: usize,
    },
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
    pub origin: Option<ChannelRoute>,
    pub text: String,
    /// Set when the notice carries a durable result (one subagent run id):
    /// the daemon marks that run delivered only once the notice actually lands
    /// (successful notice turn completion or steer insertion into context), so
    /// a restart re-delivers runs whose notice never reached the model.
    pub delivery_id: Option<String>,
}

/// Outcome of consulting the per-session auto-recall cache for one user turn.
#[derive(Debug, Clone)]
pub enum MemoryRecallStep {
    /// A fresh search is due; call `finish_memory_recall` afterwards.
    Query,
    /// Reuse the cached report (which may be `None` when nothing was recalled).
    Reuse(Option<crate::memory_bank::RecallReport>),
}

#[derive(Default)]
pub(super) struct MemoryRecallCache {
    pub(super) primed: bool,
    pub(super) generation: u64,
    pub(super) turns_since_refresh: u32,
    pub(super) report: Option<crate::memory_bank::RecallReport>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SessionActivity {
    Idle,
    Running,
    Compacting,
    Deleted,
}

pub(super) struct SessionState {
    pub(super) activity: SessionActivity,
    pub(super) queue: VecDeque<QueuedPrompt>,
    pub(super) steers: VecDeque<SteerItem>,
    pub(super) paused: bool,
    /// Set while `AppState::delete_session` is stopping children and removing
    /// the row, so new turns (especially background notices) cannot start and
    /// make the delete fail as busy. Cleared when deletion aborts or completes.
    pub(super) deleting: bool,
}

#[derive(Clone)]
pub(super) struct CurrentTurn {
    pub(super) turn_id: String,
    pub(super) admission_id: Option<String>,
    pub(super) events: TurnEvents,
    pub(super) cancel: CancellationToken,
}

impl CurrentTurn {
    pub(super) fn from_prompt(prompt: &QueuedPrompt) -> Self {
        Self {
            turn_id: prompt.turn_id.clone(),
            admission_id: Some(prompt.admission_id.clone()),
            events: prompt.events.clone(),
            cancel: prompt.cancel.clone(),
        }
    }
}

/// One clarify option. `label` is what every surface sends back as the
/// answer; `description` and `preview` (Markdown, may embed images) are
/// presentation hints that richer surfaces (WebUI) render.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ClarifyChoice {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

impl ClarifyChoice {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            description: None,
            preview: None,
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
    pub choices: Option<Vec<ClarifyChoice>>,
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
    pub(super) answer: Option<tokio::sync::oneshot::Sender<Vec<String>>>,
}

impl PendingClarify {
    #[expect(
        clippy::too_many_arguments,
        reason = "internal helper; a parameter struct would only rename the same values without a second call site to justify it"
    )]
    pub fn new(
        id: String,
        question: String,
        choices: Option<Vec<ClarifyChoice>>,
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

/// Serializable view of a pending question: enough to re-render it without
/// exposing the answer channel.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PendingClarifyInfo {
    pub id: String,
    pub question: String,
    pub choices: Option<Vec<ClarifyChoice>>,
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
    Started(Box<QueuedPrompt>),
    Queued,
}

/// One detached background review. The session owns the cancel/done tokens so
/// `/stop`, session deletion and daemon shutdown can reach the task without
/// touching its future.
#[derive(Clone)]
pub struct ReviewRun {
    pub(super) id: String,
    pub(super) cancel: CancellationToken,
    pub(super) done: CancellationToken,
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

/// How much of one file a read has covered.
///
/// `covered` holds 0-based half-open line ranges; a write is allowed only when
/// the union covers the whole file *and* the hash still matches, so paging
/// through 6000 lines authorizes the rewrite exactly like one big read did.
#[derive(Debug, Clone)]
pub(super) struct ReadState {
    pub(super) hash: u64,
    pub(super) covered: Vec<std::ops::Range<usize>>,
    pub(super) complete: bool,
}

pub struct Session {
    pub id: String,
    pub(super) system_prompt: Mutex<Arc<str>>,
    pub shell: tokio::sync::Mutex<ShellSession>,
    pub(super) info: Mutex<SessionInfo>,
    pub(super) messages: Mutex<Vec<Arc<MessageRow>>>,
    /// Parsed `tool_calls` per message id, populated on load and on write so a
    /// turn never re-parses the transcript (see `transcript::ToolCallCache`).
    pub(super) tool_calls: Mutex<crate::transcript::ToolCallCache>,
    pub(super) state: Mutex<SessionState>,
    pub(super) notices: Mutex<Vec<SessionNotice>>,
    pub(super) current_turn: Mutex<Option<CurrentTurn>>,
    /// Mirrors the notice-turn event stream so a late-joining consumer can
    /// render subagent result turns that started before it connected.
    pub(super) notice_events: TurnEvents,
    /// The one question a live turn may be blocked on (see `PendingClarify`).
    pub(super) pending_clarify: Mutex<Option<PendingClarify>>,
    /// True while an interactive client is attached to this session's turns.
    /// A turn snapshots it at start: only a viewer that renders and answers
    /// questions may leave the model waiting for one.
    pub(super) clarify_available: std::sync::atomic::AtomicBool,
    pub(super) review: Mutex<Option<ReviewRun>>,
    pub(super) last_review_summary: Mutex<Option<String>>,
    pub(super) read_files: Mutex<HashMap<PathBuf, ReadState>>,
    pub(super) compression_failures: Mutex<u32>,
    pub(super) compression_cooldown_until: Mutex<Option<DateTime<Utc>>>,
    pub(super) compression_ineffective: Mutex<u32>,
    pub(super) compression_verdict_pending: Mutex<bool>,
    pub(super) compression_last_error: Mutex<Option<String>>,
    pub(super) usage_anchor: Mutex<Option<crate::compression::UsageAnchor>>,
    pub(super) image_cache: Mutex<ImageCache>,
    pub(super) workspace: PathBuf,
    pub(super) toolsets: Option<Vec<String>>,
    /// `user`, `cron` or `ephemeral`; persisted with the row.
    pub(super) kind: String,
    /// Skill names the current system prompt was built from; `None` until the
    /// first skill tool call establishes it.
    pub(super) skills_baseline: Mutex<Option<std::collections::HashSet<String>>>,
    pub(super) turns_since_memory_review: std::sync::atomic::AtomicU32,
    pub(super) iters_since_skill_review: std::sync::atomic::AtomicU32,
    pub(super) review_counters_seeded: std::sync::atomic::AtomicBool,
    /// Auto-recall cache shared by turns of this session.
    pub(super) memory_recall: Mutex<MemoryRecallCache>,
}
