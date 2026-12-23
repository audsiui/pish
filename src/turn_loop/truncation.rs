use crate::provider::AssistantTurn;
use crate::store::MessageMeta;
use crate::turn::TurnEvent;

use super::output;
use super::{TurnContext, TurnState, emit};

const TRUNCATED_HINT: &str = "[System: Your previous response was truncated. Continue exactly where you stopped; do not repeat earlier text.]";

#[derive(Debug)]
pub(crate) enum TruncationAction {
    Retry,
    Fail { error: String },
}

pub(crate) fn next_max_tokens(current: Option<u32>, config_cap: Option<u32>, attempt: u32) -> u32 {
    match current.or(config_cap) {
        Some(tokens) => match config_cap {
            // A configured cap is both the floor and the ceiling: never
            // downgrade below it, never exceed it.
            Some(cap) => tokens.saturating_mul(2).min(cap).max(tokens),
            None => tokens.saturating_mul(2).min(32_768).max(tokens),
        },
        None => match attempt {
            0 => 8_192,
            1 => 16_384,
            _ => 32_768,
        },
    }
}

pub(crate) async fn handle_text(
    ctx: &TurnContext,
    state: &mut TurnState,
    turn: &AssistantTurn,
    max_retries: u32,
) -> TruncationAction {
    if output::is_repetition_dominated(&turn.text) {
        let content = if state.truncated_text.trim().is_empty() {
            output::REPETITION_NOTICE.to_string()
        } else {
            format!("{}\n\n{}", state.truncated_text, output::REPETITION_NOTICE)
        };
        state.truncated_text.clear();
        persist_final(
            ctx,
            state,
            &content,
            "repetition",
            turn.reasoning_content.as_deref(),
            turn.reasoning_carrier,
        )
        .await;
        return TruncationAction::Fail {
            error: "response degenerated into a repetition loop".to_string(),
        };
    }
    if state.truncation_retries < max_retries {
        state.truncated_text = output::merge_continuation(&state.truncated_text, &turn.text);
        state.max_tokens_override = Some(next_max_tokens(
            state.max_tokens_override,
            ctx.state.config.max_output_tokens,
            state.truncation_retries,
        ));
        state.truncation_retries += 1;
        state.push_hint(TRUNCATED_HINT);
        emit_retry(ctx, state, max_retries);
        return TruncationAction::Retry;
    }

    let content = output::merge_continuation(&state.truncated_text, &turn.text);
    state.truncated_text.clear();
    if output::is_runaway_repetition(&content) {
        persist_final(
            ctx,
            state,
            output::REPETITION_NOTICE,
            "repetition",
            turn.reasoning_content.as_deref(),
            turn.reasoning_carrier,
        )
        .await;
        return TruncationAction::Fail {
            error: "response degenerated into a repetition loop".to_string(),
        };
    }
    if !content.trim().is_empty() {
        persist_final(
            ctx,
            state,
            &content,
            "length",
            turn.reasoning_content.as_deref(),
            turn.reasoning_carrier,
        )
        .await;
    }
    TruncationAction::Fail {
        error: format!("response truncated after {max_retries} retries"),
    }
}

pub(crate) async fn handle_incomplete_tool_calls(
    ctx: &TurnContext,
    state: &mut TurnState,
    turn: &AssistantTurn,
    max_retries: u32,
) -> TruncationAction {
    // The model was mid-sentence (or mid-arguments); never execute the partial
    // calls. Keep the prose across retries instead of persisting a fragment
    // before every attempt, and persist it once as the final answer if the
    // retries run out.
    if state.truncation_retries < max_retries {
        state.truncated_text = output::merge_continuation(&state.truncated_text, &turn.text);
        state.max_tokens_override = Some(next_max_tokens(
            state.max_tokens_override,
            ctx.state.config.max_output_tokens,
            state.truncation_retries,
        ));
        state.truncation_retries += 1;
        state.push_hint(TRUNCATED_HINT);
        emit_retry(ctx, state, max_retries);
        return TruncationAction::Retry;
    }
    let content = output::merge_continuation(&state.truncated_text, &turn.text);
    state.truncated_text.clear();
    if !content.trim().is_empty() {
        persist_final(
            ctx,
            state,
            &content,
            "length",
            turn.reasoning_content.as_deref(),
            turn.reasoning_carrier,
        )
        .await;
    }
    TruncationAction::Fail {
        error: format!("tool call truncated after {max_retries} retries"),
    }
}

fn emit_retry(ctx: &TurnContext, state: &TurnState, max_retries: u32) {
    emit(
        ctx,
        TurnEvent::Retrying {
            turn_id: ctx.turn_id.clone(),
            attempt: state.truncation_retries + 1,
            max_attempts: max_retries + 1,
            delay_ms: 0,
            reason: "truncated".to_string(),
        },
    );
}

async fn persist_final(
    ctx: &TurnContext,
    state: &mut TurnState,
    content: &str,
    reason: &str,
    reasoning: Option<&str>,
    carrier: Option<crate::reasoning::ReasoningCarrier>,
) {
    let meta = MessageMeta {
        finish_reason: Some(reason.to_string()),
        reasoning_content: reasoning.map(str::to_string),
        reasoning_carrier: carrier,
        ..Default::default()
    };
    match ctx
        .session
        .push_message_meta(
            ctx.state.sessions.store(),
            "assistant",
            content,
            None,
            None,
            None,
            meta,
        )
        .await
    {
        Ok(row) => state.final_message_id = Some(row.id),
        Err(err) => log::warn!("保存截断回复失败: {err:#}"),
    }
    state.final_response = Some(content.to_string());
}

#[cfg(test)]
mod tests {
    use super::next_max_tokens;

    #[test]
    fn max_tokens_never_downgrades_or_exceeds_the_configured_cap() {
        assert_eq!(next_max_tokens(None, None, 0), 8_192);
        assert_eq!(next_max_tokens(None, None, 1), 16_384);
        assert_eq!(next_max_tokens(None, None, 5), 32_768);
        // A configured cap is both the starting point and the upper bound.
        assert_eq!(next_max_tokens(None, Some(4_096), 0), 4_096);
        assert_eq!(next_max_tokens(None, Some(32_000), 0), 32_000);
        assert_eq!(next_max_tokens(Some(32_000), Some(32_000), 0), 32_000);
        // Without a configured cap the ladder keeps doubling up to the ceiling.
        assert_eq!(next_max_tokens(Some(8_192), None, 1), 16_384);
        assert_eq!(next_max_tokens(Some(16_384), None, 2), 32_768);
        assert_eq!(next_max_tokens(Some(32_768), None, 3), 32_768);
    }
}
