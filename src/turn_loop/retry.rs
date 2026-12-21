use openai_dive::v1::resources::chat::ChatMessage;
use openai_dive::v1::resources::shared::ReasoningEffort;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

use crate::compression::{self, CompactionPhase};
use crate::provider::{AssistantTurn, ChatError, ChatErrorKind, Provider};
use crate::usage::TokenUsage;

use super::{TurnContext, TurnState};

pub(crate) const MAX_API_ATTEMPTS: u32 = 3;
const RETRY_BASE_MS: u64 = 500;
const RETRY_MAX_MS: u64 = 8_000;
const RETRY_AFTER_MAX_MS: u64 = 120_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Decision {
    Retry { delay_ms: u64, reason: String },
    CompactThenRetry,
    Fail { reason: String },
}

/// Classify one failed request. `attempt` is 1-based and counts attempts so
/// far; `attempt >= MAX_API_ATTEMPTS` means no retries remain.
pub(crate) fn decide(err: &ChatError, attempt: u32) -> Decision {
    if err.kind == ChatErrorKind::Interrupted {
        return Decision::Fail {
            reason: "interrupted".to_string(),
        };
    }
    if err.emitted {
        return Decision::Fail {
            reason: "stream_failed_after_output".to_string(),
        };
    }
    if attempt >= MAX_API_ATTEMPTS {
        return Decision::Fail {
            reason: kind_reason(err),
        };
    }
    match err.kind {
        ChatErrorKind::Interrupted => Decision::Fail {
            reason: "interrupted".to_string(),
        },
        ChatErrorKind::Timeout | ChatErrorKind::Transport | ChatErrorKind::Stream => {
            Decision::Retry {
                delay_ms: backoff_ms(attempt),
                reason: kind_reason(err),
            }
        }
        ChatErrorKind::Api => match err.status {
            Some(429) => {
                if let Some(seconds) = retry_after_seconds(&err.message) {
                    let delay = seconds.saturating_mul(1_000);
                    if delay > RETRY_AFTER_MAX_MS {
                        Decision::Fail {
                            reason: "rate_limited".to_string(),
                        }
                    } else {
                        Decision::Retry {
                            delay_ms: delay,
                            reason: "rate_limited".to_string(),
                        }
                    }
                } else {
                    Decision::Retry {
                        delay_ms: backoff_ms(attempt),
                        reason: "rate_limited".to_string(),
                    }
                }
            }
            Some(status) if (500..600).contains(&status) => Decision::Retry {
                delay_ms: backoff_ms(attempt),
                reason: "server_error".to_string(),
            },
            Some(400) | Some(413) if is_context_overflow(&err.message) => {
                Decision::CompactThenRetry
            }
            Some(401) | Some(403) => Decision::Fail {
                reason: "auth_error".to_string(),
            },
            _ => Decision::Fail {
                reason: "api_error".to_string(),
            },
        },
        ChatErrorKind::Unknown => Decision::Fail {
            reason: "api_error".to_string(),
        },
    }
}

fn kind_reason(err: &ChatError) -> String {
    match err.kind {
        ChatErrorKind::Timeout => "timeout".to_string(),
        ChatErrorKind::Transport => "transport".to_string(),
        ChatErrorKind::Stream => "stream_error".to_string(),
        ChatErrorKind::Api => match err.status {
            Some(429) => "rate_limited".to_string(),
            Some(status) if (500..600).contains(&status) => "server_error".to_string(),
            _ => "api_error".to_string(),
        },
        ChatErrorKind::Interrupted => "interrupted".to_string(),
        ChatErrorKind::Unknown => "api_error".to_string(),
    }
}

/// Exponential backoff with sub-250ms jitter derived from the clock.
pub(crate) fn backoff_ms(attempt: u32) -> u64 {
    let exponent = attempt.saturating_sub(1).min(10);
    let base = RETRY_BASE_MS
        .saturating_mul(1u64 << exponent)
        .min(RETRY_MAX_MS);
    let jitter = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::from(elapsed.subsec_nanos()) % 251)
        .unwrap_or(0);
    base.saturating_add(jitter)
}

/// Sleep unless the turn is cancelled. Returns false when cancelled.
pub(crate) async fn sleep_or_cancel(cancel: &CancellationToken, delay_ms: u64) -> bool {
    tokio::select! {
        _ = cancel.cancelled() => false,
        _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => true,
    }
}

pub(crate) fn retry_after_seconds(message: &str) -> Option<u64> {
    let lower = message.to_ascii_lowercase();
    let position = lower.find("retry after")?;
    let rest = message[position + "retry after".len()..].trim_start();
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let seconds = digits.parse::<u64>().ok()?;
    let after = rest[digits.len()..].trim_start();
    after.starts_with('s').then_some(seconds)
}

pub(crate) fn is_context_overflow(message: &str) -> bool {
    let lower = message.to_lowercase();
    [
        "context length",
        "maximum context",
        "too many tokens",
        "context_length_exceeded",
        // Anthropic: "prompt is too long: 213765 tokens > 200000 maximum"
        "prompt is too long",
        // Google: "The input token count (300000) exceeds the maximum number of tokens allowed"
        "exceed the maximum number of tokens",
        "exceeds the maximum number of tokens",
        "input is too long",
        "exceeds the context window",
        "context window exceeded",
        // OpenAI's assistant hint on an over-long request.
        "reduce the length of the messages",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

pub(crate) type RebuildFuture =
    Pin<Box<dyn Future<Output = anyhow::Result<Vec<ChatMessage>>> + Send>>;

/// One retrying stream request. The caller supplies `rebuild` so a forced
/// compression can rebuild the message list from the new history.
#[expect(
    clippy::too_many_arguments,
    reason = "internal helper; a parameter struct would only rename the same values without a second call site to justify it"
)]
pub(crate) async fn stream_with_retry<F, G, R>(
    ctx: &TurnContext,
    state: &mut TurnState,
    provider: &Provider,
    messages: Vec<ChatMessage>,
    tools: Option<Arc<crate::daemon::ToolPayload>>,
    max_tokens: Option<u32>,
    // Rough size of the per-round hint appended to the rebuilt messages.
    hint_tokens: usize,
    reasoning: Option<ReasoningEffort>,
    cancel: &CancellationToken,
    mut rebuild: R,
    mut on_text: F,
    mut on_reasoning: G,
) -> Result<AssistantTurn, ChatError>
where
    F: FnMut(&str),
    G: FnMut(&str, crate::reasoning::ReasoningCarrier),
    R: FnMut() -> RebuildFuture,
{
    let mut messages = messages;
    let tool_tokens = tools.as_ref().map(|payload| payload.tokens).unwrap_or(0);
    let mut attempt = 1;
    loop {
        if cancel.is_cancelled() {
            return Err(ChatError::interrupted());
        }
        super::emit(
            ctx,
            crate::turn::TurnEvent::ModelWaiting {
                turn_id: ctx.turn_id.clone(),
            },
        );
        let activity = state.activity.clone();
        let result = {
            let round_text = &mut state.round_text;
            let round_reasoning = &mut state.round_reasoning;
            let round_reasoning_carrier = &mut state.round_reasoning_carrier;
            let on_text_ref = &mut on_text;
            let on_reasoning_ref = &mut on_reasoning;
            let text_activity = activity.clone();
            let reasoning_activity = activity.clone();
            // `messages` is moved into the request builder: the first attempt
            // never clones the transcript. A retry asks `rebuild` for a fresh
            // list (the session history is unchanged unless compaction ran).
            provider
                .stream_chat(
                    messages,
                    tools
                        .as_ref()
                        .map(|payload| Arc::clone(&payload.definitions)),
                    max_tokens,
                    reasoning.clone(),
                    cancel,
                    move |delta| {
                        round_text.push_str(delta);
                        *text_activity.lock().expect("lock poisoned") = std::time::Instant::now();
                        on_text_ref(delta);
                    },
                    move |delta, carrier| {
                        round_reasoning.push_str(delta);
                        if round_reasoning_carrier.is_none() {
                            *round_reasoning_carrier = Some(carrier);
                        }
                        *reasoning_activity.lock().expect("lock poisoned") =
                            std::time::Instant::now();
                        on_reasoning_ref(delta, carrier);
                    },
                )
                .await
        };
        let err = match result {
            Ok(turn) => return Ok(turn),
            Err(err) => err,
        };
        // The attempt consumed tokens even though it failed; bill what the
        // provider reported before deciding whether to retry it.
        if let Some(usage) = err.usage {
            super::accounting::record_error_usage(ctx, state, usage).await;
        }

        // Endpoint-proven rejections: drop the parameter and resend once.
        if !err.emitted && attempt < MAX_API_ATTEMPTS {
            let rejection = if reasoning.is_some()
                && !provider.reasoning_unsupported()
                && crate::provider::rejects_reasoning_effort(&err)
            {
                provider.mark_reasoning_unsupported();
                true
            } else if !provider.stream_options_unsupported()
                && crate::provider::rejects_stream_options(&err)
            {
                provider.mark_stream_options_unsupported();
                true
            } else {
                false
            };
            if rejection {
                match rebuild().await {
                    Ok(fresh) => messages = fresh,
                    Err(rebuild_err) => {
                        log::warn!("参数被拒后重建消息失败: {rebuild_err:#}");
                        return Err(err);
                    }
                }
                attempt += 1;
                continue;
            }
        }

        match decide(&err, attempt) {
            Decision::Fail { reason } => {
                log::warn!(
                    "模型请求失败（{reason}）: session={} turn={} model={} attempt={}/{MAX_API_ATTEMPTS} emitted={} status={:?}: {err}",
                    ctx.session.id,
                    ctx.turn_id,
                    ctx.session.model(),
                    attempt,
                    err.emitted,
                    err.status,
                );
                return Err(err);
            }
            Decision::Retry { delay_ms, reason } => {
                log::warn!(
                    "模型请求重试: session={} turn={} model={} attempt={}/{} delay_ms={delay_ms} reason={reason} status={:?} emitted={}",
                    ctx.session.id,
                    ctx.turn_id,
                    ctx.session.model(),
                    attempt,
                    MAX_API_ATTEMPTS,
                    err.status,
                    err.emitted,
                );
                super::emit(
                    ctx,
                    crate::turn::TurnEvent::Retrying {
                        turn_id: ctx.turn_id.clone(),
                        attempt: attempt + 1,
                        max_attempts: MAX_API_ATTEMPTS,
                        delay_ms,
                        reason,
                    },
                );
                if !sleep_or_cancel(cancel, delay_ms).await {
                    return Err(ChatError::interrupted());
                }
                match rebuild().await {
                    Ok(fresh) => messages = fresh,
                    Err(rebuild_err) => {
                        log::warn!("重试前重建消息失败: {rebuild_err:#}");
                        return Err(err);
                    }
                }
                attempt += 1;
            }
            Decision::CompactThenRetry => {
                let history = ctx.session.messages_snapshot();
                let system_prompt = crate::prompt::request_system_prompt(
                    ctx.session.system_prompt(),
                    ctx.input.origin.as_ref(),
                    ctx.session.cron(),
                );
                let tokens = state.budget(&history, &system_prompt, tool_tokens);
                let window = compression::window_budget(&ctx.state, max_tokens);
                let outcome = compression::maybe_compress(compression::CompressionRequest {
                    state: &ctx.state,
                    session: &ctx.session,
                    cancel,
                    phase: CompactionPhase::PreApi,
                    force: true,
                    attempt,
                    max_attempts: MAX_API_ATTEMPTS,
                    tokens,
                    history: &history,
                    tool_tokens,
                    events: &ctx.events,
                    turn_id: Some(&ctx.turn_id),
                })
                .await;
                match outcome {
                    Ok(outcome) if outcome.compressed => {
                        super::record_compaction_usage(ctx, state, &outcome).await;
                        state.compression_attempts += 1;
                        state.usage_anchor = None;
                        if let Err(clear_err) = ctx
                            .session
                            .clear_usage_anchor(ctx.state.sessions.store())
                            .await
                        {
                            log::warn!("清除 usage anchor 失败: {clear_err:#}");
                        }
                        // `after_tokens` is measured from the bare session
                        // prompt; the rebuilt request also carries the
                        // request-only platform note.
                        let note_tokens = crate::prompt::platform_note(
                            ctx.input.origin.as_ref(),
                            ctx.session.cron(),
                        )
                        .map_or(0, crate::compress::estimate_tokens_rough);
                        if outcome
                            .after_tokens
                            .saturating_add(hint_tokens)
                            .saturating_add(note_tokens)
                            > window
                        {
                            // The provider already rejected this request and the
                            // summary did not get it under the window: resending
                            // would spend one more doomed round trip.
                            log::warn!(
                                "压缩后仍超窗口，停止重试: {tokens} -> {} + hint {hint_tokens} + note {note_tokens} (可用 {window})",
                                outcome.after_tokens
                            );
                            return Err(err);
                        }
                        match rebuild().await {
                            Ok(fresh) => messages = fresh,
                            Err(rebuild_err) => {
                                log::warn!("压缩后重建消息失败: {rebuild_err:#}");
                                return Err(err);
                            }
                        }
                        attempt += 1;
                    }
                    Ok(_) => return Err(err),
                    Err(compress_err) => {
                        log::warn!("强制压缩失败: {compress_err:#}");
                        return Err(err);
                    }
                }
            }
        }
    }
}

pub(crate) async fn complete_turn_with_retry(
    provider: &Provider,
    messages: Vec<ChatMessage>,
    cancel: &CancellationToken,
) -> Result<AssistantTurn, ChatError> {
    let mut attempt = 1;
    loop {
        if cancel.is_cancelled() {
            return Err(ChatError::interrupted());
        }
        match provider.complete_turn(messages.clone(), cancel).await {
            Ok(value) => return Ok(value),
            Err(mut err) => {
                // Compaction and vision discard any partial completion, so
                // output already streamed from a failed attempt is not
                // duplicate output: retrying is safe here. The main turn keeps
                // the strict `emitted` policy in `decide`.
                err.emitted = false;
                if !provider.stream_options_unsupported()
                    && crate::provider::rejects_stream_options(&err)
                {
                    provider.mark_stream_options_unsupported();
                    attempt += 1;
                    continue;
                }
                match decide(&err, attempt) {
                    Decision::Retry { delay_ms, .. } => {
                        if !sleep_or_cancel(cancel, delay_ms).await {
                            return Err(ChatError::interrupted());
                        }
                        attempt += 1;
                    }
                    Decision::CompactThenRetry | Decision::Fail { .. } => return Err(err),
                }
            }
        }
    }
}

pub(crate) async fn complete_with_retry(
    provider: &Provider,
    messages: Vec<ChatMessage>,
    cancel: &CancellationToken,
) -> Result<(String, Option<TokenUsage>), ChatError> {
    let turn = complete_turn_with_retry(provider, messages, cancel).await?;
    Ok((turn.text, turn.usage))
}

/// Budget summaries must never emit tool calls; `complete` already has no tools.
pub(crate) async fn complete_without_tools(
    provider: &Provider,
    messages: Vec<ChatMessage>,
    cancel: &CancellationToken,
) -> Result<(String, Option<TokenUsage>), ChatError> {
    complete_with_retry(provider, messages, cancel).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api(status: u16, message: &str) -> ChatError {
        ChatError {
            kind: ChatErrorKind::Api,
            message: message.to_string(),
            status: Some(status),
            emitted: false,
            usage: None,
        }
    }

    #[test]
    fn retries_rate_limits_with_retry_after() {
        assert_eq!(
            decide(&api(429, "Rate limit exceeded; Retry after 1s"), 1),
            Decision::Retry {
                delay_ms: 1_000,
                reason: "rate_limited".to_string()
            }
        );
        assert_eq!(
            decide(&api(429, "retry after 600 s"), 1),
            Decision::Fail {
                reason: "rate_limited".to_string()
            }
        );
    }

    #[test]
    fn retries_server_errors_and_stops_at_the_attempt_cap() {
        assert!(matches!(
            decide(&api(500, "boom"), 1),
            Decision::Retry { .. }
        ));
        assert_eq!(
            decide(&api(500, "boom"), MAX_API_ATTEMPTS),
            Decision::Fail {
                reason: "server_error".to_string()
            }
        );
    }

    #[test]
    fn auth_errors_are_fatal() {
        assert_eq!(
            decide(&api(401, "bad key"), 1),
            Decision::Fail {
                reason: "auth_error".to_string()
            }
        );
        assert_eq!(
            decide(&api(403, "forbidden"), 1),
            Decision::Fail {
                reason: "auth_error".to_string()
            }
        );
    }

    #[test]
    fn context_overflow_compacts_then_retries() {
        assert_eq!(
            decide(
                &api(400, "This model's maximum context length is 8192 tokens"),
                1
            ),
            Decision::CompactThenRetry
        );
    }

    #[test]
    fn provider_context_shapes_are_recognized() {
        for message in [
            "prompt is too long: 213765 tokens > 200000 maximum",
            "The input token count (300000) exceeds the maximum number of tokens allowed (128000).",
            "Input is too long for requested model.",
            "This model's maximum context length is 8192 tokens. However, your messages resulted in 9000 tokens.",
            "Please reduce the length of the messages.",
            "request exceeds the context window",
        ] {
            assert!(is_context_overflow(message), "{message}");
        }
        // Output-cap rejections need a smaller max_tokens, not compaction.
        assert!(!is_context_overflow(
            "max_tokens is too large: 65536. This model supports at most 32768 completion tokens."
        ));
        assert!(!is_context_overflow("invalid_request_error: unknown field"));
    }

    #[test]
    fn emitted_streams_are_never_retried() {
        let mut err = api(500, "boom");
        err.emitted = true;
        assert_eq!(
            decide(&err, 1),
            Decision::Fail {
                reason: "stream_failed_after_output".to_string()
            }
        );
    }

    #[test]
    fn interruption_is_fatal() {
        assert_eq!(
            decide(&ChatError::interrupted(), 1),
            Decision::Fail {
                reason: "interrupted".to_string()
            }
        );
    }

    #[test]
    fn retry_after_parser_accepts_common_shapes() {
        assert_eq!(retry_after_seconds("Please retry after 1s"), Some(1));
        assert_eq!(retry_after_seconds("retry after 30 s"), Some(30));
        assert_eq!(retry_after_seconds("retry after soon"), None);
        assert_eq!(retry_after_seconds("no hint"), None);
    }

    #[test]
    fn retry_after_parser_handles_unicode_before_keyword() {
        assert_eq!(retry_after_seconds("İ retry after 5s"), Some(5));
        assert_eq!(retry_after_seconds("İİ retry after 30s"), Some(30));
        assert_eq!(retry_after_seconds("İ retry after中"), None);
    }

    #[test]
    fn backoff_grows_and_caps() {
        assert!(backoff_ms(1) >= 500);
        assert!(backoff_ms(2) >= 1_000);
        assert!(backoff_ms(10) <= 8_250);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn complete_retries_after_partial_output() {
        use crate::config::Config;
        use crate::provider::{Provider, user_message};
        use crate::turn_loop::test_support::{chunk, spawn, sse, stop_stream, text_stream};

        // The first attempt streams content but never names a finish reason, so
        // the provider reports a stream error with `emitted` set. `complete`
        // discards partial output, so the retry must still happen.
        let partial = sse(&[&chunk("{\"content\":\"half\"}", "null")]);
        let mut server = spawn(vec![
            stop_stream(&partial),
            stop_stream(&text_stream("summary")),
        ])
        .await;
        let config = Config {
            api_base: format!("http://127.0.0.1:{}/v1", server.port),
            api_key: "test".to_string(),
            model: "m".to_string(),
            ..Config::default()
        };
        let provider = Provider::new(&config, "m");

        let (text, _) = complete_with_retry(
            &provider,
            vec![user_message("summarize")],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(text, "summary");
        assert!(server.requests.recv().await.is_some(), "first attempt");
        assert!(server.requests.recv().await.is_some(), "retry");
    }
}
