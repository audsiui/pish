use crate::store::{AdmissionStatus, MessageMeta};
use crate::turn::TurnEvent;

use super::admission;
use super::{TurnContext, TurnExitReason, TurnOutcome, TurnState, TurnStatus, emit};

#[derive(Debug)]
pub(crate) enum TurnExit {
    Completed,
    Failed { error: String },
    Interrupted { reason: String },
}

impl TurnExit {
    fn status(&self) -> TurnStatus {
        match self {
            Self::Completed => TurnStatus::Completed,
            Self::Failed { .. } => TurnStatus::Failed,
            Self::Interrupted { .. } => TurnStatus::Interrupted,
        }
    }

    fn admission_status(&self) -> AdmissionStatus {
        match self {
            Self::Completed => AdmissionStatus::Completed,
            Self::Failed { .. } => AdmissionStatus::Failed,
            Self::Interrupted { .. } => AdmissionStatus::Interrupted,
        }
    }

    fn error(&self) -> Option<String> {
        match self {
            Self::Failed { error } => Some(error.clone()),
            _ => None,
        }
    }
}

/// Persist the visible text produced before an error/interruption.
pub(crate) async fn persist_partial(
    ctx: &TurnContext,
    state: &mut TurnState,
    mark: &str,
) -> Option<String> {
    let text = state.round_text.trim();
    if text.is_empty() {
        return None;
    }
    let content = format!("{text}\n\n[{mark}]");
    let meta = MessageMeta {
        finish_reason: Some(mark.to_string()),
        reasoning_content: (!state.round_reasoning.trim().is_empty())
            .then(|| state.round_reasoning.clone()),
        reasoning_carrier: state.round_reasoning_carrier,
        ..Default::default()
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
            meta,
        )
        .await
    {
        Ok(row) => {
            state.final_message_id = Some(row.id);
            state.final_response = Some(text.to_string());
        }
        Err(err) => log::warn!("保存 partial assistant 失败: {err:#}"),
    }
    Some(content)
}

pub(crate) async fn finish(
    ctx: &TurnContext,
    state: &mut TurnState,
    exit: TurnExit,
    exit_reason: TurnExitReason,
) -> TurnOutcome {
    let store = ctx.state.sessions.store().clone();
    let reason = exit_reason.as_str().to_string();

    // Safety net: any final text must be durable before the terminal event.
    if state.final_message_id.is_none()
        && let Some(content) = state.final_response.clone()
        && !content.trim().is_empty()
    {
        let meta = MessageMeta {
            finish_reason: Some(reason.clone()),
            ..Default::default()
        };
        match ctx
            .session
            .push_message_meta(&store, "assistant", &content, None, None, None, meta)
            .await
        {
            Ok(row) => state.final_message_id = Some(row.id),
            Err(err) => log::warn!("保存最终回复失败: {err:#}"),
        }
    }

    let error = exit.error();
    if let Some(admission_id) = ctx.admission_id.as_deref()
        && let Err(err) = store
            .finish_admission(
                admission_id,
                exit.admission_status(),
                &reason,
                error.as_deref(),
            )
            .await
    {
        log::warn!("更新 admission 终态失败: {err:#}");
    }
    if let Err(err) = store
        .set_session_exit(&ctx.session.id, &reason, error.as_deref())
        .await
    {
        log::warn!("记录会话终态失败: {err:#}");
    }
    if let Err(err) = store.set_active_turn(&ctx.session.id, None).await {
        log::warn!("清理 active_turn 失败: {err:#}");
    }
    if let Some(admission_id) = ctx.admission_id.as_deref() {
        admission::delete_queue_images(&ctx.state.paths, &ctx.session.id, admission_id);
    }
    ctx.session.finish_turn_state(&ctx.turn_id);

    match &exit {
        TurnExit::Completed => emit(
            ctx,
            TurnEvent::Completed {
                turn_id: ctx.turn_id.clone(),
                message_id: state.final_message_id.clone().unwrap_or_default(),
                exit_reason: reason.clone(),
                usage: state.usage,
                estimated_cost_usd: state.estimated_cost_usd,
            },
        ),
        TurnExit::Interrupted {
            reason: interrupted,
        } => emit(
            ctx,
            TurnEvent::Interrupted {
                turn_id: ctx.turn_id.clone(),
                reason: interrupted.clone(),
            },
        ),
        TurnExit::Failed { error } => emit(
            ctx,
            TurnEvent::Failed {
                turn_id: ctx.turn_id.clone(),
                error: error.clone(),
                exit_reason: reason.clone(),
            },
        ),
    }

    TurnOutcome {
        status: exit.status(),
        exit_reason,
        final_response: state.final_response.clone(),
        message_id: state.final_message_id.clone(),
        usage: state.usage,
        estimated_cost_usd: state.estimated_cost_usd,
    }
}
