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
        super::retry::sleep_or_cancel(&ctx.cancel, delay_ms).await;
        state.request_hint = Some(EMPTY_HINT.to_string());
        return EmptyAction::Retry;
    }

    let content = "(empty)";
    match ctx
        .session
        .push_message_meta(
            &ctx.state.sessions.store(),
            "assistant",
            content,
            None,
            None,
            None,
            MessageMeta {
                finish_reason: Some("empty".to_string()),
                ..Default::default()
            },
        )
        .await
    {
        Ok(row) => state.final_message_id = Some(row.id),
        Err(err) => log::warn!("保存空回复失败: {err:#}"),
    }
    state.final_response = Some(content.to_string());
    EmptyAction::Fail {
        error: format!(
            "empty response after {} retries",
            config.empty_response_retries
        ),
    }
}
