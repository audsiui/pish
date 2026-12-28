use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::reasoning::ReasoningLevel;
use crate::turn::ToolOutput;

pub const PROTOCOL_VERSION: u32 = 1;
/// Client capability: decode binary WebSocket frames carrying gzip-compressed JSON.
/// Such a frame starts with [`WS_BINARY_GZIP_TAG`] followed by gzip bytes.
pub const CAP_WS_GZIP: &str = "ws.gzip";
/// Client capability: `conversation.subscribe` may omit `snapshot` when the
/// supplied `sinceSeq` is valid and replay covers every missed event.
pub const CAP_WS_DELTA_SUBSCRIBE: &str = "ws.delta-subscribe";
/// Encoding tag byte at the start of a gzip-compressed JSON binary frame.
pub const WS_BINARY_GZIP_TAG: u8 = 0x01;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageInfo {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cached_tokens: u64,
    pub cost_usd: f64,
}

/// Aggregate token and estimated-cost ledger for one bucket. Token breakdowns
/// follow the append-only usage ledger; `estimated_cost_usd` is the historical
/// estimate computed at booking time with the pricing configured then. Later
/// pricing edits never rewrite this value and it is always reported as stored.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageTotalsInfo {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cached_tokens: u64,
    pub reasoning_tokens: u64,
    pub estimated_cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageBreakdownInfo {
    /// Session kind (`user`, `cron`, `subagent`, `ephemeral`) or model name.
    pub name: String,
    pub usage: UsageTotalsInfo,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeUsageSummary {
    pub totals: UsageTotalsInfo,
    /// Usage split by the session kind snapshotted with each ledger entry.
    /// Background review and compression calls accrue onto their owning
    /// session, so they are included in that kind rather than reported as a
    /// separate source.
    pub by_source: Vec<UsageBreakdownInfo>,
    /// Usage split by the model billed with each ledger entry (snapshotted at
    /// booking time). Switching a session's model later does not reattribute
    /// earlier usage. Sorted by total tokens descending, then model name.
    pub by_model: Vec<UsageBreakdownInfo>,
    /// True when at least one model currently has pricing configured. This
    /// only affects usage booked from now on, not historical estimates.
    pub pricing_configured: bool,
    /// True when the daemon's current default model has configured pricing.
    pub current_model_priced: bool,
    /// Models whose recorded historical usage includes tokens booked while no
    /// price was configured, sorted by name. Their estimated cost was recorded
    /// as zero and adding pricing later does not reprice it.
    pub unpriced_models: Vec<String>,
    /// Models with recorded usage that have no price entry in the current
    /// `pricing` configuration, sorted by name. New usage on them is estimated
    /// at zero; historical stored cost is unaffected.
    pub currently_unpriced_models: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    Image,
    File,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentPreviewKind {
    Image,
    Audio,
    Video,
    Text,
    Pdf,
    Docx,
    Spreadsheet,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentInfo {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
    pub kind: AttachmentKind,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Inline preview category; absent when the file should be downloaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_kind: Option<AttachmentPreviewKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Running,
    Ok,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum NoticeTone {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClarifyState {
    Pending,
    Settled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClarifyReason {
    Answered,
    Skipped,
    Cancelled,
    TimedOut,
}

impl ClarifyReason {
    pub fn parse(value: &str) -> Self {
        match value {
            "answered" => Self::Answered,
            "skipped" => Self::Skipped,
            "cancelled" => Self::Cancelled,
            _ => Self::TimedOut,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum AssistantPart {
    Reasoning {
        text: String,
        streaming: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<u64>,
    },
    Text {
        text: String,
    },
    Tool {
        call_id: String,
        name: String,
        status: ToolStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        arguments: String,
        index: u32,
        total: u32,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<AttachmentInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<ToolOutput>,
    },
    Notice {
        tone: NoticeTone,
        text: String,
    },
    Clarify {
        clarify_id: String,
        question: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        choices: Option<Vec<ClarifyChoiceInfo>>,
        multi_select: bool,
        index: u32,
        total: u32,
        state: ClarifyState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selected: Option<Vec<u32>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<ClarifyReason>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AssistantState {
    Streaming,
    Completed,
    Interrupted,
    Failed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, Default)]
pub enum UserRole {
    #[serde(rename = "user")]
    #[default]
    User,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, Default)]
pub enum AssistantRole {
    #[serde(rename = "assistant")]
    #[default]
    Assistant,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, Default)]
pub enum SystemRole {
    #[serde(rename = "system")]
    #[default]
    System,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UserMessage {
    pub id: String,
    pub role: UserRole,
    pub text: String,
    pub at: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum AssistantActivity {
    /// Waiting for the model to answer; `started_at_ms` anchors the elapsed
    /// timer shown by surfaces until text/reasoning/tool output arrives.
    Waiting { started_at_ms: u64 },
    /// A failed model request is backing off before the next attempt.
    Retrying {
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        reason: String,
        started_at_ms: u64,
    },
    /// Automatic context compaction is running before the next model request.
    Compacting {
        phase: String,
        before_tokens: u64,
        attempt: u32,
        max_attempts: u32,
        started_at_ms: u64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AssistantMessage {
    pub id: String,
    pub role: AssistantRole,
    pub parts: Vec<AssistantPart>,
    pub state: AssistantState,
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentInfo>,
    /// Ephemeral progress while the bubble is streaming; absent on persisted
    /// rows and cleared as soon as real output or a terminal state arrives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<AssistantActivity>,
    /// Persisted row ids merged into this assistant bubble (search jump target).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SystemMessage {
    pub id: String,
    pub role: SystemRole,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<NoticeTone>,
    pub at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ChatMessage {
    User(UserMessage),
    Assistant(AssistantMessage),
    System(SystemMessage),
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationMeta {
    pub id: String,
    pub title: String,
    pub model: String,
    pub created_at: String,
    pub updated_at: String,
    pub preview: String,
    pub running: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct QueueItem {
    pub id: String,
    pub text: String,
    pub created_at: String,
}

/// How a conversation.send prompt should be delivered when the turn is busy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "lowercase")]
pub enum SendDelivery {
    #[default]
    Queue,
    Steer,
}

/// One pending mid-turn correction that has not been inserted into history yet.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PendingSteer {
    pub id: String,
    pub text: String,
    /// `user` or a background notice kind (`notice` / `subagent_notice`).
    pub kind: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClarifyChoiceInfo {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PendingClarify {
    pub clarify_id: String,
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choices: Option<Vec<ClarifyChoiceInfo>>,
    pub multi_select: bool,
    pub index: u32,
    pub total: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TodoInfo {
    pub id: String,
    pub content: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSettings {
    pub reasoning: ReasoningLevel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContextUsageSource {
    /// Provider-reported prompt/completion counts, nothing appended since.
    Provider,
    /// Provider baseline plus rough estimates for rows appended since.
    ProviderDelta,
    /// Rough local estimate only, with no usable provider anchor yet.
    Estimated,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsageInfo {
    /// Tokens the next model request is expected to occupy in the context window.
    pub used_tokens: u64,
    /// Configured context window size.
    pub context_window: u64,
    /// Output tokens reserved from the window for the next response.
    pub reserved_output_tokens: u64,
    /// Prompt size that triggers automatic context compression.
    pub compression_threshold: u64,
    /// Rough composition estimates. They are informational and may differ from
    /// `used_tokens` because provider counts include chat-template overhead.
    pub system_prompt_tokens: u64,
    pub tool_tokens: u64,
    pub message_tokens: u64,
    pub message_count: u64,
    pub source: ContextUsageSource,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationDetail {
    pub meta: ConversationMeta,
    pub messages: Vec<ChatMessage>,
    pub queue: Vec<QueueItem>,
    #[serde(default)]
    pub steers: Vec<PendingSteer>,
    pub pending_clarify: Option<PendingClarify>,
    pub settings: ConversationSettings,
    pub context_usage: ContextUsageInfo,
    pub usage: UsageInfo,
    pub subagent_usage: UsageInfo,
    pub running: bool,
    pub paused: bool,
    #[serde(default)]
    pub todos: Vec<TodoInfo>,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_before_seq: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ConversationEvent {
    UserMessage {
        message: UserMessage,
    },
    AssistantStarted {
        message_id: String,
        turn_id: String,
    },
    ReasoningDelta {
        message_id: String,
        delta: String,
    },
    TextDelta {
        message_id: String,
        delta: String,
    },
    ToolStarted {
        message_id: String,
        call_id: String,
        name: String,
        arguments: String,
        index: u32,
        total: u32,
    },
    ToolCompleted {
        message_id: String,
        call_id: String,
        name: String,
        status: ToolStatus,
        duration_ms: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<AttachmentInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<ToolOutput>,
    },
    ClarifyRequested {
        message_id: String,
        clarify: PendingClarify,
    },
    ClarifySettled {
        clarify_id: String,
        reason: ClarifyReason,
        detail: Option<String>,
    },
    Usage {
        message_id: String,
        usage: UsageInfo,
    },
    /// The session's current context-window occupancy changed (new message,
    /// tool output, compaction, or provider usage anchor).
    ContextUsage {
        context_usage: ContextUsageInfo,
    },
    AttachmentAdded {
        message_id: String,
        attachment: AttachmentInfo,
    },
    SystemMessage {
        message: SystemMessage,
    },
    /// In-stream notice rendered inside the active assistant bubble (for
    /// example automatic compaction outcomes), so mid-turn notices keep their
    /// chronological position above subsequent tool calls and text.
    Notice {
        message_id: String,
        tone: NoticeTone,
        text: String,
    },
    /// Replace or clear the active assistant bubble's ephemeral progress
    /// indicator (`None` clears it, e.g. when compaction finishes).
    Activity {
        message_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        activity: Option<AssistantActivity>,
    },
    Completed {
        message_id: String,
    },
    Interrupted {
        message_id: String,
        reason: String,
    },
    Failed {
        message_id: String,
        error: String,
    },
    QueueUpdated {
        queue: Vec<QueueItem>,
    },
    SteerUpdated {
        steers: Vec<PendingSteer>,
    },
    TodoUpdated {
        todos: Vec<TodoInfo>,
    },
    ConversationUpdated {
        meta: ConversationMeta,
    },
    Snapshot {
        conversation: Box<ConversationDetail>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SequencedEvent {
    pub seq: u64,
    pub event: ConversationEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RequestFrameType {
    Req,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ResponseFrameType {
    Res,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum EventFrameType {
    Event,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RequestFrame {
    #[serde(rename = "type")]
    pub kind: RequestFrameType,
    pub id: String,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ResponseFrame {
    #[serde(rename = "type")]
    pub kind: ResponseFrameType,
    pub id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<GatewayError>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct EventFrame {
    #[serde(rename = "type")]
    pub kind: EventFrameType,
    pub event: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GatewayError {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClientInfo {
    pub id: String,
    pub version: String,
    pub platform: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConnectParams {
    pub min_protocol: u32,
    pub max_protocol: u32,
    pub client: ClientInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caps: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum HelloOkType {
    #[serde(rename = "hello-ok")]
    HelloOk,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ServerInfo {
    pub version: String,
    pub conn_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GatewayFeatures {
    pub methods: Vec<String>,
    pub events: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HelloSnapshot {
    pub conversations: Vec<ConversationMeta>,
    pub skills: Vec<SkillInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HelloAuth {
    pub method: String,
    pub role: String,
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GatewayPolicy {
    pub max_payload: u64,
    pub tick_interval_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HelloOk {
    #[serde(rename = "type")]
    pub kind: HelloOkType,
    pub protocol: u32,
    pub server: ServerInfo,
    pub features: GatewayFeatures,
    pub snapshot: HelloSnapshot,
    pub auth: HelloAuth,
    pub policy: GatewayPolicy,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationsListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationsListResult {
    pub conversations: Vec<ConversationMeta>,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationsCreateResult {
    pub conversation: ConversationMeta,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationIdParams {
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationsRenameParams {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationsRenameResult {
    pub conversation: ConversationMeta,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OkResult {
    pub ok: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationGetResult {
    pub conversation: ConversationDetail,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSubscribeParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_seq: Option<u64>,
    /// Hub epoch the client's cached cursor belongs to. A mismatch forces a
    /// full snapshot because event seqs restart from 0 on daemon restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSubscribeResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<ConversationDetail>,
    pub latest_seq: u64,
    pub replay: Vec<SequencedEvent>,
    pub replay_gap: bool,
    /// Current daemon-run epoch; clients must send it back on delta subscribes.
    pub epoch: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSendParams {
    pub id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachment_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<SendDelivery>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSendResult {
    pub queued: bool,
    #[serde(default)]
    pub steered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<usize>,
    pub admission_id: String,
    pub turn_id: String,
    pub paused: bool,
}

/// Rewind the active transcript to just before a user message, returning its
/// editable payload. `user_offset` counts rewindable user turns back from the
/// newest (0 = newest) and lets live clients target messages whose bubble still
/// carries a temporary id; `message_id` addresses a persisted row directly.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationRewindParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_offset: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationRewindResult {
    pub editor_text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub editor_attachments: Vec<AttachmentInfo>,
    pub archived_messages: u32,
}

/// Rewind the selected user turn and immediately resubmit the same text and
/// attachments as a fresh turn.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationRetryParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationInterruptResult {
    pub ok: bool,
    /// Stable machine-readable status for recoverable no-op results
    /// (`starting`, `not_running`). Absent on success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationClarifyAnswerParams {
    pub id: String,
    pub clarify_id: String,
    pub values: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationModelSetParams {
    pub id: String,
    pub model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationModelSetResult {
    pub conversation: ConversationMeta,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationReasoningSetParams {
    pub id: String,
    pub reasoning: ReasoningLevel,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationReasoningSetResult {
    pub settings: ConversationSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationCompactResult {
    pub ok: bool,
    pub turn_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct QueueRemoveParams {
    pub id: String,
    pub item_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SteerRemoveParams {
    pub id: String,
    pub item_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillsListResult {
    pub skills: Vec<SkillInfo>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillUsageInfo {
    pub view_count: u64,
    pub use_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
}

/// One skill directory as shown in the settings catalog, including skills
/// that the current platform or toolset rules filter out of chats.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillCatalogEntry {
    /// Unique directory-relative key (`category/dir-name` or `dir-name`).
    pub key: String,
    pub name: String,
    pub dir_name: String,
    pub description: String,
    pub category: String,
    pub path: String,
    pub platforms: Vec<String>,
    pub requires_toolsets: Vec<String>,
    pub fallback_for_toolsets: Vec<String>,
    pub requires_tools: Vec<String>,
    pub fallback_for_tools: Vec<String>,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
    pub auto_load: bool,
    pub usage: SkillUsageInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillCatalogResult {
    pub skills: Vec<SkillCatalogEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillFileInfo {
    pub path: String,
    pub group: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillDetail {
    pub key: String,
    pub name: String,
    pub dir_name: String,
    pub description: String,
    pub category: String,
    pub path: String,
    pub platforms: Vec<String>,
    pub requires_toolsets: Vec<String>,
    pub fallback_for_toolsets: Vec<String>,
    pub requires_tools: Vec<String>,
    pub fallback_for_tools: Vec<String>,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
    pub auto_load: bool,
    pub usage: SkillUsageInfo,
    pub content: String,
    pub chars: u32,
    pub files: Vec<SkillFileInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillGetParams {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillFileParams {
    pub name: String,
    pub file_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillFileContent {
    pub file_path: String,
    pub content: String,
    pub bytes: u64,
    pub binary: bool,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillSaveParams {
    pub name: String,
    #[serde(default)]
    pub file_path: Option<String>,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillCreateParams {
    pub name: String,
    #[serde(default)]
    pub category: Option<String>,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillDeleteParams {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModelsListResult {
    pub models: Vec<String>,
    pub default: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationDiscardResult {
    pub ok: bool,
    pub resolved: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationHistoryParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationHistoryResult {
    pub messages: Vec<ChatMessage>,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_before_seq: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationsSearchParams {
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub session_id: String,
    pub conversation_title: String,
    pub message_id: String,
    pub role: String,
    pub snippet: String,
    pub seq: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationsSearchResult {
    pub hits: Vec<SearchHit>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CronJobInfo {
    pub id: String,
    pub name: String,
    pub state: String,
    pub running: bool,
    pub schedule: String,
    pub prompt_preview: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(default)]
    pub no_agent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    pub origin_channel: String,
    pub deliver: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CronListResult {
    pub jobs: Vec<CronJobInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CronJobActionParams {
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NotificationInfo {
    pub id: String,
    pub channel: String,
    pub target: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_job_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_run_id: Option<String>,
    pub read: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NotificationCreatedPayload {
    pub notification: NotificationInfo,
    pub unread_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NotificationsListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread_only: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NotificationsListResult {
    pub notifications: Vec<NotificationInfo>,
    pub unread_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NotificationMarkReadParams {
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CronRunInfo {
    pub id: String,
    pub job_id: String,
    pub job_name: String,
    pub status: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_instant: Option<String>,
    pub claimed_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Bounded preview of the run's returned text for run lists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_preview: Option<String>,
    /// True when the run's session has been pruned; the transcript is gone.
    #[serde(default)]
    pub session_cleared: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CronRunsListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CronRunsListResult {
    pub runs: Vec<CronRunInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CronRunGetParams {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CronRunDetailResult {
    pub run: CronRunInfo,
    pub messages: Vec<ChatMessage>,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_before_seq: Option<i64>,
    /// Full text the run returned; available even after the session is pruned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubagentsListParams {
    pub conversation_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubagentRetryInfo {
    pub attempt: u32,
    pub max_attempts: u32,
    pub delay_ms: u64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubagentLiveInfo {
    pub running_seconds: u64,
    pub tool_count: u32,
    pub last_tool: String,
    pub last_tool_preview: String,
    pub last_text: String,
    pub requests: u32,
    pub iteration: u32,
    pub max_iterations: u32,
    pub context_tokens: u64,
    pub model: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cached_tokens: u64,
    pub estimated_cost_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<SubagentRetryInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubagentResultInfo {
    pub status: String,
    pub exit_reason: String,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub api_calls: u32,
    pub duration_seconds: f64,
    pub model: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cached_tokens: u64,
    pub cost_usd: f64,
    pub summary_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_full_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_full_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missed_steer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missed_steer_full_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubagentInfo {
    pub subagent_id: String,
    pub delegation_id: String,
    pub parent_session_id: String,
    pub child_session_id: String,
    pub task_index: u32,
    pub goal: String,
    pub status: String,
    pub delegation_status: String,
    pub created_at: String,
    pub updated_at: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<SubagentLiveInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<SubagentResultInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubagentsListResult {
    pub subagents: Vec<SubagentInfo>,
    pub running_count: u32,
    pub total_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubagentGetParams {
    pub conversation_id: String,
    pub subagent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubagentDetailResult {
    pub subagent: SubagentInfo,
    pub messages: Vec<ChatMessage>,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_before_seq: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundProcessInfo {
    pub id: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub started_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProcessesListParams {
    pub conversation_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProcessesListResult {
    pub processes: Vec<BackgroundProcessInfo>,
    pub running_count: u32,
    pub total_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProcessLogParams {
    pub conversation_id: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProcessLogResult {
    pub process: BackgroundProcessInfo,
    pub output: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProcessActionParams {
    pub conversation_id: String,
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProcessWriteParams {
    pub conversation_id: String,
    pub id: String,
    pub data: String,
    pub submit: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProcessEntryResult {
    pub process: BackgroundProcessInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SettingsFieldKind {
    Text,
    Textarea,
    Secret,
    Bool,
    Int,
    Float,
    List,
    Select,
    Pricing,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPricingEntry {
    pub model: String,
    pub input_per_million: String,
    pub output_per_million: String,
    pub cached_input_per_million: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SettingsGroup {
    pub id: String,
    pub title: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SettingsField {
    pub key: String,
    pub group: String,
    pub label: String,
    pub description: String,
    pub kind: SettingsFieldKind,
    pub value: String,
    /// Value of the same field in a fresh `Config::default()`, when meaningful.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// Whether `null` is a valid value (empty input clears an optional field).
    pub nullable: bool,
    pub secret: bool,
    /// For secret fields: whether the stored config currently has a value.
    pub configured: bool,
    /// Environment variables that override this field at load time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_vars: Vec<String>,
    /// Whether any of `env_vars` is currently set in the daemon environment.
    pub env_overridden: bool,
    /// Editable rows for `pricing` fields; empty for scalar fields.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<SettingsPricingEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    pub restart_required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SettingsSnapshot {
    pub groups: Vec<SettingsGroup>,
    pub fields: Vec<SettingsField>,
    pub config_path: String,
    pub restart_required: bool,
    /// Dot paths present in config.json that this version's `Config` no longer
    /// knows; `settings.prune` removes them.
    pub unused_keys: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SettingsUpdateParams {
    /// Map of dot-path field key to typed JSON value.
    pub changes: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MemoryFileInfo {
    pub target: String,
    pub filename: String,
    pub path: String,
    pub entries: Vec<String>,
    pub chars: u32,
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MemoryEntryInfo {
    pub name: String,
    pub description: String,
    pub bytes: u64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MemorySnapshot {
    pub memory: MemoryFileInfo,
    pub user: MemoryFileInfo,
    pub entries: Vec<MemoryEntryInfo>,
    pub db_path: String,
    pub embedding_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MemorySaveParams {
    pub target: String,
    pub entries: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MemoryEntryGetParams {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MemoryEntryDetail {
    pub name: String,
    pub description: String,
    pub content: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MemoryEntrySaveParams {
    pub name: String,
    pub description: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MemoryEntryDeleteParams {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PresetInfo {
    pub name: String,
    pub message_count: u32,
    pub chars: u32,
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PresetsListResult {
    pub presets: Vec<PresetInfo>,
    pub active: String,
    pub restart_required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PresetGetParams {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PresetMessageInfo {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PresetDetail {
    pub name: String,
    pub messages: Vec<PresetMessageInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PresetSaveParams {
    pub name: String,
    pub messages: Vec<PresetMessageInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PresetDeleteParams {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PresetActivateParams {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatusInfo {
    pub available: bool,
    pub current_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ServiceStatusInfo {
    pub installed: bool,
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeStatus {
    pub version: String,
    pub pid: u32,
    pub home: String,
    pub workspace: String,
    pub config_path: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    pub telegram_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telegram_allowed_user: Option<u64>,
    pub telegram_state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telegram_error: Option<String>,
    pub sessions: i64,
    pub usage: UsageInfo,
    /// Global usage ledger with per-source and per-model breakdowns plus
    /// pricing coverage metadata. Totals persist across session deletion and
    /// cron retention pruning. Missing for older daemon payloads.
    #[serde(default)]
    pub usage_summary: RuntimeUsageSummary,
    pub update: UpdateStatusInfo,
    pub service: ServiceStatusInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_file: Option<String>,
    pub restart_required: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeLogsParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeLogsResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub content: String,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeActionParams {
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeRestartResult {
    pub started: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeUpdateResult {
    pub started: bool,
    pub message: String,
    pub update: UpdateStatusInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeUpdateCheckResult {
    pub update: UpdateStatusInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationEventPayload {
    pub conversation_id: String,
    pub seq: u64,
    pub event: ConversationEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationUpsertPayload {
    pub conversation: ConversationMeta,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationRemovedPayload {
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TickPayload {
    pub ts: i64,
}

/// Root type used only to generate the JSON Schema / TypeScript contract.
#[derive(JsonSchema)]
#[allow(dead_code)]
pub struct ProtocolExport {
    pub request: RequestFrame,
    pub response: ResponseFrame,
    pub event: EventFrame,
    pub error: GatewayError,
    pub connect: ConnectParams,
    pub hello: HelloOk,
    pub conversation_meta: ConversationMeta,
    pub conversation_detail: ConversationDetail,
    pub conversation_event: ConversationEvent,
    pub chat_message: ChatMessage,
    pub assistant_part: AssistantPart,
    pub settings: ConversationSettings,
    pub usage: UsageInfo,
    pub context_usage_info: ContextUsageInfo,
    pub skills_list: SkillsListResult,
    pub skill_usage_info: SkillUsageInfo,
    pub skill_catalog_entry: SkillCatalogEntry,
    pub skill_catalog_result: SkillCatalogResult,
    pub skill_file_info: SkillFileInfo,
    pub skill_detail: SkillDetail,
    pub skill_get_params: SkillGetParams,
    pub skill_file_params: SkillFileParams,
    pub skill_file_content: SkillFileContent,
    pub skill_save_params: SkillSaveParams,
    pub skill_create_params: SkillCreateParams,
    pub skill_delete_params: SkillDeleteParams,
    pub conversations_list_params: ConversationsListParams,
    pub conversations_list: ConversationsListResult,
    pub conversations_create: ConversationsCreateResult,
    pub conversations_rename: ConversationsRenameParams,
    pub conversations_rename_result: ConversationsRenameResult,
    pub conversation_get_result: ConversationGetResult,
    pub conversation_id: ConversationIdParams,
    pub conversation_subscribe: ConversationSubscribeParams,
    pub conversation_subscribe_result: ConversationSubscribeResult,
    pub conversation_send: ConversationSendParams,
    pub conversation_send_result: ConversationSendResult,
    pub conversation_rewind: ConversationRewindParams,
    pub conversation_rewind_result: ConversationRewindResult,
    pub conversation_retry: ConversationRetryParams,
    pub conversation_interrupt: ConversationInterruptResult,
    pub clarify_answer: ConversationClarifyAnswerParams,
    pub model_set: ConversationModelSetParams,
    pub model_set_result: ConversationModelSetResult,
    pub reasoning_set: ConversationReasoningSetParams,
    pub reasoning_set_result: ConversationReasoningSetResult,
    pub compact_result: ConversationCompactResult,
    pub queue_remove: QueueRemoveParams,
    pub steer_remove: SteerRemoveParams,
    pub pending_steer: PendingSteer,
    pub send_delivery: SendDelivery,
    pub attachment_info: AttachmentInfo,
    pub models_list: ModelsListResult,
    pub conversation_discard: ConversationDiscardResult,
    pub conversation_history: ConversationHistoryParams,
    pub conversation_history_result: ConversationHistoryResult,
    pub conversations_search: ConversationsSearchParams,
    pub conversations_search_result: ConversationsSearchResult,
    pub search_hit: SearchHit,
    pub cron_job_info: CronJobInfo,
    pub cron_list: CronListResult,
    pub cron_action: CronJobActionParams,
    pub notification_info: NotificationInfo,
    pub notification_created_payload: NotificationCreatedPayload,
    pub notifications_list_params: NotificationsListParams,
    pub notifications_list_result: NotificationsListResult,
    pub notification_mark_read_params: NotificationMarkReadParams,
    pub cron_run_info: CronRunInfo,
    pub cron_runs_list_params: CronRunsListParams,
    pub cron_runs_list_result: CronRunsListResult,
    pub cron_run_get_params: CronRunGetParams,
    pub cron_run_detail_result: CronRunDetailResult,
    pub subagent_info: SubagentInfo,
    pub subagent_live_info: SubagentLiveInfo,
    pub subagent_result_info: SubagentResultInfo,
    pub subagent_retry_info: SubagentRetryInfo,
    pub subagents_list_params: SubagentsListParams,
    pub subagents_list_result: SubagentsListResult,
    pub subagent_get_params: SubagentGetParams,
    pub subagent_detail_result: SubagentDetailResult,
    pub clarify_choice_info: ClarifyChoiceInfo,
    pub todo_info: TodoInfo,
    pub settings_group: SettingsGroup,
    pub settings_pricing_entry: SettingsPricingEntry,
    pub settings_field: SettingsField,
    pub settings_snapshot: SettingsSnapshot,
    pub settings_update: SettingsUpdateParams,
    pub memory_file_info: MemoryFileInfo,
    pub memory_entry_info: MemoryEntryInfo,
    pub memory_snapshot: MemorySnapshot,
    pub memory_save_params: MemorySaveParams,
    pub memory_entry_get_params: MemoryEntryGetParams,
    pub memory_entry_detail: MemoryEntryDetail,
    pub memory_entry_save_params: MemoryEntrySaveParams,
    pub memory_entry_delete_params: MemoryEntryDeleteParams,
    pub preset_info: PresetInfo,
    pub presets_list_result: PresetsListResult,
    pub preset_get_params: PresetGetParams,
    pub preset_message_info: PresetMessageInfo,
    pub preset_detail: PresetDetail,
    pub preset_save_params: PresetSaveParams,
    pub preset_delete_params: PresetDeleteParams,
    pub preset_activate_params: PresetActivateParams,
    pub update_status: UpdateStatusInfo,
    pub service_status: ServiceStatusInfo,
    pub runtime_status: RuntimeStatus,
    pub runtime_logs_params: RuntimeLogsParams,
    pub runtime_logs_result: RuntimeLogsResult,
    pub runtime_action: RuntimeActionParams,
    pub runtime_restart_result: RuntimeRestartResult,
    pub runtime_update_result: RuntimeUpdateResult,
    pub runtime_update_check_result: RuntimeUpdateCheckResult,
    pub background_process_info: BackgroundProcessInfo,
    pub processes_list_params: ProcessesListParams,
    pub processes_list_result: ProcessesListResult,
    pub process_log_params: ProcessLogParams,
    pub process_log_result: ProcessLogResult,
    pub process_action_params: ProcessActionParams,
    pub process_write_params: ProcessWriteParams,
    pub process_entry_result: ProcessEntryResult,
    pub ok: OkResult,
    pub sequenced_event: SequencedEvent,
    pub event_payload: ConversationEventPayload,
    pub upsert_payload: ConversationUpsertPayload,
    pub removed_payload: ConversationRemovedPayload,
    pub tick_payload: TickPayload,
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "developer helper: regenerate webui/protocol.schema.json"]
    fn export_protocol_schema() {
        let schema = schemars::schema_for!(super::ProtocolExport);
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("webui/protocol.schema.json");
        std::fs::write(&path, serde_json::to_string_pretty(&schema).unwrap()).unwrap();
        eprintln!("wrote {}", path.display());
    }
}
