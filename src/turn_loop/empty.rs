use crate::provider::AssistantTurn;
use crate::store::MessageMeta;
use crate::turn::TurnEvent;

use super::{TurnContext, TurnState, emit};

const EMPTY_HINT: &str =
    "[System: Your previous reply was empty. Reply to the latest user message now.]";

#[derive(Debug)]
pub(crate) enum EmptyAction {
    Retry,
    Fail { error: String },
}

pub(crate) async fn handle(
    ctx: &TurnContext,
    state: &mut TurnState,
    _turn: &AssistantTurn,
) -> EmptyAction {
    let config = &ctx.state.config;
    state.empty_response_retries += 1;
    if state.empty_response_retries <= config.empty_response_retries {
        let delay_ms = super::retry::backoff_ms(state.empty_response_retries);
        if !super::retry::sleep_or_cancel(&ctx.cancel, delay_ms).await {
            // Cancelled during the backoff: let the turn loop report the
            // interruption instead of emitting a retry that will not happen.
            return EmptyAction::Retry;
        }
        emit(
            ctx,
            TurnEvent::Retrying {
                turn_id: ctx.turn_id.clone(),
                attempt: state.empty_response_retries + 1,
                max_attempts: config.empty_response_retries + 1,
                delay_ms,
                reason: "empty_response".to_string(),
            },
        );
        state.push_hint(EMPTY_HINT);
        return EmptyAction::Retry;
    }

    // Reuse the last visible text that accompanied a tool call this turn.
    // `(empty)` tells the user nothing even though the model already said
    // something useful before the tool round.
    let fallback = (state.tool_iterations > 0)
        .then(|| {
            let history = ctx.session.messages_snapshot();
            // The current turn starts after its prompt. Steering and background
            // notice rows are mid-turn insertions, not turn boundaries: skip
            // them when locating it.
            let start = history
                .iter()
                .rposition(|message| {
                    message.role == "user"
                        && !message.content.starts_with("[Steering instruction]")
                        && message.finish_reason.as_deref() != Some("notice")
                })
                .map_or(0, |index| index + 1);
            history[start..].iter().rev().find_map(|message| {
                (message.role == "assistant"
                    && message.tool_calls.is_some()
                    && !message.content.trim().is_empty())
                .then(|| message.content.trim().to_string())
            })
        })
        .flatten();
    let (content, finish_reason) = match fallback {
        Some(text) => (text, "empty_fallback"),
        None => ("(empty)".to_string(), "empty"),
    };
    match ctx
        .session
        .push_message_meta(
            ctx.state.sessions.store(),
            "assistant",
            &content,
            None,
            None,
            None,
            MessageMeta {
                finish_reason: Some(finish_reason.to_string()),
                ..Default::default()
            },
        )
        .await
    {
        Ok(row) => state.final_message_id = Some(row.id),
        Err(err) => state.persistence_error = Some(format!("保存空回复失败: {err:#}")),
    }
    state.final_response = Some(content);
    EmptyAction::Fail {
        error: format!(
            "empty response after {} retries",
            config.empty_response_retries
        ),
    }
}
