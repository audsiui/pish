use crate::provider::AssistantTurn;
use crate::store::MessageMeta;
use crate::turn::TurnEvent;

use super::{TurnContext, TurnState, emit};

const TRUNCATED_HINT: &str = "[System: Your previous response was truncated. Continue exactly where you stopped; do not repeat earlier text.]";

#[derive(Debug)]
pub(crate) enum TruncationAction {
    Retry,
    Fail { error: String },
}

pub(crate) fn next_max_tokens(current: Option<u32>, attempt: u32) -> u32 {
    match (current, attempt) {
        (None, 0) => 8_192,
        (None, 1) => 16_384,
        (None, _) => 32_768,
        (Some(tokens), _) => (tokens.saturating_mul(2)).min(32_768),
    }
}

pub(crate) async fn handle_text(
    ctx: &TurnContext,
    state: &mut TurnState,
    turn: &AssistantTurn,
    max_retries: u32,
) -> TruncationAction {
    if state.truncation_retries < max_retries {
        state.truncated_text.push_str(&turn.text);
        state.max_tokens_override = Some(next_max_tokens(
            state.max_tokens_override,
            state.truncation_retries,
        ));
        state.truncation_retries += 1;
        state.request_hint = Some(TRUNCATED_HINT.to_string());
        emit_retry(ctx, state, max_retries);
        return TruncationAction::Retry;
    }

    let content = format!("{}{}", state.truncated_text, turn.text);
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
        error: format!("response truncated after {max_retries} retries"),
    }
}

pub(crate) async fn handle_incomplete_tool_calls(
    ctx: &TurnContext,
    state: &mut TurnState,
    turn: &AssistantTurn,
    max_retries: u32,
) -> TruncationAction {
    if !turn.text.trim().is_empty() {
        // The model was mid-sentence (or mid-arguments); keep the prose but
        // never execute the partial calls.
        persist_final(
            ctx,
            state,
            &turn.text,
            "length",
            turn.reasoning_content.as_deref(),
            turn.reasoning_carrier,
        )
        .await;
    }
    if state.truncation_retries < max_retries {
        state.max_tokens_override = Some(next_max_tokens(
            state.max_tokens_override,
            state.truncation_retries,
        ));
        state.truncation_retries += 1;
        state.request_hint = Some(TRUNCATED_HINT.to_string());
        emit_retry(ctx, state, max_retries);
        return TruncationAction::Retry;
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
    fn max_tokens_grows_per_attempt() {
        assert_eq!(next_max_tokens(None, 0), 8_192);
        assert_eq!(next_max_tokens(None, 1), 16_384);
        assert_eq!(next_max_tokens(None, 5), 32_768);
        assert_eq!(next_max_tokens(Some(4_096), 0), 8_192);
        assert_eq!(next_max_tokens(Some(30_000), 0), 32_768);
    }
}
