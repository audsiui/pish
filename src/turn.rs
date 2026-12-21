use crate::attachments::{StoredFile, StoredImage};
use crate::channel::ChannelRoute;
use crate::usage::TokenUsage;

/// Every subscriber shares one broadcast sender so a turn can be re-attached
/// after a reconnect or a daemon restart.
pub type TurnEvents = tokio::sync::broadcast::Sender<TurnEvent>;
pub const TURN_EVENT_BUFFER: usize = 1024;

pub fn turn_events() -> (TurnEvents, tokio::sync::broadcast::Receiver<TurnEvent>) {
    tokio::sync::broadcast::channel(TURN_EVENT_BUFFER)
}

#[derive(Debug, Clone)]
pub struct ImageData {
    pub mime: String,
    pub data: Vec<u8>,
}

/// Bounded tool result excerpt carried by WebUI snapshots and live events.
/// Full outputs remain in the transcript; this keeps payloads predictable.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub struct ToolOutput {
    pub text: String,
    pub truncated: bool,
    pub total_chars: u64,
}

pub const TOOL_OUTPUT_MAX_CHARS: usize = 4000;

/// Normalizes line endings and control characters, then keeps the leading
/// [`TOOL_OUTPUT_MAX_CHARS`] characters for display. Returns `None` when the
/// result has no visible text.
pub fn tool_output_preview(content: &str) -> Option<ToolOutput> {
    if content.trim().is_empty() {
        return None;
    }
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    let total_chars = normalized.chars().count() as u64;
    let mut text = String::new();
    let mut truncated = false;
    for (index, ch) in normalized.chars().enumerate() {
        if index >= TOOL_OUTPUT_MAX_CHARS {
            truncated = true;
            break;
        }
        if ch == '\n' || ch == '\t' {
            text.push(ch);
        } else if ch.is_control() {
            text.push(' ');
        } else {
            text.push(ch);
        }
    }
    if text.trim().is_empty() {
        return None;
    }
    Some(ToolOutput {
        text,
        truncated,
        total_chars,
    })
}

#[derive(Debug, Clone)]
pub struct TurnInput {
    pub text: String,
    pub images: Vec<ImageData>,
    /// User-uploaded files/images shown in chat and (for files) exposed to tools.
    pub attachments: Vec<StoredFile>,
    /// Background notice prompt: persisted for the model but not shown as a user bubble.
    pub background: bool,
    pub origin: Option<ChannelRoute>,
    /// The Telegram message that triggered this turn, so media the agent sends
    /// mid-turn can answer it instead of starting its own thread.
    pub origin_message_id: Option<i32>,
    /// The submitting surface renders `ClarifyRequested` and answers it.
    /// Delivery-only consumers (e.g. restarted queue delivery) leave
    /// this false so `clarify` reports unavailable at once instead of waiting
    /// out its timeout for an answer nobody will give.
    pub clarify: bool,
}

impl TurnInput {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            images: Vec::new(),
            attachments: Vec::new(),
            background: false,
            origin: None,
            origin_message_id: None,
            clarify: false,
        }
    }
}

/// One message inserted into history by a mid-turn correction or background
/// notice. Surfaces use this to keep the live view in sync with the transcript.
#[derive(Debug, Clone)]
pub struct SteeredMessage {
    pub id: String,
    /// True for a background notice/progress result, false for a user correction.
    pub notice: bool,
    /// Stored transcript content (includes the steering instruction prefix for
    /// user corrections).
    pub text: String,
}

#[allow(dead_code)] // Shared vocabulary: Telegram, subagents and tests each read a subset.
#[derive(Debug, Clone)]
pub enum TurnEvent {
    Started {
        turn_id: String,
        admission_id: Option<String>,
    },
    /// Automatic recall selected these memory-bank entries for this turn.
    MemoryRecalled {
        turn_id: String,
        entries: Vec<crate::memory_bank::RecallEntry>,
    },
    Step {
        turn_id: String,
        iteration: u32,
        max_iterations: u32,
    },
    /// The turn is about to dispatch a model request and wait for its first
    /// chunk. Surfaces show an elapsed wait indicator until output arrives.
    ModelWaiting {
        turn_id: String,
    },
    Text {
        turn_id: String,
        text: String,
    },
    Reasoning {
        turn_id: String,
        text: String,
    },
    ToolStarted {
        turn_id: String,
        call_id: String,
        name: String,
        arguments: String,
        index: usize,
        total: usize,
    },
    ToolCompleted {
        turn_id: String,
        call_id: String,
        name: String,
        status: String,
        duration_ms: u64,
        preview: String,
        output: Option<ToolOutput>,
        image: Option<StoredImage>,
    },
    /// The agent is blocked on a user answer. Surfaces render this as a
    /// picker; `index`/`total` say how many questions the call has.
    ClarifyRequested {
        session_id: String,
        clarify_id: String,
        question: String,
        choices: Option<Vec<crate::session::ClarifyChoice>>,
        multi_select: bool,
        index: usize,
        total: usize,
        chat_id: Option<i64>,
    },
    /// The question ended for a reason other than a surface answering it:
    /// `timed_out`, `cancelled` or `unavailable`. `answered`/`skipped` are
    /// sent too, so a second viewer can retire its copy.
    ClarifySettled {
        clarify_id: String,
        reason: String,
        /// Human-readable answer summary for the card ("A, B"); None for
        /// skipped, timed out or cancelled.
        detail: Option<String>,
    },
    Retrying {
        turn_id: String,
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        reason: String,
    },
    /// Queued corrections/notices were inserted into history at a safe step
    /// boundary.
    Steered {
        turn_id: String,
        messages: Vec<SteeredMessage>,
    },
    Compaction {
        turn_id: String,
        phase: String,
        status: String,
        before_tokens: u64,
        after_tokens: u64,
        attempt: u32,
        max_attempts: u32,
        error: Option<String>,
    },
    Usage {
        turn_id: String,
        usage: TokenUsage,
        estimated_cost_usd: f64,
    },
    /// A tool (for example `send_file`) produced a downloadable attachment.
    FileSent {
        turn_id: String,
        file: StoredFile,
    },
    Completed {
        turn_id: String,
        message_id: String,
        exit_reason: String,
        usage: TokenUsage,
        estimated_cost_usd: f64,
    },
    Interrupted {
        turn_id: String,
        reason: String,
    },
    Failed {
        turn_id: String,
        error: String,
        exit_reason: String,
    },
}
