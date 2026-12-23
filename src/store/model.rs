use chrono::SecondsFormat;
use chrono::Utc;
use sqlx::FromRow;
use sqlx::SqlitePool;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionListScope {
    HideCron,
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the production picker hides cron; tests use this variant"
        )
    )]
    IncludeCron,
}

#[derive(Debug, Clone, FromRow, serde::Serialize)]
pub struct SessionRow {
    pub id: String,
    pub title: String,
    pub model: String,
    pub system_prompt: String,
    /// `user`, `cron` or `ephemeral`; see `migrations/0017_session_kind.sql`.
    pub kind: String,
    /// Owning surface for user conversations: `telegram` or `webui`.
    pub channel: String,
    pub created_at: String,
    pub updated_at: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub total_tokens: i64,
    pub active_turn: Option<String>,
    pub interrupted_at: Option<String>,
    pub cached_tokens: i64,
    pub reasoning_tokens: i64,
    pub estimated_cost_usd: f64,
    pub last_exit_reason: Option<String>,
    pub last_error: Option<String>,
    pub queue_paused: i64,
    pub compression_failures: i64,
    pub compression_cooldown_until: Option<String>,
    pub compression_ineffective: i64,
    pub compression_verdict_pending: i64,
    pub compression_last_error: Option<String>,
    pub reasoning_effort: Option<String>,
    /// Provider-reported prompt size anchored at a known history position.
    pub usage_anchor_json: Option<String>,
    /// Newest active message sequence, so a caller can record a replay baseline
    /// without fetching the last page of the transcript.
    pub last_seq: i64,
    pub cron_job_id: Option<String>,
    pub cron_run_id: Option<String>,
    /// Most recent background-review summary; `None` until a review wrote something.
    pub review_last_summary: Option<String>,
}

/// Lightweight row for the WebUI conversation picker. `preview` is a bounded
/// SQL slice of the latest visible user/assistant message, fetched in the same
/// query instead of one follow-up query per session.
#[derive(Debug, Clone, FromRow, serde::Serialize)]
pub struct ConversationSummaryRow {
    pub id: String,
    pub title: String,
    pub model: String,
    pub created_at: String,
    pub updated_at: String,
    pub active_turn: Option<String>,
    pub preview: String,
}

#[derive(Debug, Clone, FromRow, serde::Serialize)]
pub struct NotificationRow {
    pub id: String,
    pub channel: String,
    pub target: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub source_session_id: Option<String>,
    pub source_job_id: Option<String>,
    pub source_run_id: Option<String>,
    pub files_json: Option<String>,
    pub read_at: Option<String>,
    pub created_at: String,
}

/// Per-session runtime that must survive an eviction: the workspace it was
/// created with and the toolset it is restricted to.
///
/// Both columns are `NULL` for sessions that inherit the manager's workspace
/// and every tool. `toolsets_json = "[]"` is an explicit empty set, which is
/// not the same thing as `NULL`.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SessionRuntimeRow {
    pub workspace: Option<String>,
    pub toolsets_json: Option<String>,
}

#[derive(Debug, Clone, Default, FromRow, serde::Serialize, serde::Deserialize)]
pub struct MessageRow {
    pub id: String,
    pub session_id: String,
    pub role: String,
    pub content: String,
    pub tool_calls: Option<String>,
    pub tool_call_id: Option<String>,
    pub name: Option<String>,
    pub seq: i64,
    pub created_at: String,
    pub finish_reason: Option<String>,
    pub tool_status: Option<String>,
    pub tool_duration_ms: Option<i64>,
    pub attachments_json: Option<String>,
    /// Raw thinking-mode `reasoning_content` returned with this assistant turn.
    /// Replayed verbatim; DeepSeek/Kimi require the field on later requests.
    pub reasoning_content: Option<String>,
    /// Wire field `reasoning_content` arrived on (`reasoning_content`, `reasoning`
    /// or `all` for injected presets); replayed on the same field. `None` on
    /// pre-migration rows.
    pub reasoning_carrier: Option<String>,
    /// Rough token count of `role` + `content` + `tool_calls`, filled at write
    /// time so a budget never re-encodes the transcript. `None` on rows written
    /// before the column existed; the backfill fills those.
    pub rough_text_tokens: Option<i64>,
    /// Number of images in `attachments_json`, cached so token accounting never
    /// parses the JSON on the hot path.
    pub image_count: i64,
    /// True for synthetic preset history: sent to the model, hidden from chat UIs.
    pub is_preset: bool,
    /// Display/download metadata for user or assistant files (JSON array).
    pub files_json: Option<String>,
}

/// True for the synthetic user row inserted when `view_image` attaches an
/// image. Mirrors the SQL predicate in `messages::not_synthetic_image_row_sql`.
pub(crate) fn is_synthetic_image_row(row: &MessageRow) -> bool {
    row.role == "user"
        && (row.finish_reason.as_deref() == Some("view_image")
            || (row.finish_reason.is_none()
                && row.attachments_json.is_some()
                && row.content.starts_with("[image attached")))
}

/// Borrow a stored message whether the caller holds rows outright (tests,
/// Kani proofs) or `Arc<MessageRow>` (a session snapshot).
pub trait MessageRef {
    fn message(&self) -> &MessageRow;
}

impl MessageRow {
    /// Image count for replay planning: use the persisted column when it has
    /// been populated and fall back to parsing for legacy or hand-built rows.
    pub fn resolved_image_count(&self) -> usize {
        if self.image_count > 0 {
            self.image_count as usize
        } else {
            crate::attachments::count_images(self.attachments_json.as_deref())
        }
    }
}

impl MessageRef for MessageRow {
    fn message(&self) -> &MessageRow {
        self
    }
}

impl MessageRef for std::sync::Arc<MessageRow> {
    fn message(&self) -> &MessageRow {
        self
    }
}

#[derive(Debug, Clone, FromRow, serde::Serialize)]
pub struct SearchRow {
    pub session_id: String,
    pub title: String,
    pub message_id: String,
    pub role: String,
    /// First 4001 chars of the message content (enough to detect truncation).
    pub content: String,
    /// Full character length of the message content in the database.
    pub content_total_chars: i64,
    pub snippet: String,
    pub seq: i64,
    pub created_at: String,
}

/// Hit order: FTS relevance unless the caller asks for time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchSort {
    #[default]
    Relevance,
    Newest,
    Oldest,
}

/// Scope and paging for [`Store::search_messages`]. `Default` searches every
/// session by relevance from the first hit.
#[derive(Debug, Clone, Copy, Default)]
pub struct SearchOptions<'a> {
    /// Restrict hits to one session before the limit is applied.
    pub session_id: Option<&'a str>,
    /// Restrict hits to sessions owned by one channel before the limit is applied.
    pub channel: Option<&'a str>,
    pub sort: SearchSort,
    /// Hits to skip; a negative offset is zero.
    pub offset: i64,
}

/// One neighbouring message of a hit: content cut to 1_200 characters and
/// tool-call arguments to 200, with truncation flags so the caller knows what
/// was elided.
#[derive(Debug, Clone)]
pub struct MessagePreview {
    pub id: String,
    pub role: String,
    pub content: String,
    pub content_truncated: bool,
    /// Tool name for tool rows.
    pub name: Option<String>,
    /// Tool-call arguments JSON, cut to 200 characters.
    pub tool_calls: Option<String>,
    pub tool_calls_truncated: bool,
}

/// The messages immediately before and after one hit.
#[derive(Debug, Clone, Default)]
pub struct SearchNeighbors {
    pub before: Option<MessagePreview>,
    pub after: Option<MessagePreview>,
}

/// One queued Telegram delivery. The row is the ledger: a retry after a crash
/// must not send the same final answer twice.
#[derive(Debug, Clone, FromRow, serde::Serialize)]
pub struct TelegramOutboxRow {
    pub id: String,
    pub chat_id: i64,
    pub text: String,
    pub kind: String,
    pub status: String,
    pub attempts: i64,
    pub recovered: i64,
    pub next_attempt_at: String,
    pub last_error: Option<String>,
    pub telegram_message_id: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
    pub delivered_at: Option<String>,
}

#[derive(Debug, Clone, FromRow, serde::Serialize)]
pub struct TodoRow {
    pub id: String,
    pub session_id: String,
    pub content: String,
    pub status: String,
    pub parent: Option<String>,
    pub created_at: String,
}

pub struct NewTodo<'a> {
    pub id: Option<&'a str>,
    pub content: &'a str,
    pub status: &'a str,
    pub parent: Option<&'a str>,
}

pub struct NewMessage<'a> {
    pub role: &'a str,
    pub content: &'a str,
    pub tool_calls: Option<&'a str>,
    pub tool_call_id: Option<&'a str>,
    pub name: Option<&'a str>,
}

/// Extra bookkeeping persisted next to a message.
#[derive(Debug, Clone, Default)]
pub struct MessageMeta {
    pub finish_reason: Option<String>,
    pub tool_status: Option<String>,
    pub tool_duration_ms: Option<i64>,
    pub attachments_json: Option<String>,
    pub files_json: Option<String>,
    pub reasoning_content: Option<String>,
    pub reasoning_carrier: Option<crate::reasoning::ReasoningCarrier>,
    pub is_preset: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionStatus {
    Queued,
    Started,
    Completed,
    Failed,
    Interrupted,
    Cancelled,
    Unknown,
}

impl AdmissionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Started => "started",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
            Self::Cancelled => "cancelled",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, FromRow, serde::Serialize)]
pub struct AdmissionRow {
    pub id: String,
    pub session_id: String,
    pub submission_id: String,
    pub seq: i64,
    pub status: String,
    pub text: String,
    pub origin: Option<String>,
    pub kind: String,
    pub delivery: String,
    pub images_json: String,
    pub files_json: Option<String>,
    pub turn_id: Option<String>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub error: Option<String>,
    pub exit_reason: Option<String>,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub reasoning_tokens: i64,
    pub estimated_cost_usd: f64,
}

pub struct SubmitAdmission<'a> {
    pub id: &'a str,
    pub session_id: &'a str,
    pub submission_id: &'a str,
    pub text: &'a str,
    pub origin: Option<&'a str>,
    pub kind: &'a str,
    pub delivery: &'a str,
    pub images_json: &'a str,
    pub files_json: Option<&'a str>,
}

#[derive(Debug, Clone)]
pub struct SessionLease {
    pub session_id: String,
    pub holder: String,
    pub generation: i64,
    pub expires_at: String,
}

#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub struct UsageTotals {
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub total_tokens: i64,
    pub cached_tokens: i64,
    pub reasoning_tokens: i64,
    pub estimated_cost_usd: f64,
}

#[derive(Debug, Default)]
pub struct RecoveryReport {
    pub paused_sessions: Vec<String>,
    pub queued: Vec<AdmissionRow>,
}

pub(crate) const RECOVERY_NOTICE: &str = "[pish 通知] 上一回合因程序重启或中断没有正常结束，结果可能不完整。未完成的工具调用会标记为结果未知。请检查当前状态后重新发送；也可重试上一轮（/retry 或 WebUI 横幅“重试上一轮”），或丢弃未知回合继续（/discard 或 WebUI 横幅“丢弃未知回合”）。";

pub(crate) fn lease_expiry(ttl: Duration) -> String {
    let millis = ttl.as_millis().min(i64::MAX as u128) as i64;
    (Utc::now() + chrono::Duration::milliseconds(millis))
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub(crate) fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[derive(Clone)]
pub struct Store {
    pub(super) pool: SqlitePool,
}

/// `(id, role, content, tool_calls, attachments_json)` for the token backfill.
pub(super) type BackfillRow = (String, String, String, Option<String>, Option<String>);
