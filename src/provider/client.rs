use futures::StreamExt;
use openai_dive::v1::api::Client;
use openai_dive::v1::resources::chat::{
    ChatCompletionParametersBuilder, ChatCompletionStreamOptions, ChatCompletionTool, ChatMessage,
    DeltaChatMessage,
};
use openai_dive::v1::resources::shared::{FinishReason as DiveFinishReason, ReasoningEffort};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::config::Config;
use crate::reasoning::ReasoningCarrier;
use crate::usage::TokenUsage;

use super::errors::{ChatError, ChatErrorKind, chat_error};
use super::types::{
    AssistantTurn, PartialCall, ToolCall, apply_delta, convert_finish_reason, tool_arguments_valid,
    usage_from_openai, uses_max_completion_tokens,
};
use super::{CLIENT_ID, CLIENT_ID_HEADER};

const STREAM_FIRST_CHUNK_TIMEOUT: Duration = Duration::from_secs(120);
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(180);
/// After a finish_reason chunk, give the provider a brief grace period to send
/// the trailing usage chunk / [DONE], then finish without waiting for EOF.
#[cfg(not(test))]
const STREAM_FINISH_GRACE: Duration = Duration::from_secs(2);
// Tests use a local server that already buffered the trailing chunks, so a
// short grace keeps the finish-without-[DONE] test from idling for seconds.
#[cfg(test)]
const STREAM_FINISH_GRACE: Duration = Duration::from_millis(300);

/// Why a stream stopped. Mirrors the OpenAI wire values plus a catch-all.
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
        client.add_header(CLIENT_ID_HEADER, CLIENT_ID);
        client.add_header("User-Agent", CLIENT_ID);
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
    #[expect(
        clippy::too_many_arguments,
        reason = "internal helper; a parameter struct would only rename the same values without a second call site to justify it"
    )]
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
        log::info!(
            "模型端点拒绝 reasoning_effort，后续请求不再携带该字段: model={}",
            self.model
        );
    }

    pub(crate) fn stream_options_unsupported(&self) -> bool {
        self.stream_options_unsupported.load(Ordering::Relaxed)
    }

    pub(crate) fn mark_stream_options_unsupported(&self) {
        self.stream_options_unsupported
            .store(true, Ordering::Relaxed);
        log::info!(
            "模型端点拒绝 stream_options，后续请求不再携带该字段: model={}",
            self.model
        );
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal helper; a parameter struct would only rename the same values without a second call site to justify it"
    )]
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
        let reasoning_label = reasoning
            .as_ref()
            .map_or_else(|| "-".to_string(), |value| format!("{value:?}"));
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
        let tool_count = tools.map_or(0, |tools| tools.len());
        let message_count = parameters.messages.len();
        log::info!(
            "模型请求: 模型={} 消息数={} 工具数={} 最大输出={} 思考强度={}",
            self.model,
            message_count,
            tool_count,
            max_tokens.map_or_else(|| "-".to_string(), |value| value.to_string()),
            reasoning_label,
        );
        log::info!(
            "模型请求消息: 模型={} 角色分布={}",
            self.model,
            summarize_roles(&parameters.messages),
        );
        let chat = self.client.chat();
        // openai_dive's `create_stream` only spawns the eventsource reader and
        // returns immediately, so the real wait for connection/headers/first
        // token happens in `stream.next()` below.
        let mut stream = tokio::select! {
            _ = cancel.cancelled() => return Err(ChatError::interrupted()),
            result = chat.create_stream(parameters) => {
                result.map_err(|err| chat_error(err, *emitted))?
            }
        };

        let mut text = String::new();
        let mut reasoning_text = String::new();
        let mut reasoning_carrier: Option<ReasoningCarrier> = None;
        let mut calls: Vec<PartialCall> = Vec::new();
        let mut usage: Option<TokenUsage> = None;
        let mut finish_reason: Option<DiveFinishReason> = None;
        let mut first_chunk = true;
        let mut finish_deadline: Option<std::time::Instant> = None;

        loop {
            tokio::select! {
                _ = cancel.cancelled() => return Err(ChatError {
                    kind: ChatErrorKind::Interrupted,
                    message: "对话已中断".to_string(),
                    status: None,
                    emitted: *emitted,
                    usage,
                }),
                item = async {
                    if let Some(deadline) = finish_deadline {
                        tokio::time::timeout_at(
                            tokio::time::Instant::from_std(deadline),
                            stream.next(),
                        )
                        .await
                    } else if first_chunk {
                        tokio::time::timeout(STREAM_FIRST_CHUNK_TIMEOUT, stream.next()).await
                    } else {
                        tokio::time::timeout(STREAM_IDLE_TIMEOUT, stream.next()).await
                    }
                } => {
                    match item {
                        Ok(Some(Ok(chunk))) => {
                            first_chunk = false;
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
                            if finish_reason.is_some() && finish_deadline.is_none() {
                                finish_deadline = Some(
                                    std::time::Instant::now() + STREAM_FINISH_GRACE,
                                );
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
                            // The finish_reason chunk already completed the
                            // response; a provider that keeps the SSE socket
                            // open without [DONE] must not hang the turn for
                            // the full idle timeout.
                            if finish_reason.is_some() {
                                log::info!(
                                    "模型流在结束标记后未关闭，按完成处理: 模型={} 文本字符={} 思考字符={} 工具调用数={}",
                                    self.model,
                                    text.chars().count(),
                                    reasoning_text.chars().count(),
                                    calls.len(),
                                );
                                break;
                            }
                            if first_chunk {
                                log::warn!(
                                    "模型请求超时: 模型={} 阶段=响应 已等待毫秒={} 已输出={emitted}",
                                    self.model,
                                    STREAM_FIRST_CHUNK_TIMEOUT.as_millis(),
                                );
                                return Err(ChatError {
                                    kind: ChatErrorKind::Timeout,
                                    message: format!(
                                        "等待模型响应超时（{}s）",
                                        STREAM_FIRST_CHUNK_TIMEOUT.as_secs()
                                    ),
                                    status: None,
                                    emitted: *emitted,
                                    usage,
                                });
                            }
                            log::warn!(
                                "模型流空闲超时: 模型={} 空闲毫秒={} 已输出={emitted} 文本字符={} 思考字符={} 工具调用数={}",
                                self.model,
                                STREAM_IDLE_TIMEOUT.as_millis(),
                                text.chars().count(),
                                reasoning_text.chars().count(),
                                calls.len(),
                            );
                            return Err(ChatError {
                                kind: ChatErrorKind::Timeout,
                                message: format!(
                                    "模型流空闲超时（{}s）",
                                    STREAM_IDLE_TIMEOUT.as_secs()
                                ),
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
        // turn instead of executing half-written arguments.
        if finish_reason.is_none() && !calls.iter().any(|call| !call.name.is_empty()) {
            log::warn!(
                "模型流在 finish_reason 前结束: 模型={} 已输出={emitted} 文本字符={} 思考字符={} 工具调用数={}",
                self.model,
                text.chars().count(),
                reasoning_text.chars().count(),
                calls.len(),
            );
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
        let finish_label = finish_reason
            .as_ref()
            .map_or_else(|| "none".to_string(), |reason| format!("{reason:?}"));
        log::info!(
            "模型响应: 模型={} 结束原因={} 文本字符={} 思考字符={} 工具调用数={} 工具名={} 用量={}",
            self.model,
            finish_label,
            text.chars().count(),
            reasoning_text.chars().count(),
            calls.len(),
            calls
                .iter()
                .map(|call| call.name.as_str())
                .collect::<Vec<_>>()
                .join(","),
            usage.map_or_else(
                || "none".to_string(),
                |usage| format!(
                    "prompt={} completion={} cached={} reasoning={}",
                    usage.prompt_tokens,
                    usage.completion_tokens,
                    usage.cached_tokens,
                    usage.reasoning_tokens,
                )
            ),
        );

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

fn summarize_roles(messages: &[ChatMessage]) -> String {
    let mut user = 0usize;
    let mut assistant = 0usize;
    let mut tool = 0usize;
    let mut system = 0usize;
    for message in messages {
        match message {
            ChatMessage::System { .. } => system += 1,
            ChatMessage::User { .. } => user += 1,
            ChatMessage::Assistant { .. } => assistant += 1,
            ChatMessage::Tool { .. } => tool += 1,
            _ => {}
        }
    }
    format!("system={system} user={user} assistant={assistant} tool={tool}")
}
