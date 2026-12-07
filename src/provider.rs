use async_openai::{
    Client,
    config::OpenAIConfig,
    error::OpenAIError,
    types::chat::{
        ChatCompletionMessageToolCall, ChatCompletionMessageToolCalls,
        ChatCompletionRequestAssistantMessage, ChatCompletionRequestAssistantMessageContent,
        ChatCompletionRequestMessage, ChatCompletionRequestMessageContentPartImage,
        ChatCompletionRequestMessageContentPartText, ChatCompletionRequestSystemMessage,
        ChatCompletionRequestSystemMessageContent, ChatCompletionRequestToolMessage,
        ChatCompletionRequestToolMessageContent, ChatCompletionRequestUserMessage,
        ChatCompletionRequestUserMessageContent, ChatCompletionRequestUserMessageContentPart,
        ChatCompletionStreamOptions, ChatCompletionTools, CompletionUsage,
        CreateChatCompletionRequestArgs, FunctionCall, ImageUrl, ReasoningEffort,
    },
};
use base64::Engine;
use futures::StreamExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::config::Config;
use crate::turn::ImageData;
use crate::usage::TokenUsage;

const STREAM_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(180);
const COMPLETE_TIMEOUT: Duration = Duration::from_secs(180);

/// Why a stream stopped. Mirrors the OpenAI wire values plus a catch-all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinishReason {
    Stop,
    Length,
    ToolCalls,
    ContentFilter,
    FunctionCall,
    Other(String),
}

impl FinishReason {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Stop => "stop",
            Self::Length => "length",
            Self::ToolCalls => "tool_calls",
            Self::ContentFilter => "content_filter",
            Self::FunctionCall => "function_call",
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
}

impl ChatError {
    pub fn interrupted() -> Self {
        Self {
            kind: ChatErrorKind::Interrupted,
            message: "对话已中断".to_string(),
            status: None,
            emitted: false,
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

fn chat_error(err: OpenAIError, emitted: bool) -> ChatError {
    match err {
        OpenAIError::Reqwest(err) => ChatError {
            kind: if err.is_timeout() {
                ChatErrorKind::Timeout
            } else {
                ChatErrorKind::Transport
            },
            message: err.to_string(),
            status: None,
            emitted,
        },
        OpenAIError::ApiError(api) => ChatError {
            kind: ChatErrorKind::Api,
            message: api_body(&api),
            status: Some(api.status_code.as_u16()),
            emitted,
        },
        OpenAIError::StreamError(err) => ChatError {
            kind: ChatErrorKind::Stream,
            message: err.to_string(),
            status: None,
            emitted,
        },
        other => ChatError {
            kind: ChatErrorKind::Unknown,
            message: other.to_string(),
            status: None,
            emitted,
        },
    }
}

fn api_body(api: &async_openai::error::ApiErrorResponse) -> String {
    let mut parts = vec![api.api_error.message.clone()];
    if let Some(kind) = api.api_error.r#type.as_deref()
        && !kind.trim().is_empty()
    {
        parts.push(kind.to_string());
    }
    if let Some(code) = api.api_error.code.as_deref()
        && !code.trim().is_empty()
    {
        parts.push(code.to_string());
    }
    if let Some(param) = api.api_error.param.as_deref()
        && !param.trim().is_empty()
    {
        parts.push(param.to_string());
    }
    parts.join(" | ")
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
    pub tool_calls: Vec<ToolCall>,
    pub tool_calls_complete: bool,
    pub finish_reason: FinishReason,
    pub usage: Option<TokenUsage>,
}

pub struct Provider {
    client: Client<OpenAIConfig>,
    model: String,
    stream_options_unsupported: AtomicBool,
    /// Set once the endpoint rejects `reasoning_effort`; every later request
    /// for this model omits it instead of failing again.
    reasoning_unsupported: AtomicBool,
}

impl Provider {
    pub fn new(config: &Config, model: &str) -> Self {
        let openai_config = OpenAIConfig::new()
            .with_api_base(config.api_base.clone())
            .with_api_key(config.api_key.clone());
        Self {
            client: Client::with_config(openai_config),
            model: model.to_string(),
            stream_options_unsupported: AtomicBool::new(false),
            reasoning_unsupported: AtomicBool::new(false),
        }
    }

    /// One logical request. Retry policy lives in `turn_loop::retry`; this
    /// loop only drops request parameters the endpoint proved it cannot accept
    /// (`reasoning_effort`, `stream_options`), at most three attempts total.
    ///
    /// Note: async-openai's HTTP executor retries transport failures, 429 and
    /// 5xx up to three times internally. That layer is not configurable in
    /// 0.43, so a single call may already have retried before the turn-level
    /// classifier sees an error.
    pub async fn stream_chat<F, G>(
        &self,
        messages: Vec<ChatCompletionRequestMessage>,
        tools: Option<Vec<ChatCompletionTools>>,
        max_tokens: Option<u32>,
        reasoning: Option<ReasoningEffort>,
        cancel: &CancellationToken,
        mut on_text: F,
        _on_reasoning: G,
    ) -> Result<AssistantTurn, ChatError>
    where
        F: FnMut(&str),
        G: FnMut(&str),
    {
        if cancel.is_cancelled() {
            return Err(ChatError::interrupted());
        }
        const MAX_ATTEMPTS: u32 = 3;
        let mut emitted = false;
        for attempt in 1..=MAX_ATTEMPTS {
            let effort = reasoning
                .clone()
                .filter(|_| !self.reasoning_unsupported.load(Ordering::Relaxed));
            let result = self
                .stream_once(
                    &messages,
                    tools.as_deref(),
                    max_tokens,
                    effort.clone(),
                    cancel,
                    &mut on_text,
                    &mut emitted,
                )
                .await;
            let err = match result {
                Ok(turn) => return Ok(turn),
                Err(err) => err,
            };
            if emitted || attempt == MAX_ATTEMPTS {
                return Err(err);
            }
            if effort.is_some() && rejects_reasoning_effort(&err) {
                self.reasoning_unsupported.store(true, Ordering::Relaxed);
                log::info!("模型端点拒绝 reasoning_effort，后续请求不再携带该字段");
                emitted = false;
                continue;
            }
            if !self.stream_options_unsupported.load(Ordering::Relaxed)
                && rejects_stream_options(&err)
            {
                self.stream_options_unsupported
                    .store(true, Ordering::Relaxed);
                log::info!("模型端点拒绝 stream_options，后续请求不再携带该字段");
                emitted = false;
                continue;
            }
            return Err(err);
        }
        unreachable!("stream_chat loop returns on its last attempt")
    }

    #[allow(clippy::too_many_arguments)]
    async fn stream_once<F>(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: Option<&[ChatCompletionTools]>,
        max_tokens: Option<u32>,
        reasoning: Option<ReasoningEffort>,
        cancel: &CancellationToken,
        on_text: &mut F,
        emitted: &mut bool,
    ) -> Result<AssistantTurn, ChatError>
    where
        F: FnMut(&str),
    {
        let mut builder = CreateChatCompletionRequestArgs::default();
        builder
            .model(self.model.clone())
            .messages(messages.to_vec());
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
                #[allow(deprecated)]
                builder.max_tokens(max_tokens);
            }
        }
        if !self.stream_options_unsupported.load(Ordering::Relaxed) {
            builder.stream_options(ChatCompletionStreamOptions {
                include_usage: Some(true),
                ..Default::default()
            });
        }
        let request = builder.build().map_err(|err| chat_error(err, *emitted))?;
        let chat = self.client.chat();
        let mut stream = tokio::select! {
            _ = cancel.cancelled() => return Err(ChatError::interrupted()),
            result = tokio::time::timeout(STREAM_REQUEST_TIMEOUT, chat.create_stream(request)) => {
                match result {
                    Ok(result) => result.map_err(|err| chat_error(err, *emitted))?,
                    Err(_) => {
                        return Err(ChatError {
                            kind: ChatErrorKind::Timeout,
                            message: "等待模型响应超时（120s）".to_string(),
                            status: None,
                            emitted: *emitted,
                        });
                    }
                }
            },
        };

        let mut text = String::new();
        let mut calls: Vec<PartialCall> = Vec::new();
        let mut usage: Option<TokenUsage> = None;
        let mut finish_reason: Option<async_openai::types::chat::FinishReason> = None;

        loop {
            tokio::select! {
                _ = cancel.cancelled() => return Err(ChatError::interrupted()),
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
                                let delta = choice.delta;
                                if let Some(content) = delta.content
                                    && !content.is_empty()
                                {
                                    text.push_str(&content);
                                    *emitted = true;
                                    on_text(&content);
                                }
                                if let Some(tool_calls) = delta.tool_calls {
                                    for tool_call in tool_calls {
                                        *emitted = true;
                                        let index = tool_call.index as usize;
                                        while calls.len() <= index {
                                            calls.push(PartialCall::default());
                                        }
                                        let target = &mut calls[index];
                                        if let Some(id) = tool_call.id {
                                            target.id = id;
                                        }
                                        if let Some(function) = tool_call.function {
                                            if let Some(name) = function.name {
                                                target.name.push_str(&name);
                                            }
                                            if let Some(arguments) = function.arguments {
                                                target.arguments.push_str(&arguments);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        Ok(Some(Err(err))) => {
                            return Err(chat_error(err, *emitted));
                        }
                        Ok(None) => break,
                        Err(_) => {
                            return Err(ChatError {
                                kind: ChatErrorKind::Timeout,
                                message: "模型流空闲超时（180s）".to_string(),
                                status: None,
                                emitted: *emitted,
                            });
                        }
                    }
                }
            }
        }

        let tool_calls_complete = finish_reason
            == Some(async_openai::types::chat::FinishReason::ToolCalls)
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

        Ok(AssistantTurn {
            text,
            tool_calls: calls,
            tool_calls_complete,
            finish_reason: convert_finish_reason(finish_reason),
            usage,
        })
    }

    pub async fn complete(
        &self,
        messages: Vec<ChatCompletionRequestMessage>,
        cancel: &CancellationToken,
    ) -> Result<(String, Option<TokenUsage>), ChatError> {
        if cancel.is_cancelled() {
            return Err(ChatError::interrupted());
        }
        let request = CreateChatCompletionRequestArgs::default()
            .model(self.model.clone())
            .messages(messages)
            .build()
            .map_err(|err| chat_error(err, false))?;

        let chat = self.client.chat();
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(ChatError::interrupted()),
            result = tokio::time::timeout(COMPLETE_TIMEOUT, chat.create(request)) => {
                match result {
                    Ok(result) => result.map_err(|err| chat_error(err, false))?,
                    Err(_) => {
                        return Err(ChatError {
                            kind: ChatErrorKind::Timeout,
                            message: "模型请求超时（180s）".to_string(),
                            status: None,
                            emitted: false,
                        });
                    }
                }
            }
        };
        let text = response
            .choices
            .first()
            .and_then(|choice| choice.message.content.clone())
            .unwrap_or_default();
        let usage = response.usage.as_ref().map(usage_from_openai);
        Ok((text, usage))
    }
}

fn usage_from_openai(raw: &CompletionUsage) -> TokenUsage {
    TokenUsage::from_openai(raw)
}

fn convert_finish_reason(reason: Option<async_openai::types::chat::FinishReason>) -> FinishReason {
    match reason {
        Some(async_openai::types::chat::FinishReason::Stop) => FinishReason::Stop,
        Some(async_openai::types::chat::FinishReason::Length) => FinishReason::Length,
        Some(async_openai::types::chat::FinishReason::ToolCalls) => FinishReason::ToolCalls,
        Some(async_openai::types::chat::FinishReason::ContentFilter) => FinishReason::ContentFilter,
        Some(async_openai::types::chat::FinishReason::FunctionCall) => FinishReason::FunctionCall,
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

fn rejects_reasoning_effort(err: &ChatError) -> bool {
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

fn rejects_stream_options(err: &ChatError) -> bool {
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

pub fn system_message(text: impl Into<String>) -> ChatCompletionRequestMessage {
    ChatCompletionRequestMessage::System(ChatCompletionRequestSystemMessage {
        content: ChatCompletionRequestSystemMessageContent::Text(text.into()),
        name: None,
    })
}

pub fn user_message(text: impl Into<String>) -> ChatCompletionRequestMessage {
    ChatCompletionRequestMessage::User(ChatCompletionRequestUserMessage {
        content: ChatCompletionRequestUserMessageContent::Text(text.into()),
        name: None,
    })
}

pub fn user_message_with_images(
    text: impl Into<String>,
    images: &[ImageData],
) -> ChatCompletionRequestMessage {
    let images = images.iter().collect::<Vec<_>>();
    user_message_with_image_refs(text, &images)
}

/// Same as [`user_message_with_images`] over borrowed images, so a caller that
/// already holds the pixels (a replay cache) never copies them to build a part.
pub fn user_message_with_image_refs(
    text: impl Into<String>,
    images: &[&ImageData],
) -> ChatCompletionRequestMessage {
    if images.is_empty() {
        return user_message(text);
    }

    let mut parts = Vec::with_capacity(images.len() + 1);
    parts.push(ChatCompletionRequestUserMessageContentPart::Text(
        ChatCompletionRequestMessageContentPartText {
            text: text.into(),
            prompt_cache_breakpoint: None,
        },
    ));
    for image in images {
        let encoded = base64::engine::general_purpose::STANDARD.encode(&image.data);
        parts.push(ChatCompletionRequestUserMessageContentPart::ImageUrl(
            ChatCompletionRequestMessageContentPartImage {
                image_url: ImageUrl {
                    url: format!("data:{};base64,{}", image.mime, encoded),
                    detail: None,
                },
                prompt_cache_breakpoint: None,
            },
        ));
    }

    ChatCompletionRequestMessage::User(ChatCompletionRequestUserMessage {
        content: ChatCompletionRequestUserMessageContent::Array(parts),
        name: None,
    })
}

pub fn assistant_message(text: impl Into<String>) -> ChatCompletionRequestMessage {
    ChatCompletionRequestMessage::Assistant(ChatCompletionRequestAssistantMessage {
        content: Some(ChatCompletionRequestAssistantMessageContent::Text(
            text.into(),
        )),
        ..Default::default()
    })
}

pub fn assistant_tool_calls_message(
    text: &str,
    calls: &[ToolCall],
) -> ChatCompletionRequestMessage {
    let tool_calls = calls
        .iter()
        .map(|call| {
            ChatCompletionMessageToolCalls::Function(ChatCompletionMessageToolCall {
                id: call.id.clone(),
                function: FunctionCall {
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                },
            })
        })
        .collect();

    ChatCompletionRequestMessage::Assistant(ChatCompletionRequestAssistantMessage {
        content: if text.is_empty() {
            None
        } else {
            Some(ChatCompletionRequestAssistantMessageContent::Text(
                text.to_string(),
            ))
        },
        tool_calls: Some(tool_calls),
        ..Default::default()
    })
}

pub fn tool_message(tool_call_id: &str, content: &str) -> ChatCompletionRequestMessage {
    ChatCompletionRequestMessage::Tool(ChatCompletionRequestToolMessage {
        content: ChatCompletionRequestToolMessageContent::Text(content.to_string()),
        tool_call_id: tool_call_id.to_string(),
    })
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
        };
        assert!(timeout.is_retryable());
    }

    #[test]
    fn stream_options_request_asks_for_usage() {
        let request = CreateChatCompletionRequestArgs::default()
            .model("m")
            .messages(vec![user_message("hi")])
            .stream_options(ChatCompletionStreamOptions {
                include_usage: Some(true),
                ..Default::default()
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
                |_| {},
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
        let turn = provider
            .stream_chat(
                vec![user_message("hi")],
                None,
                None,
                Some(ReasoningEffort::High),
                &CancellationToken::new(),
                |_| {},
                |_| {},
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
                |_| {},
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
                |_| {},
            )
            .await
            .unwrap();
        assert_eq!(turn.text, "working");
        assert!(!turn.tool_calls_complete);
        assert_eq!(turn.finish_reason, FinishReason::Length);
        assert_eq!(turn.tool_calls.len(), 1);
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
                |_| {},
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
                |_| {},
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
            let body = r#"{"id":"x","object":"chat.completion","created":0,"model":"m","choices":[{"index":0,"message":{"role":"assistant","content":"summary"},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":3,"total_tokens":8}}"#;
            let response = response("200 OK", "application/json", body);
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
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
