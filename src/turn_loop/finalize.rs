use crate::store::{AdmissionStatus, MessageMeta};
use crate::turn::TurnEvent;

use super::admission;
use super::{TurnContext, TurnExitReason, TurnOutcome, TurnState, TurnStatus, emit};

/// A failed turn must leave an assistant row behind. Otherwise the next user
/// prompt follows a dangling `user`/`tool` row and providers (or the sequence
/// repair) merge two requests into one.
const FAILED_TURN_NOTICE: &str = "[Previous turn ended before a reply was produced.]";
const PARTIAL_FAILED_TURN_NOTICE: &str = "[Previous turn ended after tool execution; some actions may already have run. Verify their effects.]";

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
    runtime: Option<&crate::tools::ToolRuntime>,
) -> anyhow::Result<Option<String>> {
    // Include prose accumulated across earlier truncated attempts, not just
    // the latest round's text, so a cancel/failure mid-retry keeps it.
    let combined = super::output::merge_continuation(&state.truncated_text, &state.round_text);
    let text = combined.trim();
    if text.is_empty() {
        return Ok(None);
    }
    state.truncated_text.clear();
    let text = text.to_string();
    let text = text.as_str();
    let files_json = runtime.and_then(|runtime| super::take_pending_files(ctx, runtime));
    let content = format!("{text}\n\n[{mark}]");
    let meta = MessageMeta {
        finish_reason: Some(mark.to_string()),
        reasoning_content: (!state.round_reasoning.trim().is_empty())
            .then(|| state.round_reasoning.clone()),
        reasoning_carrier: state.round_reasoning_carrier,
        files_json,
        ..Default::default()
    };
    let row = ctx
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
        .await?;
    state.final_message_id = Some(row.id);
    state.final_response = Some(text.to_string());
    Ok(Some(content))
}

/// Close the durable tail of a failed/interrupted turn. Context-overflow and
/// content-filter turns are excluded: the former would grow an already
/// oversized session, the latter is erased by policy.
async fn close_failed_turn(
    ctx: &TurnContext,
    state: &mut TurnState,
    exit: &TurnExit,
    exit_reason: TurnExitReason,
    runtime: Option<&crate::tools::ToolRuntime>,
) -> Option<String> {
    if matches!(exit, TurnExit::Completed)
        || matches!(
            exit_reason,
            TurnExitReason::ContextOverflow | TurnExitReason::ContentFilter
        )
        || state.final_message_id.is_some()
        // Pre-start failures (lease contention/cancellation, failed state
        // write, failed user-row write) must not touch another turn's tail.
        || !state.user_message_persisted
    {
        return None;
    }
    let history = ctx.session.messages_snapshot();
    let last = history.last()?;
    if last.role != "user" && last.role != "tool" {
        return None;
    }
    let content = if state.tool_iterations > 0 {
        PARTIAL_FAILED_TURN_NOTICE
    } else {
        FAILED_TURN_NOTICE
    };
    let meta = MessageMeta {
        finish_reason: Some("failed_turn".to_string()),
        files_json: runtime.and_then(|runtime| super::take_pending_files(ctx, runtime)),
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
        Ok(row) => {
            state.final_message_id = Some(row.id);
            None
        }
        Err(err) => {
            log::warn!(
                "保存失败回合边界失败: 会话={} 回合={} error={err:#}",
                ctx.session.id,
                ctx.turn_id
            );
            Some(format!("保存失败回合边界失败: {err:#}"))
        }
    }
}

pub(crate) async fn finish(
    ctx: &TurnContext,
    state: &mut TurnState,
    mut exit: TurnExit,
    mut exit_reason: TurnExitReason,
    runtime: Option<&crate::tools::ToolRuntime>,
) -> TurnOutcome {
    let store = ctx.state.sessions.store().clone();

    // Safety net: any final text must be durable before the terminal event.
    if state.final_message_id.is_none()
        && let Some(content) = state.final_response.clone()
        && !content.trim().is_empty()
    {
        let meta = MessageMeta {
            finish_reason: Some(exit_reason.as_str().to_string()),
            files_json: runtime.and_then(|runtime| super::take_pending_files(ctx, runtime)),
            ..Default::default()
        };
        match ctx
            .session
            .push_message_meta(&store, "assistant", &content, None, None, None, meta)
            .await
        {
            Ok(row) => state.final_message_id = Some(row.id),
            Err(err) => {
                log::warn!(
                    "保存最终回复失败: 会话={} 回合={} error={err:#}",
                    ctx.session.id,
                    ctx.turn_id
                );
                state.persistence_error = Some(format!("保存最终回复失败: {err:#}"));
            }
        }
    }

    if matches!(exit, TurnExit::Completed)
        && let Some(error) = state.persistence_error.clone()
    {
        exit = TurnExit::Failed { error };
        exit_reason = TurnExitReason::Failed;
    }

    if let Some(err) = close_failed_turn(ctx, state, &exit, exit_reason, runtime).await
        && state.persistence_error.is_none()
    {
        state.persistence_error = Some(err);
    }
    if let Some(runtime) = runtime
        && let Some(files_json) = super::take_pending_files(ctx, runtime)
    {
        // Content-filter and context-overflow exits intentionally skip the
        // normal assistant row. Keep the files reachable by attaching them to
        // the current turn's assistant row, or a minimal file-only boundary.
        let attached = match store
            .append_files_to_current_assistant(&ctx.session.id, &files_json)
            .await
        {
            Ok(attached) => attached,
            Err(err) => {
                log::warn!("附加待发文件到当前助手消息失败: {err:#}");
                false
            }
        };
        if !attached
            && let Err(err) = ctx
                .session
                .push_message_meta(
                    &store,
                    "assistant",
                    "",
                    None,
                    None,
                    None,
                    MessageMeta {
                        finish_reason: Some("files_attached".to_string()),
                        files_json: Some(files_json),
                        ..Default::default()
                    },
                )
                .await
        {
            log::warn!("保存待发文件边界消息失败: {err:#}");
        }
    }
    if let TurnExit::Failed { error } = &mut exit
        && let Some(persist_error) = state.persistence_error.as_ref()
        && !error.contains(persist_error)
    {
        error.push_str("; ");
        error.push_str(persist_error);
    }

    let reason = exit_reason.as_str().to_string();
    let error = exit.error();
    if let Err(err) = store
        .finalize_turn_tx(
            &ctx.session.id,
            &ctx.turn_id,
            ctx.admission_id.as_deref(),
            ctx.admission_id.as_deref().map(|_| exit.admission_status()),
            &reason,
            error.as_deref(),
        )
        .await
    {
        log::warn!(
            "提交回合终态失败: 会话={} 回合={} error={err:#}",
            ctx.session.id,
            ctx.turn_id
        );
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
        iterations: state.iteration,
    }
}
