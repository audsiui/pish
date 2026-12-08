use base64::Engine;
use futures::StreamExt;
use openai_dive::v1::api::Client;
use openai_dive::v1::error::APIError;
use openai_dive::v1::resources::chat::{
    ChatCompletionParametersBuilder, ChatCompletionStreamOptions, ChatCompletionTool, ChatMessage,
    ChatMessageContent, ChatMessageContentPart, ChatMessageImageContentPart,
    ChatMessageTextContentPart, DeltaChatMessage, DeltaToolCall, Function as DiveFunction,
    ImageUrlType, ToolCall as DiveToolCall,
};
use openai_dive::v1::resources::shared::{
    FinishReason as DiveFinishReason, ReasoningEffort, Usage,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::config::Config;
use crate::reasoning::ReasoningCarrier;
use crate::turn::ImageData;
use crate::usage::TokenUsage;

const STREAM_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(180);

/// Why a stream stopped. Mirrors the OpenAI wire values plus a catch-all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinishReason {
    Stop,
    Length,
    ToolCalls,
    ContentFilter,
    Other(String),
}

impl FinishReason {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Stop => "stop",
            Self::Length => "length",
            Self::ToolCalls => "tool_calls",
            Self::ContentFilter => "content_filter",
            Self::Other(value) => value,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatErrorKind {
    Interrupted,
    Timeout,
    Transport,
    Api,
    Stream,
    Unknown,
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ChatError {
    pub kind: ChatErrorKind,
    pub message: String,
    pub status: Option<u16>,
    /// True once visible text or tool-call fragments reached the turn. Retrying
    /// after that would duplicate output, so the retry policy refuses.
    pub emitted: bool,
    /// Usage reported before the request ended. A cancelled or timed-out stream
    /// may have consumed tokens without producing an `AssistantTurn`.
    pub usage: Option<TokenUsage>,
}

impl ChatError {
    pub fn interrupted() -> Self {
        Self {
            kind: ChatErrorKind::Interrupted,
            message: "对话已中断".to_string(),
            status: None,
            emitted: false,
            usage: None,
        }
    }

    #[allow(dead_code)] // Contract helper; the turn policy matches kinds explicitly.
    pub fn is_retryable(&self) -> bool {
        match self.kind {
            ChatErrorKind::Interrupted => false,
            ChatErrorKind::Timeout | ChatErrorKind::Transport | ChatErrorKind::Stream => true,
            ChatErrorKind::Api => self.status.map(is_retryable_status).unwrap_or(false),
            ChatErrorKind::Unknown => false,
        }
    }
}

/// Map openai_dive's error enum onto the transport-neutral policy the turn loop
/// has always used. The variants carry no status code except `UnknownError`, so
/// the status is reconstructed from the variant; `ServerError` is reserved by
/// the crate for reqwest transport failures, not HTTP 5xx.
fn chat_error(err: APIError, emitted: bool) -> ChatError {
    match err {
        APIError::AuthenticationError(body) => api_error(401, body, emitted),
        APIError::BadRequestError(body) => api_error(400, body, emitted),
        APIError::PermissionError(body) => api_error(403, body, emitted),
        APIError::NotFoundError(body) => api_error(404, body, emitted),
        APIError::GoneError(body) => api_error(410, body, emitted),
        APIError::RateLimitError(body) => api_error(429, body, emitted),
        APIError::InvalidRequestError(body) => api_error(400, body, emitted),
        APIError::UnknownError(status, body) => {
            if status >= 100 {
                api_error(status, body, emitted)
            } else {
                ChatError {
                    kind: ChatErrorKind::Unknown,
                    message: api_body(&body),
                    status: None,
                    emitted,
                    usage: None,
                }
            }
        }
        APIError::ServerError(message) => {
            let lower = message.to_ascii_lowercase();
            let kind = if lower.contains("timed out") || lower.contains("timeout") {
                ChatErrorKind::Timeout
            } else {
                ChatErrorKind::Transport
            };
            ChatError {
                kind,
                message,
                status: None,
                emitted,
                usage: None,
            }
        }
        APIError::StreamError(message) => ChatError {
            kind: ChatErrorKind::Stream,
            message,
            status: None,
            emitted,
            usage: None,
        },
        APIError::ParseError(message) | APIError::FileError(message) => ChatError {
            kind: ChatErrorKind::Unknown,
            message,
            status: None,
            emitted,
            usage: None,
        },
        APIError::WebSocketError(message) => ChatError {
            kind: ChatErrorKind::Unknown,
            message,
            status: None,
            emitted,
            usage: None,
        },
    }
}

fn api_error(status: u16, body: String, emitted: bool) -> ChatError {
    ChatError {
        kind: ChatErrorKind::Api,
        message: api_body(&body),
        status: Some(status),
        emitted,
        usage: None,
    }
}

/// Extract the human-readable provider error fields from the JSON body. Some
/// compatible endpoints wrap the object in `error`, others send it directly;
/// non-JSON bodies pass through unchanged.
fn api_body(raw: &str) -> String {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) {
        let error = value.get("error").unwrap_or(&value);
        let mut parts = Vec::new();
        for key in ["message", "type", "code", "param"] {
            if let Some(text) = error.get(key).and_then(serde_json::Value::as_str)
                && !text.trim().is_empty()
            {
                parts.push(text.to_string());
            }
        }
        if !parts.is_empty() {
            return parts.join(" | ");
        }
    }
    raw.to_string()
}

#[allow(dead_code)]
pub fn is_retryable_status(status: u16) -> bool {
    status == 429 || (500..600).contains(&status)
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// One model round-trip. Incomplete tool calls are returned as-is; the turn
/// runtime decides whether to retry, repair or fail.
#[derive(Debug, Clone)]
pub struct AssistantTurn {
    pub text: String,
    /// Raw reasoning returned by thinking-mode providers, replayed verbatim on
    /// later requests (DeepSeek/Kimi require the field back).
    pub reasoning_content: Option<String>,
    /// Wire field `reasoning_content` above arrived on; replaying it on the
    /// same field preserves the endpoint's own convention.
    pub reasoning_carrier: Option<ReasoningCarrier>,
    pub tool_calls: Vec<ToolCall>,
    pub tool_calls_complete: bool,
    pub finish_reason: FinishReason,
    pub usage: Option<TokenUsage>,
}

pub struct Provider {
    client: Client,
    model: String,
    stream_options_unsupported: AtomicBool,
    /// Set once the endpoint rejects `reasoning_effort`; every later request
    /// for this model omits it instead of failing again.
    reasoning_unsupported: AtomicBool,
}

impl Provider {
    pub fn new(config: &Config, model: &str) -> Self {
        let mut client = Client::new(config.api_key.clone());
        client.set_base_url(config.api_base.trim_end_matches('/'));
        Self {
            client,
            model: model.to_string(),
            stream_options_unsupported: AtomicBool::new(false),
            reasoning_unsupported: AtomicBool::new(false),
        }
    }

    /// One HTTP attempt. Retry policy (network errors, context overflow, and
    /// the endpoint-proven `reasoning_effort`/`stream_options` rejections) lives
    /// in `turn_loop::retry`, which owns the message list between attempts.
    /// Taking `messages` by value lets the first attempt move the transcript
    /// into the request builder instead of cloning it.
    #[allow(clippy::too_many_arguments)]
    pub async fn stream_chat<F, G>(
        &self,
        messages: Vec<ChatMessage>,
        tools: Option<Arc<Vec<ChatCompletionTool>>>,
        max_tokens: Option<u32>,
        reasoning: Option<ReasoningEffort>,
        cancel: &CancellationToken,
        on_text: F,
        on_reasoning: G,
    ) -> Result<AssistantTurn, ChatError>
    where
        F: FnMut(&str),
        G: FnMut(&str, ReasoningCarrier),
    {
        if cancel.is_cancelled() {
            return Err(ChatError::interrupted());
        }
        let effort = reasoning
            .clone()
            .filter(|_| !self.reasoning_unsupported.load(Ordering::Relaxed));
        let mut emitted = false;
        let mut on_text = on_text;
        let mut on_reasoning = on_reasoning;
        self.stream_once(
            messages,
            tools.as_deref().map(|tools| tools.as_slice()),
            max_tokens,
            effort,
            cancel,
            &mut on_text,
            &mut on_reasoning,
            &mut emitted,
        )
        .await
    }

    /// The endpoint rejected `reasoning_effort` once; later requests omit it.
    pub(crate) fn reasoning_unsupported(&self) -> bool {
        self.reasoning_unsupported.load(Ordering::Relaxed)
    }

    pub(crate) fn mark_reasoning_unsupported(&self) {
        self.reasoning_unsupported.store(true, Ordering::Relaxed);
        log::info!("模型端点拒绝 reasoning_effort，后续请求不再携带该字段");
    }

    pub(crate) fn stream_options_unsupported(&self) -> bool {
        self.stream_options_unsupported.load(Ordering::Relaxed)
    }

    pub(crate) fn mark_stream_options_unsupported(&self) {
        self.stream_options_unsupported
            .store(true, Ordering::Relaxed);
        log::info!("模型端点拒绝 stream_options，后续请求不再携带该字段");
    }

    #[allow(clippy::too_many_arguments)]
    async fn stream_once<F, G>(
        &self,
        messages: Vec<ChatMessage>,
        tools: Option<&[ChatCompletionTool]>,
        max_tokens: Option<u32>,
        reasoning: Option<ReasoningEffort>,
        cancel: &CancellationToken,
        on_text: &mut F,
        on_reasoning: &mut G,
        emitted: &mut bool,
    ) -> Result<AssistantTurn, ChatError>
    where
        F: FnMut(&str),
        G: FnMut(&str, ReasoningCarrier),
    {
        let mut builder = ChatCompletionParametersBuilder::default();
        builder.model(self.model.clone()).messages(messages);
        if let Some(tools) = tools
            && !tools.is_empty()
        {
            builder.tools(tools.to_vec());
        }
        if let Some(reasoning) = reasoning {
            builder.reasoning_effort(reasoning);
        }
        if let Some(max_tokens) = max_tokens {
            // Reasoning-first models reject the deprecated `max_tokens` field.
            if uses_max_completion_tokens(&self.model) {
                builder.max_completion_tokens(max_tokens);
            } else {
                builder.max_tokens(max_tokens);
            }
        }
        if !self.stream_options_unsupported.load(Ordering::Relaxed) {
            builder.stream_options(ChatCompletionStreamOptions {
                include_usage: Some(true),
                continuous_usage_stats: None,
            });
        }
        let parameters = builder.build().map_err(|err| ChatError {
            kind: ChatErrorKind::Unknown,
            message: err.to_string(),
            status: None,
            emitted: *emitted,
            usage: None,
        })?;
        let chat = self.client.chat();
        let mut stream = tokio::select! {
            _ = cancel.cancelled() => return Err(ChatError::interrupted()),
            result = tokio::time::timeout(STREAM_REQUEST_TIMEOUT, chat.create_stream(parameters)) => {
                match result {
                    Ok(result) => result.map_err(|err| chat_error(err, *emitted))?,
                    Err(_) => {
                        return Err(ChatError {
                            kind: ChatErrorKind::Timeout,
                            message: "等待模型响应超时（120s）".to_string(),
                            status: None,
                            emitted: *emitted,
                            usage: None,
                        });
                    }
                }
            },
        };

        let mut text = String::new();
        let mut reasoning_text = String::new();
        let mut reasoning_carrier: Option<ReasoningCarrier> = None;
        let mut calls: Vec<PartialCall> = Vec::new();
        let mut usage: Option<TokenUsage> = None;
        let mut finish_reason: Option<DiveFinishReason> = None;

        loop {
            tokio::select! {
                _ = cancel.cancelled() => return Err(ChatError {
                    kind: ChatErrorKind::Interrupted,
                    message: "对话已中断".to_string(),
                    status: None,
                    emitted: *emitted,
                    usage,
                }),
                item = tokio::time::timeout(STREAM_IDLE_TIMEOUT, stream.next()) => {
                    match item {
                        Ok(Some(Ok(chunk))) => {
                            if let Some(raw) = chunk.usage {
                                usage = Some(usage_from_openai(&raw));
                            }
                            for choice in chunk.choices {
                                if let Some(reason) = choice.finish_reason {
                                    finish_reason = Some(reason);
                                }
                                match choice.delta {
                                    DeltaChatMessage::Assistant {
                                        content,
                                        reasoning,
                                        reasoning_content,
                                        tool_calls,
                                        ..
                                    }
                                    | DeltaChatMessage::Untagged {
                                        content,
                                        reasoning,
                                        reasoning_content,
                                        tool_calls,
                                        ..
                                    } => apply_delta(
                                        content,
                                        reasoning,
                                        reasoning_content,
                                        tool_calls,
                                        &mut text,
                                        &mut reasoning_text,
                                        &mut reasoning_carrier,
                                        &mut calls,
                                        emitted,
                                        on_text,
                                        on_reasoning,
                                    ),
                                    _ => {}
                                }
                            }
                        }
                        Ok(Some(Err(err))) => {
                            // The provider already named a finish reason, so
                            // the response is complete: a transport/decoder
                            // failure while draining the tail must not throw
                            // the turn away.
                            if finish_reason.is_some() {
                                break;
                            }
                            let mut error = chat_error(err, *emitted);
                            error.usage = usage;
                            return Err(error);
                        }
                        Ok(None) => break,
                        Err(_) => {
                            return Err(ChatError {
                                kind: ChatErrorKind::Timeout,
                                message: "模型流空闲超时（180s）".to_string(),
                                status: None,
                                emitted: *emitted,
                                usage,
                            });
                        }
                    }
                }
            }
        }

        // openai_dive treats a server-closed SSE stream as a normal end, so a
        // missing finish_reason cannot be told apart from an endpoint that
        // never sends one. A content-only response is still rejected: a
        // truncated answer must never be persisted as complete. Tool-call
        // fragments are the exception and fall through with
        // `tool_calls_complete = false`, so the truncation policy retries the
        // turn instead of executing half-written arguments (the behaviour
        // before the provider migration).
        if finish_reason.is_none() && !calls.iter().any(|call| !call.name.is_empty()) {
            return Err(ChatError {
                kind: ChatErrorKind::Stream,
                message: "模型流在 finish_reason 之前结束".to_string(),
                status: None,
                emitted: *emitted,
                usage,
            });
        }

        let tool_calls_complete = finish_reason == Some(DiveFinishReason::ToolCalls)
            && !calls.is_empty()
            && calls
                .iter()
                .all(|call| !call.name.is_empty() && tool_arguments_valid(&call.arguments));

        let calls: Vec<ToolCall> = calls
            .into_iter()
            .filter(|call| !call.name.is_empty())
            .map(|call| ToolCall {
                id: if call.id.is_empty() {
                    Uuid::new_v4().to_string()
                } else {
                    call.id
                },
                name: call.name,
                arguments: if call.arguments.trim().is_empty() {
                    "{}".to_string()
                } else {
                    call.arguments
                },
            })
            .collect();

        let reasoning_carrier = if reasoning_text.is_empty() {
            None
        } else {
            Some(reasoning_carrier.unwrap_or(ReasoningCarrier::Content))
        };

        Ok(AssistantTurn {
            text,
            reasoning_content: (!reasoning_text.is_empty()).then_some(reasoning_text),
            reasoning_carrier,
            tool_calls: calls,
            tool_calls_complete,
            finish_reason: convert_finish_reason(finish_reason),
            usage,
        })
    }

    /// One non-tool completion (compaction summaries, vision descriptions).
    ///
    /// Implemented on the streaming path so a rejected request keeps the real
    /// HTTP status: openai_dive's non-streaming `create` turns a 5xx body into
    /// a status-less `InvalidRequestError`, which would stop the retry policy
    /// from retrying a transient server failure.
    pub async fn complete(
        &self,
        messages: Vec<ChatMessage>,
        cancel: &CancellationToken,
    ) -> Result<(String, Option<TokenUsage>), ChatError> {
        let turn = self.complete_turn(messages, cancel).await?;
        Ok((turn.text, turn.usage))
    }

    /// One complete response with its finish reason intact. Compression needs
    /// `finish_reason == length` to reject a partial summary; the text-only
    /// convenience wrapper hides it.
    pub async fn complete_turn(
        &self,
        messages: Vec<ChatMessage>,
        cancel: &CancellationToken,
    ) -> Result<AssistantTurn, ChatError> {
        self.stream_chat(messages, None, None, None, cancel, |_| {}, |_, _| {})
            .await
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_delta(
    content: Option<ChatMessageContent>,
    reasoning: Option<String>,
    reasoning_content: Option<String>,
    tool_calls: Option<Vec<DeltaToolCall>>,
    text: &mut String,
    reasoning_text: &mut String,
    carrier: &mut Option<ReasoningCarrier>,
    calls: &mut Vec<PartialCall>,
    emitted: &mut bool,
    on_text: &mut dyn FnMut(&str),
    on_reasoning: &mut dyn FnMut(&str, ReasoningCarrier),
) {
    // Providers disagree on the wire field: DeepSeek streams
    // `delta.reasoning_content`, OpenRouter-style gateways stream
    // `delta.reasoning` (often alongside `reasoning_details`). Some mirror one
    // into the other, so prefer the DeepSeek field to avoid counting twice and
    // remember which field the text actually came from.
    let piece = reasoning_content
        .filter(|text| !text.is_empty())
        .map(|text| (text, ReasoningCarrier::Content))
        .or_else(|| {
            reasoning
                .filter(|text| !text.is_empty())
                .map(|text| (text, ReasoningCarrier::Reasoning))
        });
    if let Some((reasoning, wire)) = piece {
        if wire == ReasoningCarrier::Content || carrier.is_none() {
            *carrier = Some(wire);
        }
        reasoning_text.push_str(&reasoning);
        *emitted = true;
        on_reasoning(&reasoning, wire);
    }
    if let Some(content) = content {
        let delta = content_text(content);
        if !delta.is_empty() {
            text.push_str(&delta);
            *emitted = true;
            on_text(&delta);
        }
    }
    if let Some(tool_calls) = tool_calls {
        for tool_call in tool_calls {
            *emitted = true;
            let index = tool_call.index.unwrap_or(0) as usize;
            while calls.len() <= index {
                calls.push(PartialCall::default());
            }
            let target = &mut calls[index];
            if let Some(id) = tool_call.id {
                target.id = id;
            }
            let function = tool_call.function;
            if let Some(name) = function.name {
                target.name.push_str(&name);
            }
            if let Some(arguments) = function.arguments {
                target.arguments.push_str(&arguments);
            }
        }
    }
}

fn content_text(content: ChatMessageContent) -> String {
    match content {
        ChatMessageContent::Text(text) => text,
        ChatMessageContent::ContentPart(parts) => parts
            .into_iter()
            .filter_map(|part| match part {
                ChatMessageContentPart::Text(part) => Some(part.text),
                _ => None,
            })
            .collect(),
        ChatMessageContent::None => String::new(),
    }
}

fn usage_from_openai(raw: &Usage) -> TokenUsage {
    TokenUsage::from_openai(raw)
}

fn convert_finish_reason(reason: Option<DiveFinishReason>) -> FinishReason {
    match reason {
        Some(DiveFinishReason::StopSequenceReached | DiveFinishReason::EndTurn) => {
            FinishReason::Stop
        }
        Some(DiveFinishReason::TokenLimitReached) => FinishReason::Length,
        Some(DiveFinishReason::ToolCalls) => FinishReason::ToolCalls,
        Some(DiveFinishReason::ContentFilterFlagged) => FinishReason::ContentFilter,
        Some(DiveFinishReason::MalformedFunctionCall) => {
            FinishReason::Other("malformed_function_call".to_string())
        }
        Some(DiveFinishReason::FinishReasonUnspecified) => {
            FinishReason::Other("finish_reason_unspecified".to_string())
        }
        Some(DiveFinishReason::Other) => FinishReason::Other("other".to_string()),
        None => FinishReason::Other("none".to_string()),
    }
}

#[derive(Default)]
struct PartialCall {
    id: String,
    name: String,
    arguments: String,
}

fn tool_arguments_valid(arguments: &str) -> bool {
    let arguments = arguments.trim();
    arguments.is_empty()
        || serde_json::from_str::<serde_json::Value>(arguments)
            .map(|value| value.is_object())
            .unwrap_or(false)
}

/// Models whose request shape uses `max_completion_tokens` instead of the
/// deprecated `max_tokens`.
fn uses_max_completion_tokens(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    ["o1", "o3", "o4", "gpt-5", "gpt-6"]
        .iter()
        .any(|family| model.contains(family))
}

pub(crate) fn rejects_reasoning_effort(err: &ChatError) -> bool {
    match err.status {
        Some(status) => reasoning_effort_rejected(status, &err.message.to_lowercase()),
        None => false,
    }
}

fn reasoning_effort_rejected(status: u16, body: &str) -> bool {
    (status == 400 || status == 422)
        && (body.contains("reasoning_effort") || body.contains("reasoning effort"))
        && [
            "extra",
            "not supported",
            "unsupported",
            "unrecognized",
            "unexpected",
            "unknown",
        ]
        .iter()
        .any(|needle| body.contains(needle))
}

pub(crate) fn rejects_stream_options(err: &ChatError) -> bool {
    let Some(status) = err.status else {
        return false;
    };
    stream_options_rejected(status, &err.message.to_lowercase())
}

fn stream_options_rejected(status: u16, body: &str) -> bool {
    (status == 400 || status == 422)
        && body.contains("stream_options")
        && [
            "extra",
            "not supported",
            "unsupported",
            "unrecognized",
            "unexpected",
            "unknown",
        ]
        .iter()
        .any(|needle| body.contains(needle))
}

pub fn system_message(text: impl Into<String>) -> ChatMessage {
    ChatMessage::System {
        content: ChatMessageContent::Text(text.into()),
        name: None,
    }
}

pub fn user_message(text: impl Into<String>) -> ChatMessage {
    ChatMessage::User {
        content: ChatMessageContent::Text(text.into()),
        name: None,
    }
}

pub fn user_message_with_images(text: impl Into<String>, images: &[ImageData]) -> ChatMessage {
    let images = images.iter().collect::<Vec<_>>();
    user_message_with_image_refs(text, &images)
}

/// Same as [`user_message_with_images`] over borrowed images, so a caller that
/// already holds the pixels (a replay cache) never copies them to build a part.
pub fn user_message_with_image_refs(text: impl Into<String>, images: &[&ImageData]) -> ChatMessage {
    if images.is_empty() {
        return user_message(text);
    }

    let mut parts = Vec::with_capacity(images.len() + 1);
    parts.push(ChatMessageContentPart::Text(ChatMessageTextContentPart {
        r#type: "text".to_string(),
        text: text.into(),
    }));
    for image in images {
        let encoded = base64::engine::general_purpose::STANDARD.encode(&image.data);
        parts.push(ChatMessageContentPart::Image(ChatMessageImageContentPart {
            r#type: "image_url".to_string(),
            image_url: ImageUrlType {
                url: format!("data:{};base64,{}", image.mime, encoded),
                detail: None,
            },
        }));
    }

    ChatMessage::User {
        content: ChatMessageContent::ContentPart(parts),
        name: None,
    }
}

/// Put the stored text back on the wire field it arrived on. Rows written
/// before the carrier column existed keep the historical `reasoning_content`
/// placement.
fn reasoning_fields(
    reasoning: Option<&str>,
    carrier: Option<ReasoningCarrier>,
) -> (Option<String>, Option<String>) {
    match reasoning {
        Some(text) if carrier == Some(ReasoningCarrier::Reasoning) => {
            (Some(text.to_string()), None)
        }
        Some(text) => (None, Some(text.to_string())),
        None => (None, None),
    }
}

pub fn assistant_message(
    text: impl Into<String>,
    reasoning: Option<&str>,
    carrier: Option<ReasoningCarrier>,
) -> ChatMessage {
    let (reasoning, reasoning_content) = reasoning_fields(reasoning, carrier);
    ChatMessage::Assistant {
        content: Some(ChatMessageContent::Text(text.into())),
        reasoning,
        reasoning_content,
        refusal: None,
        name: None,
        audio: None,
        tool_calls: None,
    }
}

pub fn assistant_tool_calls_message(
    text: &str,
    calls: &[ToolCall],
    reasoning: Option<&str>,
    carrier: Option<ReasoningCarrier>,
) -> ChatMessage {
    let tool_calls = calls
        .iter()
        .map(|call| DiveToolCall {
            id: call.id.clone(),
            r#type: "function".to_string(),
            function: DiveFunction {
                name: call.name.clone(),
                arguments: call.arguments.clone(),
            },
        })
        .collect();

    let (reasoning, reasoning_content) = reasoning_fields(reasoning, carrier);
    ChatMessage::Assistant {
        content: if text.is_empty() {
            None
        } else {
            Some(ChatMessageContent::Text(text.to_string()))
        },
        reasoning,
        reasoning_content,
        refusal: None,
        name: None,
        audio: None,
        tool_calls: Some(tool_calls),
    }
}

pub fn tool_message(tool_call_id: &str, content: &str) -> ChatMessage {
    ChatMessage::Tool {
        content: ChatMessageContent::Text(content.to_string()),
        tool_call_id: tool_call_id.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    fn test_config(port: u16) -> Config {
        Config {
            api_base: format!("http://127.0.0.1:{port}/v1"),
            api_key: "test".to_string(),
            model: "m".to_string(),
            workspace: std::env::temp_dir(),
            ..Config::default()
        }
    }

    async fn read_request(socket: &mut TcpStream) -> String {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = socket.read(&mut chunk).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|window| window == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..pos]);
                let content_length = head.lines().find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                });
                if buf.len() >= pos + 4 + content_length.unwrap_or(0) {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&buf).to_string()
    }

    fn response(status: &str, content_type: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn sse(chunks: &[&str]) -> String {
        let mut body = String::new();
        for chunk in chunks {
            body.push_str("data: ");
            body.push_str(chunk);
            body.push_str("\n\n");
        }
        body.push_str("data: [DONE]\n\n");
        body
    }

    #[test]
    fn retryable_statuses() {
        assert!(is_retryable_status(429));
        assert!(is_retryable_status(500));
        assert!(is_retryable_status(503));
        assert!(!is_retryable_status(400));
        assert!(!is_retryable_status(401));
        assert!(!ChatError::interrupted().is_retryable());
        let timeout = ChatError {
            kind: ChatErrorKind::Timeout,
            message: "test".to_string(),
            status: None,
            emitted: false,
            usage: None,
        };
        assert!(timeout.is_retryable());
    }

    #[test]
    fn stream_options_request_asks_for_usage() {
        let request = ChatCompletionParametersBuilder::default()
            .model("m")
            .messages(vec![user_message("hi")])
            .stream_options(ChatCompletionStreamOptions {
                include_usage: Some(true),
                continuous_usage_stats: None,
            })
            .build()
            .unwrap();
        let value = serde_json::to_value(request).unwrap();
        assert_eq!(value["stream_options"]["include_usage"], true);
    }

    #[test]
    fn strict_stream_options_rejection_is_detected() {
        assert!(stream_options_rejected(
            400,
            "unrecognized request argument supplied: stream_options"
        ));
        assert!(stream_options_rejected(
            422,
            "extra fields not permitted: stream_options"
        ));
        assert!(!stream_options_rejected(400, "invalid model"));
        assert!(!stream_options_rejected(500, "stream_options unsupported"));
        assert!(!stream_options_rejected(
            400,
            "stream_options is a valid field"
        ));
    }

    #[tokio::test]
    async fn stream_retries_without_stream_options_and_keeps_usage() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let bad = r#"{"error":{"message":"Unrecognized request argument supplied: stream_options","type":"invalid_request_error"}}"#;
        let stream = "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\n\
                      data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                      data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"m\",\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7,\"total_tokens\":18,\"prompt_tokens_details\":{\"cached_tokens\":3},\"completion_tokens_details\":{\"reasoning_tokens\":2}}}\n\n\
                      data: [DONE]\n\n";
        tokio::spawn(async move {
            for (status, content_type, body) in [
                ("400 Bad Request", "application/json", bad),
                ("200 OK", "text/event-stream", stream),
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let request = read_request(&mut socket).await;
                let _ = tx.send(request);
                let response = response(status, content_type, body);
                socket.write_all(response.as_bytes()).await.unwrap();
                socket.flush().await.unwrap();
                let _ = socket.shutdown().await;
            }
        });

        let provider = Provider::new(&test_config(port), "m");
        let cancel = CancellationToken::new();
        let first_err = provider
            .stream_chat(
                vec![user_message("hi")],
                None,
                None,
                None,
                &cancel,
                |_| {},
                |_, _| {},
            )
            .await
            .expect_err("the endpoint rejects stream_options");
        assert!(rejects_stream_options(&first_err));
        assert!(!provider.stream_options_unsupported());
        // `turn_loop::retry` performs exactly this transition before retrying.
        provider.mark_stream_options_unsupported();

        let mut emitted = String::new();
        let turn = provider
            .stream_chat(
                vec![user_message("hi")],
                None,
                None,
                None,
                &cancel,
                |delta| {
                    emitted.push_str(delta);
                },
                |_, _| {},
            )
            .await
            .unwrap();

        assert_eq!(turn.text, "ok");
        assert_eq!(emitted, "ok");
        assert_eq!(turn.finish_reason, FinishReason::Stop);
        let usage = turn.usage.unwrap();
        assert_eq!(usage.total_tokens, 18);
        assert_eq!(usage.cached_tokens, 3);
        assert_eq!(usage.reasoning_tokens, 2);

        let first = rx.recv().await.unwrap();
        let second = rx.recv().await.unwrap();
        assert!(first.contains("\"stream_options\""), "{first}");
        assert!(!second.contains("\"stream_options\""), "{second}");
    }

    #[tokio::test]
    async fn openrouter_reasoning_field_is_captured_once() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_request(&mut socket).await;
            let body = sse(&[
                r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"role":"assistant"},"finish_reason":null}]}"#,
                r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"reasoning":"We need","reasoning_details":[{"type":"reasoning.text","text":"We need","index":0}]},"finish_reason":null}]}"#,
                r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"reasoning":" compare","reasoning_content":" compare"},"finish_reason":null}]}"#,
                r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"content":"9.9"},"finish_reason":null}]}"#,
                r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
            ]);
            let response = response("200 OK", "text/event-stream", &body);
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
            let _ = socket.shutdown().await;
        });

        let provider = Provider::new(&test_config(port), "m");
        let mut streamed_reasoning = String::new();
        let turn = provider
            .stream_chat(
                vec![user_message("hi")],
                None,
                None,
                None,
                &CancellationToken::new(),
                |_| {},
                |delta, _| streamed_reasoning.push_str(delta),
            )
            .await
            .unwrap();
        assert_eq!(
            turn.reasoning_content.as_deref(),
            Some("We need compare"),
            "delta.reasoning must feed the replayable reasoning chain"
        );
        assert_eq!(
            turn.reasoning_carrier,
            Some(ReasoningCarrier::Content),
            "a mirrored reasoning_content chunk upgrades the carrier"
        );
        assert_eq!(streamed_reasoning, "We need compare");
        assert_eq!(turn.text, "9.9");
    }

    #[test]
    fn reasoning_carrier_follows_the_field_that_supplied_text() {
        let mut text = String::new();
        let mut reasoning_text = String::new();
        let mut carrier = None;
        let mut calls = Vec::new();
        let mut emitted = false;
        let mut no_text = |_: &str| {};
        let mut no_reasoning = |_: &str, _: ReasoningCarrier| {};

        apply_delta(
            None,
            Some("from reasoning".to_string()),
            None,
            None,
            &mut text,
            &mut reasoning_text,
            &mut carrier,
            &mut calls,
            &mut emitted,
            &mut no_text,
            &mut no_reasoning,
        );
        assert_eq!(carrier, Some(ReasoningCarrier::Reasoning));
        assert_eq!(reasoning_text, "from reasoning");

        apply_delta(
            None,
            Some("ignored mirror".to_string()),
            Some("from content".to_string()),
            None,
            &mut text,
            &mut reasoning_text,
            &mut carrier,
            &mut calls,
            &mut emitted,
            &mut no_text,
            &mut no_reasoning,
        );
        assert_eq!(carrier, Some(ReasoningCarrier::Content));
        assert_eq!(reasoning_text, "from reasoningfrom content");
    }

    #[test]
    fn provider_reasoning_rejection_detection() {
        assert!(reasoning_effort_rejected(
            400,
            "unrecognized request argument supplied: reasoning_effort"
        ));
        assert!(reasoning_effort_rejected(
            422,
            "reasoning effort is not supported for this model"
        ));
        assert!(!reasoning_effort_rejected(
            400,
            "reasoning_effort is a valid field"
        ));
        assert!(!reasoning_effort_rejected(
            500,
            "reasoning_effort unsupported"
        ));
    }

    #[test]
    fn provider_reasoning_model_families_use_max_completion_tokens() {
        assert!(uses_max_completion_tokens("gpt-5-mini"));
        assert!(uses_max_completion_tokens("GPT-5"));
        assert!(uses_max_completion_tokens("o3-mini"));
        assert!(uses_max_completion_tokens("openai/o4-mini"));
        assert!(!uses_max_completion_tokens("gpt-4o"));
        assert!(!uses_max_completion_tokens("claude-sonnet-4"));
    }

    #[tokio::test]
    async fn provider_reasoning_effort_is_dropped_after_a_rejection() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let bad = r#"{"error":{"message":"Unrecognized request argument supplied: reasoning_effort","type":"invalid_request_error"}}"#;
        let stream = sse(&[
            r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":null}]}"#,
            r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
        ]);
        tokio::spawn(async move {
            for (status, content_type, body) in [
                ("400 Bad Request", "application/json", bad),
                ("200 OK", "text/event-stream", stream.as_str()),
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let request = read_request(&mut socket).await;
                let _ = tx.send(request);
                socket
                    .write_all(response(status, content_type, body).as_bytes())
                    .await
                    .unwrap();
                socket.flush().await.unwrap();
                let _ = socket.shutdown().await;
            }
        });

        let provider = Provider::new(&test_config(port), "m");
        let cancel = CancellationToken::new();
        let first_err = provider
            .stream_chat(
                vec![user_message("hi")],
                None,
                None,
                Some(ReasoningEffort::High),
                &cancel,
                |_| {},
                |_, _| {},
            )
            .await
            .expect_err("the endpoint rejects reasoning_effort");
        assert!(rejects_reasoning_effort(&first_err));
        assert!(!provider.reasoning_unsupported());
        // `turn_loop::retry` performs exactly this transition before retrying.
        provider.mark_reasoning_unsupported();

        let turn = provider
            .stream_chat(
                vec![user_message("hi")],
                None,
                None,
                Some(ReasoningEffort::High),
                &cancel,
                |_| {},
                |_, _| {},
            )
            .await
            .unwrap();
        assert_eq!(turn.text, "ok");

        let first = rx.recv().await.unwrap();
        let second = rx.recv().await.unwrap();
        assert!(first.contains("\"reasoning_effort\":\"high\""), "{first}");
        assert!(!second.contains("reasoning_effort"), "{second}");
    }

    #[tokio::test]
    async fn provider_reasoning_models_send_max_completion_tokens() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let stream = sse(&[
            r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}]}"#,
        ]);
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_request(&mut socket).await;
            let _ = tx.send(request);
            socket
                .write_all(response("200 OK", "text/event-stream", &stream).as_bytes())
                .await
                .unwrap();
            socket.flush().await.unwrap();
            let _ = socket.shutdown().await;
        });

        let provider = Provider::new(&test_config(port), "gpt-5-mini");
        provider
            .stream_chat(
                vec![user_message("hi")],
                None,
                Some(64),
                None,
                &CancellationToken::new(),
                |_| {},
                |_, _| {},
            )
            .await
            .unwrap();
        let request = rx.recv().await.unwrap();
        assert!(
            request.contains("\"max_completion_tokens\":64"),
            "{request}"
        );
        assert!(
            !request.contains("\"max_tokens\""),
            "deprecated max_tokens must not be sent: {request}"
        );
    }

    #[tokio::test]
    async fn incomplete_tool_calls_are_returned_not_hidden() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_request(&mut socket).await;
            let body = sse(&[
                r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"content":"working"},"finish_reason":null}]}"#,
                r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"read_file","arguments":"{\"path\":"}}]},"finish_reason":null}]}"#,
                r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":"length"}]}"#,
            ]);
            let response = response("200 OK", "text/event-stream", &body);
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
            let _ = socket.shutdown().await;
        });

        let provider = Provider::new(&test_config(port), "m");
        let turn = provider
            .stream_chat(
                vec![user_message("hi")],
                None,
                Some(8_192),
                None,
                &CancellationToken::new(),
                |_| {},
                |_, _| {},
            )
            .await
            .unwrap();
        assert_eq!(turn.text, "working");
        assert!(!turn.tool_calls_complete);
        assert_eq!(turn.finish_reason, FinishReason::Length);
        assert_eq!(turn.tool_calls.len(), 1);
    }

    #[tokio::test]
    async fn missing_finish_reason_rejects_content_only_streams() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_request(&mut socket).await;
            let body = sse(&[
                r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"content":"half"},"finish_reason":null}]}"#,
            ]);
            let response = response("200 OK", "text/event-stream", &body);
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
            let _ = socket.shutdown().await;
        });

        let provider = Provider::new(&test_config(port), "m");
        let result = provider
            .stream_chat(
                vec![user_message("hi")],
                None,
                None,
                None,
                &CancellationToken::new(),
                |_| {},
                |_, _| {},
            )
            .await;
        assert!(
            matches!(&result, Err(err) if err.kind == ChatErrorKind::Stream && err.emitted),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn missing_finish_reason_keeps_tool_fragments_for_truncation() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_request(&mut socket).await;
            let body = sse(&[
                r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"read_file","arguments":"{\"path\":\"a\"}"}}]},"finish_reason":null}]}"#,
            ]);
            let response = response("200 OK", "text/event-stream", &body);
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
            let _ = socket.shutdown().await;
        });

        let provider = Provider::new(&test_config(port), "m");
        let turn = provider
            .stream_chat(
                vec![user_message("hi")],
                None,
                None,
                None,
                &CancellationToken::new(),
                |_| {},
                |_, _| {},
            )
            .await
            .unwrap();
        assert_eq!(turn.tool_calls.len(), 1);
        assert!(!turn.tool_calls_complete);
        assert_eq!(turn.finish_reason, FinishReason::Other("none".to_string()));
    }

    #[tokio::test]
    async fn stream_errors_after_finish_reason_keep_the_turn() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_request(&mut socket).await;
            let content = r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"content":"done"},"finish_reason":null}]}"#;
            let finish = r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#;
            let body = format!("data: {content}\n\ndata: {finish}\n\n");
            // Declare more bytes than are sent, so the client reports a
            // transport error after it has already parsed the finish reason.
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len() + 64,
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            let _ = socket.shutdown().await;
        });

        let provider = Provider::new(&test_config(port), "m");
        let turn = provider
            .stream_chat(
                vec![user_message("hi")],
                None,
                None,
                None,
                &CancellationToken::new(),
                |_| {},
                |_, _| {},
            )
            .await
            .expect("a named finish reason makes the turn complete");
        assert_eq!(turn.text, "done");
        assert_eq!(turn.finish_reason, FinishReason::Stop);
    }

    #[tokio::test]
    async fn api_errors_are_mapped_without_provider_retry() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_request(&mut socket).await;
            let _ = tx.send(request);
            let body = r#"{"error":{"message":"invalid model","type":"invalid_request_error"}}"#;
            let response = response("400 Bad Request", "application/json", body);
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
            // Keep the socket open briefly so the client can read the body; an
            // early close surfaces on Windows as a transport error.
            tokio::time::sleep(Duration::from_millis(100)).await;
            drop(socket);
            // The 400 is not retryable: no second connection must arrive.
            assert!(
                tokio::time::timeout(Duration::from_millis(250), listener.accept())
                    .await
                    .is_err(),
                "provider retried a non-retryable API error"
            );
        });

        let provider = Provider::new(&test_config(port), "m");
        let result = provider
            .stream_chat(
                vec![user_message("hi")],
                None,
                None,
                None,
                &CancellationToken::new(),
                |_| {},
                |_, _| {},
            )
            .await;
        let request = rx.recv().await.unwrap_or_default();
        assert!(
            request.contains("hi"),
            "request did not reach the server: {request}"
        );
        let err = result.unwrap_err();
        assert_eq!(err.kind, ChatErrorKind::Api, "{}", err.message);
        assert_eq!(err.status, Some(400));
        assert!(err.message.contains("invalid model"), "{}", err.message);
        assert!(!err.emitted);
    }

    #[tokio::test(start_paused = true)]
    async fn stream_times_out_on_hung_provider() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_request(&mut socket).await;
            std::future::pending::<()>().await;
        });

        let provider = Provider::new(&test_config(port), "m");
        let result = provider
            .stream_chat(
                vec![user_message("hi")],
                None,
                None,
                None,
                &CancellationToken::new(),
                |_| {},
                |_, _| {},
            )
            .await;
        assert!(
            matches!(&result, Err(err) if err.kind == ChatErrorKind::Timeout),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn complete_returns_real_usage() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_request(&mut socket).await;
            let body = sse(&[
                r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"content":"summary"},"finish_reason":null}]}"#,
                r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
                r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[],"usage":{"prompt_tokens":5,"completion_tokens":3,"total_tokens":8}}"#,
            ]);
            let response = response("200 OK", "text/event-stream", &body);
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
            let _ = socket.shutdown().await;
        });

        let provider = Provider::new(&test_config(port), "m");
        let (text, usage) = provider
            .complete(vec![user_message("summarize")], &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(text, "summary");
        assert_eq!(usage.map(|usage| usage.total_tokens), Some(8));
    }
}
