use openai_dive::v1::resources::chat::ChatMessage;
use openai_dive::v1::resources::shared::ReasoningEffort;
use regex::Regex;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

use crate::compression::{self, CompactionPhase};
use crate::provider::{AssistantTurn, ChatError, ChatErrorKind, Provider};
use crate::usage::TokenUsage;

use super::{TurnContext, TurnState};

/// Total attempts, including the initial request. Four retries with the
/// jittered exponential ladder below cover roughly fifteen seconds of a
/// provider outage before the turn gives up and leaves manual retry to the UI.
pub(crate) const MAX_API_ATTEMPTS: u32 = 5;
const RETRY_BASE_MS: u64 = 1_000;
const RETRY_MAX_MS: u64 = 30_000;
const RETRY_AFTER_MAX_MS: u64 = 120_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Decision {
    Retry { delay_ms: u64, reason: String },
    CompactThenRetry,
    Fail { reason: String },
}

const RATE_LIMIT_NEEDLES: &[&str] = &[
    "rate limit",
    "rate_limit",
    "rate-limit",
    "too many requests",
    "too many concurrent",
    "requests per minute",
    "tokens per minute",
    "请求过于频繁",
    "频率限制",
    "限流",
];

/// Text evidence that an error is a transient provider/gateway failure, even
/// when a proxy wrapped it in a 400/404/422 response or the transport lost the
/// HTTP status entirely. Mirrors the retry-evidence approach used by OpenClaw
/// and Hermes.
const TRANSIENT_ERROR_NEEDLES: &[&str] = &[
    "overloaded",
    "temporarily unavailable",
    "temporarily overloaded",
    "service unavailable",
    "server error",
    "internal server error",
    "internal error",
    "provider returned error",
    "bad gateway",
    "gateway timeout",
    "upstream error",
    "upstream connect",
    "upstream request",
    "upstream timeout",
    "upstream unavailable",
    "connection error",
    "connection reset",
    "connection refused",
    "connection closed",
    "connection lost",
    "connection aborted",
    "network error",
    "socket hang up",
    "other side closed",
    "reset before headers",
    "broken pipe",
    "request timed out",
    "request timeout",
    "read timeout",
    "connect timeout",
    "please try again",
    "try again later",
    "try your request again",
    "please retry your request",
    "you can retry",
    "unexpected eof",
    "unexpected end",
    "stream ended",
    "stream interrupted",
    "stream closed",
    "ended without",
    "incomplete stream",
    "malformed sse",
    "上游",
    "负载",
    "繁忙",
    "请求超时",
];

/// Explicit instructions not to retry (validation/auth failures often append
/// phrases like "do not retry your request").
const NON_RETRYABLE_HINTS: &[&str] = &[
    "do not retry",
    "do not try again",
    "don't retry",
    "don't try again",
    "not retryable",
    "retry is not",
    "won't retry",
];

/// Deterministic validation rejections must not be rescued by a generic word
/// like "timeout" or "invalid_response" appearing in a field name.
const VALIDATION_HINTS: &[&str] = &[
    "invalid parameter",
    "invalid_request",
    "unknown field",
    "unrecognized field",
    "unsupported parameter",
    "model not found",
    "model_not_found",
    "invalid api key",
    "invalid_response",
    "invalid response_format",
    "missing required",
];

/// Long-window quota or billing exhaustion: retrying the same request cannot
/// succeed inside an interactive retry budget, so fail fast and let the user
/// switch models or top up.
const QUOTA_NEEDLES: &[&str] = &[
    "insufficient_quota",
    "insufficient quota",
    "exceeded your current quota",
    "insufficient balance",
    "insufficient_balance",
    "credit balance",
    "out of budget",
    "available balance",
    "requests per day",
    "tokens per day",
    "per day",
    "daily limit",
    "weekly limit",
    "monthly limit",
    "usage limit",
    "spend limit",
    "billing hard limit",
    "billing not active",
    "billing_not_active",
    "check your plan and billing",
    // Common Chinese quota/billing messages.
    "余额不足",
    "额度不足",
    "配额不足",
    "配额已用尽",
    "额度已用尽",
    "额度已用完",
    "今日额度",
];

fn is_quota_exhausted(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    // A per-minute throttle can say "quota exceeded" while still being the
    // short-window rate limit that recovers in seconds.
    if lower.contains("per minute")
        || lower.contains("per min")
        || lower.contains("requests per second")
        || lower.contains("tokens per second")
        || lower.contains(" rpm")
        || lower.contains(" tpm")
    {
        return false;
    }
    QUOTA_NEEDLES.iter().any(|needle| lower.contains(needle))
}

fn transient_message_reason(message: &str) -> Option<&'static str> {
    let lower = message.to_ascii_lowercase();
    if NON_RETRYABLE_HINTS
        .iter()
        .any(|needle| lower.contains(needle))
        || VALIDATION_HINTS.iter().any(|needle| lower.contains(needle))
    {
        return None;
    }
    if RATE_LIMIT_NEEDLES
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return Some("rate_limited");
    }
    if TRANSIENT_ERROR_NEEDLES
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return Some("server_error");
    }
    None
}

fn retry_with_hint(err: &ChatError, attempt: u32, reason: &str) -> Decision {
    if let Some(seconds) = retry_after_seconds(&err.message) {
        let delay = seconds.saturating_mul(1_000);
        if delay > RETRY_AFTER_MAX_MS {
            return Decision::Fail {
                reason: reason.to_string(),
            };
        }
        return Decision::Retry {
            // Provider timing is a floor; keep the jittered backoff so short
            // hints do not synchronize retries.
            delay_ms: delay.max(backoff_ms(attempt)),
            reason: reason.to_string(),
        };
    }
    Decision::Retry {
        delay_ms: backoff_ms(attempt),
        reason: reason.to_string(),
    }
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
            let reason = kind_reason(err);
            retry_with_hint(err, attempt, &reason)
        }
        ChatErrorKind::Api => match err.status {
            Some(429) => {
                // A short provider-stated wait wins over quota wording such as
                // "for your subscription"; long quota windows usually fail the
                // cap below or arrive without a usable hint.
                if let Some(seconds) = retry_after_seconds(&err.message) {
                    let delay = seconds.saturating_mul(1_000);
                    if delay > RETRY_AFTER_MAX_MS {
                        return Decision::Fail {
                            reason: "rate_limited".to_string(),
                        };
                    }
                    return Decision::Retry {
                        delay_ms: delay.max(backoff_ms(attempt)),
                        reason: "rate_limited".to_string(),
                    };
                }
                if is_quota_exhausted(&err.message) {
                    return Decision::Fail {
                        reason: "quota_exceeded".to_string(),
                    };
                }
                Decision::Retry {
                    delay_ms: backoff_ms(attempt),
                    reason: "rate_limited".to_string(),
                }
            }
            Some(408) => retry_with_hint(err, attempt, "timeout"),
            Some(409) | Some(425) => retry_with_hint(err, attempt, "server_error"),
            Some(status) if (500..600).contains(&status) => {
                retry_with_hint(err, attempt, "server_error")
            }
            Some(400) | Some(413) if is_context_overflow(&err.message) => {
                Decision::CompactThenRetry
            }
            Some(401) | Some(403) => Decision::Fail {
                reason: "auth_error".to_string(),
            },
            Some(402) => Decision::Fail {
                reason: "quota_exceeded".to_string(),
            },
            _ => {
                if is_quota_exhausted(&err.message) {
                    Decision::Fail {
                        reason: "quota_exceeded".to_string(),
                    }
                } else if let Some(reason) = transient_message_reason(&err.message) {
                    retry_with_hint(err, attempt, reason)
                } else {
                    Decision::Fail {
                        reason: "api_error".to_string(),
                    }
                }
            }
        },
        ChatErrorKind::Unknown => {
            if is_quota_exhausted(&err.message) {
                Decision::Fail {
                    reason: "quota_exceeded".to_string(),
                }
            } else if let Some(reason) = transient_message_reason(&err.message) {
                retry_with_hint(err, attempt, reason)
            } else {
                Decision::Fail {
                    reason: "api_error".to_string(),
                }
            }
        }
    }
}

fn kind_reason(err: &ChatError) -> String {
    match err.kind {
        ChatErrorKind::Timeout => "timeout".to_string(),
        ChatErrorKind::Transport => "transport".to_string(),
        ChatErrorKind::Stream => "stream_error".to_string(),
        ChatErrorKind::Api => match err.status {
            Some(408) => "timeout".to_string(),
            Some(429) => "rate_limited".to_string(),
            Some(401) | Some(403) => "auth_error".to_string(),
            Some(402) => "quota_exceeded".to_string(),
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
    // Retry-path tests exercise the real decision delays in `Decision`/events,
    // but actually sleeping the 1s+2s+4s+8s backoff ladder makes the suite
    // needlessly slow. Cap only the test-time wait.
    #[cfg(test)]
    let delay_ms = delay_ms.min(20);
    tokio::select! {
        _ = cancel.cancelled() => false,
        _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => true,
    }
}

static RETRY_AFTER_FIELD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)retry[_-]?after["']?\s*[:=]\s*["']?(\d+(?:\.\d+)?)"#)
        .expect("valid retry-after field regex")
});
static RETRY_AFTER_KEYWORD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:retry[_\s-]?after|retry\s+in|try\s+again\s+in|please\s+retry\s+in|resets?\s+in|available(?:\s+again)?\s+in)\b\s*[:=]?\s*",
    )
    .expect("valid retry-after keyword regex")
});
static RETRY_AFTER_DURATION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^\s*(\d+(?:\.\d+)?)\s*(milliseconds?|ms|seconds?|secs?|minutes?|mins?|months?|hours?|hrs?|days?|s|m|h|d)",
    )
    .expect("valid retry-after duration regex")
});
static RETRY_AFTER_BARE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(\d+(?:\.\d+)?)\s*(?:$|[^\w])").expect("valid retry-after bare regex")
});

fn unit_seconds(unit: &str) -> f64 {
    match unit.to_ascii_lowercase().as_str() {
        "ms" | "millisecond" | "milliseconds" => 0.001,
        "s" | "sec" | "secs" | "second" | "seconds" => 1.0,
        "m" | "min" | "mins" | "minute" | "minutes" => 60.0,
        "month" | "months" => 30.0 * 86_400.0,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3_600.0,
        "d" | "day" | "days" => 86_400.0,
        _ => 0.0,
    }
}

fn trim_duration_joiners(mut text: &str) -> &str {
    loop {
        let before = text;
        text = text.trim_start_matches([' ', '\t', ',', '\n', '\r']);
        if let Some(head) = text.get(..4)
            && head.eq_ignore_ascii_case("and ")
        {
            text = &text[4..];
            continue;
        }
        if let Some(rest) = text.strip_prefix('&') {
            text = rest;
            continue;
        }
        if text == before {
            break;
        }
    }
    text
}

/// Parse a duration prefix like `30s`, `1.5 seconds`, `6m0s`, `2 hours`.
fn parse_duration_seconds(text: &str) -> Option<f64> {
    let mut rest = text;
    let mut total = 0.0;
    let mut matched = false;
    loop {
        let trimmed = trim_duration_joiners(rest);
        if trimmed.is_empty() {
            break;
        }
        let Some(captures) = RETRY_AFTER_DURATION_RE.captures(trimmed) else {
            break;
        };
        let whole = captures.get(0).expect("duration match has whole capture");
        let value: f64 = captures.get(1)?.as_str().parse().ok()?;
        let unit = captures.get(2)?.as_str();
        total += value * unit_seconds(unit);
        matched = true;
        rest = &trimmed[whole.end()..];
    }
    if matched {
        return Some(total);
    }
    // Bare numbers are accepted only as a complete token (not `30 tokens`).
    RETRY_AFTER_BARE_RE
        .captures(text)
        .and_then(|captures| captures.get(1))
        .and_then(|value| value.as_str().parse::<f64>().ok())
}

pub(crate) fn retry_after_seconds(message: &str) -> Option<u64> {
    if let Some(captures) = RETRY_AFTER_FIELD_RE.captures(message)
        && let Some(value) = captures
            .get(1)
            .and_then(|value| value.as_str().parse::<f64>().ok())
    {
        return Some(value.ceil() as u64);
    }
    for keyword in RETRY_AFTER_KEYWORD_RE.find_iter(message) {
        let rest = &message[keyword.end()..];
        if let Some(seconds) = parse_duration_seconds(rest) {
            return Some(seconds.ceil() as u64);
        }
    }
    None
}

pub(crate) fn is_context_overflow(message: &str) -> bool {
    let lower = message.to_lowercase();
    // "too many tokens requested for max_tokens" is an output-cap rejection,
    // not a prompt overflow. Only exclude messages that tie the phrase to the
    // requested completion budget, not any message mentioning max_tokens.
    let output_cap_rejection = (lower.contains("max_tokens")
        || lower.contains("max_completion_tokens"))
        && lower.contains("requested");
    let too_many_tokens = lower.contains("too many tokens") && !output_cap_rejection;
    too_many_tokens
        || [
            "context length",
            "maximum context",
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
    // Hard cap on streaming provider requests per turn so retries cannot
    // multiply into an unbounded loop. Summary/compaction calls have their own
    // per-call retry cap and are bounded by max_compression_attempts.
    let total_budget = state.max_iterations.saturating_mul(2).max(10);
    loop {
        if cancel.is_cancelled() {
            return Err(ChatError::interrupted());
        }
        if state.total_api_attempts >= total_budget {
            log::warn!(
                "本回合模型请求总数已达上限({total_budget}): 会话={} 回合={}",
                ctx.session.id,
                ctx.turn_id
            );
            return Err(ChatError {
                kind: ChatErrorKind::Unknown,
                message: format!("本回合模型请求总数已达上限（{total_budget}）"),
                status: None,
                emitted: false,
                usage: None,
            });
        }
        state.total_api_attempts = state.total_api_attempts.saturating_add(1);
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
                        *text_activity.lock().expect("lock poisoned") = tokio::time::Instant::now();
                        on_text_ref(delta);
                    },
                    move |delta, carrier| {
                        round_reasoning.push_str(delta);
                        if round_reasoning_carrier.is_none() {
                            *round_reasoning_carrier = Some(carrier);
                        }
                        *reasoning_activity.lock().expect("lock poisoned") =
                            tokio::time::Instant::now();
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
                let max_attempts = ctx.state.config.max_compression_attempts.max(1);
                if state.compression_attempts >= max_attempts {
                    log::warn!(
                        "强制压缩次数已达上限({max_attempts})，停止重试: 会话={} 回合={}",
                        ctx.session.id,
                        ctx.turn_id
                    );
                    return Err(err);
                }
                let history = ctx.session.messages_snapshot();
                let system_prompt = crate::prompt::request_system_prompt(
                    ctx.session.system_prompt(),
                    ctx.input.origin.as_ref(),
                    ctx.session.cron(),
                );
                let tokens = state.budget(&history, &system_prompt, tool_tokens);
                let window = compression::window_budget(&ctx.state, max_tokens);
                // A forced compression waits on a model call with no deltas;
                // keep the turn's inactivity watchdog fed while it runs.
                let _heartbeat = super::compaction::spawn_activity_heartbeat(
                    state.activity.clone(),
                    ctx.cancel.clone(),
                );
                let outcome = compression::maybe_compress(compression::CompressionRequest {
                    state: &ctx.state,
                    session: &ctx.session,
                    cancel,
                    phase: CompactionPhase::PreApi,
                    force: true,
                    attempt: state.compression_attempts,
                    max_attempts,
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
        assert!(matches!(
            decide(&api(429, "Rate limit exceeded; Retry after 1s"), 1),
            Decision::Retry {
                delay_ms,
                reason,
            } if reason == "rate_limited" && (1_000..=1_300).contains(&delay_ms)
        ));
        assert_eq!(
            decide(&api(429, "retry after 600 s"), 1),
            Decision::Fail {
                reason: "rate_limited".to_string()
            }
        );
        assert_eq!(
            decide(
                &api(429, "You exceeded your current quota, insufficient_quota"),
                1
            ),
            Decision::Fail {
                reason: "quota_exceeded".to_string()
            }
        );
    }

    #[test]
    fn transient_provider_and_proxy_errors_are_retried() {
        for (status, message, expected) in [
            (
                400,
                "upstream error: provider returned error, please try again",
                "server_error",
            ),
            (
                404,
                "Service temporarily unavailable, try again later",
                "server_error",
            ),
            (422, "model overloaded", "server_error"),
            (408, "request timed out", "timeout"),
            (409, "conflict", "server_error"),
            (425, "too early", "server_error"),
            (502, "bad gateway", "server_error"),
            (520, "unknown upstream error", "server_error"),
        ] {
            assert!(
                matches!(
                    decide(&api(status, message), 1),
                    Decision::Retry { ref reason, .. } if reason == expected
                ),
                "status={status} message={message}"
            );
        }
        assert!(matches!(
            decide(&api(400, "rate_limit exceeded, too many concurrent requests"), 1),
            Decision::Retry { ref reason, .. } if reason == "rate_limited"
        ));
        // Real validation errors stay fatal even when they contain words like
        // "timeout", "invalid response" or a negated retry hint.
        for (status, message) in [
            (400, "invalid parameter: unknown field temperature"),
            (400, "model not found"),
            (400, "invalid response_format: expected json_object"),
            (400, "invalid parameter: timeout must be positive"),
            (404, "model not found; please do not retry your request"),
            (400, "invalid API key; do not try again"),
        ] {
            assert_eq!(
                decide(&api(status, message), 1),
                Decision::Fail {
                    reason: "api_error".to_string()
                },
                "status={status} message={message}"
            );
        }
        // A per-minute quota message is still a short-window retry.
        assert!(matches!(
            decide(
                &api(429, "quota exceeded for requests per minute"),
                1
            ),
            Decision::Retry { ref reason, .. } if reason == "rate_limited"
        ));
    }

    #[test]
    fn retry_after_hints_apply_to_non_429_and_short_subscription_throttles() {
        assert!(matches!(
            decide(
                &api(
                    429,
                    "Rate limit exceeded for your subscription, retry after 5s"
                ),
                1
            ),
            Decision::Retry {
                delay_ms,
                reason,
            } if reason == "rate_limited" && delay_ms >= 5_000
        ));
        assert_eq!(
            decide(&api(429, "billing hard limit reached"), 1),
            Decision::Fail {
                reason: "quota_exceeded".to_string()
            }
        );
        assert!(matches!(
            decide(&api(503, "Service unavailable; Retry-After: 5"), 1),
            Decision::Retry {
                delay_ms,
                reason,
            } if reason == "server_error" && delay_ms >= 5_000
        ));
        assert_eq!(
            decide(&api(503, "Service unavailable; Retry-After: 600"), 1),
            Decision::Fail {
                reason: "server_error".to_string()
            }
        );
    }

    #[test]
    fn unknown_errors_retry_only_with_transient_message_evidence() {
        let transient = ChatError {
            kind: ChatErrorKind::Unknown,
            message: "error decoding response body: unexpected end of file".to_string(),
            status: None,
            emitted: false,
            usage: None,
        };
        assert!(matches!(
            decide(&transient, 1),
            Decision::Retry { ref reason, .. } if reason == "server_error"
        ));
        let fatal = ChatError {
            kind: ChatErrorKind::Unknown,
            message: "invalid JSON parameter".to_string(),
            status: None,
            emitted: false,
            usage: None,
        };
        assert_eq!(
            decide(&fatal, 1),
            Decision::Fail {
                reason: "api_error".to_string()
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
        assert_eq!(
            decide(&api(402, "insufficient balance"), 1),
            Decision::Fail {
                reason: "quota_exceeded".to_string()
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
        assert_eq!(
            retry_after_seconds("Rate limit reached. Please try again in 6m0s."),
            Some(360)
        );
        assert_eq!(retry_after_seconds("Please retry in 33.4s"), Some(34));
        assert_eq!(
            retry_after_seconds("{\"error\":{\"retry_after\":12}}"),
            Some(12)
        );
        assert_eq!(retry_after_seconds("Retry-After: 30"), Some(30));
        assert_eq!(
            retry_after_seconds("resets in 2 hours 5 minutes"),
            Some(7_500)
        );
        assert_eq!(
            retry_after_seconds("retry after 2 hours, 5 minutes and 30 seconds"),
            Some(7_530)
        );
        assert_eq!(
            retry_after_seconds("Please retry in 2 months"),
            Some(5_184_000)
        );
        assert_eq!(retry_after_seconds("retry invalid 5s"), None);
        assert_eq!(retry_after_seconds("retry after 20ms"), Some(1));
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
    fn retry_after_parser_handles_unicode_after_keyword() {
        // The parser slices the text after "retry after"; non-ASCII content
        // must not panic on a byte-index boundary.
        assert_eq!(retry_after_seconds("retry after 你é"), None);
        assert_eq!(retry_after_seconds("retry after 请稍后"), None);
        assert_eq!(
            retry_after_seconds("请求过于频繁，retry after 请稍后"),
            None
        );
        assert_eq!(retry_after_seconds("retry after and 你 5s"), None);
        assert_eq!(retry_after_seconds("retry after and 5s"), Some(5));
    }

    #[test]
    fn stream_and_transport_errors_respect_retry_after_hint() {
        let stream = ChatError {
            kind: ChatErrorKind::Stream,
            message: "connection reset; Retry-After: 4".to_string(),
            status: None,
            emitted: false,
            usage: None,
        };
        assert!(matches!(
            decide(&stream, 1),
            Decision::Retry { delay_ms, .. } if delay_ms >= 4_000
        ));
        let transport = ChatError {
            kind: ChatErrorKind::Transport,
            message: "upstream reset, please retry in 2s".to_string(),
            status: None,
            emitted: false,
            usage: None,
        };
        assert!(matches!(
            decide(&transport, 1),
            Decision::Retry { delay_ms, .. } if delay_ms >= 2_000
        ));
    }

    #[test]
    fn quota_heuristics_cover_unknown_and_chinese_messages() {
        let unknown_quota = ChatError {
            kind: ChatErrorKind::Unknown,
            message: "insufficient_quota, please try again".to_string(),
            status: None,
            emitted: false,
            usage: None,
        };
        assert_eq!(
            decide(&unknown_quota, 1),
            Decision::Fail {
                reason: "quota_exceeded".to_string()
            }
        );
        assert_eq!(
            decide(&api(429, "账户余额不足，请充值"), 1),
            Decision::Fail {
                reason: "quota_exceeded".to_string()
            }
        );
        // Output-cap rejections are not context overflow.
        assert!(!is_context_overflow(
            "too many tokens requested for max_tokens (65536 > 32768)"
        ));
        assert!(is_context_overflow(
            "there are too many tokens in the prompt"
        ));
        assert!(is_context_overflow(
            "too many tokens in prompt; max_tokens=4096"
        ));
    }

    #[test]
    fn backoff_grows_and_caps() {
        assert!(backoff_ms(1) >= 1_000);
        assert!(backoff_ms(2) >= 2_000);
        assert!(backoff_ms(10) <= 30_250);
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
