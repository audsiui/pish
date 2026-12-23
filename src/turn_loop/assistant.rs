use std::sync::Arc;

use crate::compress;
use crate::compression::CompactionPhase;
use crate::daemon;
use crate::provider::{AssistantTurn, FinishReason};
use crate::session::Session;
use crate::store::{MessageMeta, Store};
use crate::tools::{ToolCatalog, ToolRuntime};
use crate::usage::TokenUsage;

use super::accounting::record_response_usage;
use super::compaction::compact_for_round;
use super::finalize::TurnExit;
use super::{
    MAX_INVALID_TOOL_ROUNDS, TurnContext, TurnExitReason, TurnState, TurnStep, combine_text,
    take_pending_files,
};
use super::{empty, normalize, output, tool_batch, truncation, validation};

pub(crate) async fn handle_assistant_turn(
    ctx: &TurnContext,
    session: &Arc<Session>,
    store: &Store,
    state: &mut TurnState,
    runtime: &ToolRuntime,
    mut turn: AssistantTurn,
    catalog: &ToolCatalog,
) -> TurnStep {
    let (usage, usage_reported) = match turn.usage {
        Some(usage) => (usage, true),
        None => {
            // The rough fallback does not include the tool schema, so it cannot
            // become a provider-anchored prompt count for a later request.
            state.request_anchor = None;
            let prompt =
                compress::estimate_tokens(&session.system_prompt(), &session.messages_snapshot())
                    as u64;
            let mut completion = turn.text.clone();
            for call in &turn.tool_calls {
                completion.push_str(&call.arguments);
            }
            (
                TokenUsage::new(prompt, compress::estimate_tokens_rough(&completion) as u64),
                false,
            )
        }
    };
    record_response_usage(ctx, session, state, usage, usage_reported).await;
    state.touch();

    if turn.finish_reason == FinishReason::ContentFilter {
        let content = combine_text(&mut state.truncated_text, &turn.text);
        if !content.trim().is_empty() {
            match session
                .push_message_meta(
                    store,
                    "assistant",
                    &content,
                    None,
                    None,
                    None,
                    MessageMeta {
                        finish_reason: Some("content_filter".to_string()),
                        reasoning_content: turn.reasoning_content.clone(),
                        reasoning_carrier: turn.reasoning_carrier,
                        files_json: take_pending_files(ctx, runtime),
                        ..Default::default()
                    },
                )
                .await
            {
                Ok(row) => {
                    state.final_message_id = Some(row.id);
                    state.final_response = Some(content);
                }
                Err(err) => log::warn!("保存 content_filter 回复失败: {err:#}"),
            }
        }
        state.max_tokens_override = None;
        return TurnStep::Finish {
            exit: TurnExit::Failed {
                error: "content_filter".to_string(),
            },
            reason: TurnExitReason::ContentFilter,
        };
    }

    if !turn.tool_calls.is_empty() {
        state.tool_iterations = state.tool_iterations.saturating_add(1);
        if !turn.tool_calls_complete {
            return match truncation::handle_incomplete_tool_calls(
                ctx,
                state,
                &turn,
                ctx.state.config.truncation_retries,
            )
            .await
            {
                truncation::TruncationAction::Retry => TurnStep::Continue,
                truncation::TruncationAction::Fail { error } => TurnStep::Finish {
                    exit: TurnExit::Failed { error },
                    reason: TurnExitReason::Truncated,
                },
            };
        }

        let mut used = {
            let history = session.messages_snapshot();
            let cache = session.tool_call_cache();
            normalize::taken_ids(&history, &cache)
        };
        normalize::normalize(&mut turn.tool_calls, catalog, &mut used);

        let content = combine_text(&mut state.truncated_text, &turn.text);
        let calls_json =
            serde_json::to_string(&turn.tool_calls).unwrap_or_else(|_| "[]".to_string());
        let files_json = take_pending_files(ctx, runtime);
        if let Err(err) = session
            .push_message_meta(
                store,
                "assistant",
                &content,
                Some(&calls_json),
                None,
                None,
                MessageMeta {
                    finish_reason: Some("tool_calls".to_string()),
                    reasoning_content: turn.reasoning_content.clone(),
                    reasoning_carrier: turn.reasoning_carrier,
                    files_json,
                    ..Default::default()
                },
            )
            .await
        {
            return TurnStep::Finish {
                exit: TurnExit::Failed {
                    error: format!("保存 assistant tool_calls 失败: {err:#}"),
                },
                reason: TurnExitReason::Failed,
            };
        }
        state.max_tokens_override = None;

        let batch = validation::validate(&turn.tool_calls, catalog);
        for invalid in &batch.invalid {
            let content = invalid.content.to_string();
            if let Err(err) = session
                .push_message_meta(
                    store,
                    "tool",
                    &content,
                    None,
                    Some(&invalid.id),
                    (!invalid.name.is_empty()).then_some(invalid.name.as_str()),
                    MessageMeta {
                        finish_reason: None,
                        tool_status: Some("error".to_string()),
                        tool_duration_ms: Some(0),
                        attachments_json: None,
                        ..Default::default()
                    },
                )
                .await
            {
                log::warn!("保存非法工具调用结果失败: {err:#}");
            }
        }
        if batch.valid.is_empty() {
            state.invalid_tool_rounds += 1;
        } else {
            state.invalid_tool_rounds = 0;
            let records = match tool_batch::execute(
                runtime,
                catalog,
                batch.valid,
                &ctx.cancel,
                &ctx.events,
                &ctx.turn_id,
            )
            .await
            {
                Ok(records) => records,
                Err(err) => {
                    return TurnStep::Finish {
                        exit: TurnExit::Failed {
                            error: format!("保存工具结果失败: {err:#}"),
                        },
                        reason: TurnExitReason::Failed,
                    };
                }
            };
            for record in &records {
                match record.name.as_str() {
                    "memory" | "memory_manage" => match record.status {
                        tool_batch::ToolStatus::Ok => state.memory_written = true,
                        tool_batch::ToolStatus::Error | tool_batch::ToolStatus::Timeout => {
                            state.memory_write_failed = true;
                        }
                        tool_batch::ToolStatus::Skipped => {}
                    },
                    "skill_manage" => match record.status {
                        tool_batch::ToolStatus::Ok => state.skill_manage_written = true,
                        tool_batch::ToolStatus::Error | tool_batch::ToolStatus::Timeout => {
                            state.skill_manage_write_failed = true;
                        }
                        tool_batch::ToolStatus::Skipped => {}
                    },
                    _ => {}
                }
            }
        }

        let pending = runtime.take_pending_images();
        if !pending.is_empty() {
            let markers = pending
                .iter()
                .map(|stored| stored.marker())
                .collect::<Vec<_>>()
                .join(", ");
            match serde_json::to_string(&pending) {
                Ok(json) => {
                    if let Err(err) = session
                        .push_message_meta(
                            store,
                            "user",
                            &markers,
                            None,
                            None,
                            None,
                            MessageMeta {
                                attachments_json: Some(json),
                                finish_reason: Some("view_image".to_string()),
                                ..Default::default()
                            },
                        )
                        .await
                    {
                        log::warn!("保存图片附件消息失败: {err:#}");
                    }
                }
                Err(err) => log::warn!("序列化图片附件失败: {err:#}"),
            }
        }
        state.touch();
        let _ = store.touch_session(&session.id).await;

        let tool_tokens = daemon::tool_payload_for(
            &ctx.state,
            session.toolsets().as_deref(),
            &ctx.options.excluded_tools,
        )
        .tokens;
        // Match the request builder's prompt (including the request-only
        // platform note) so a provider usage anchor's prompt hash still
        // matches outside the PreApi round.
        let system_prompt = crate::prompt::request_system_prompt(
            session.system_prompt(),
            ctx.input.origin.as_ref(),
            session.cron(),
        );
        let mut history = session.messages_snapshot();
        let mut tokens = state.budget(&history, &system_prompt, tool_tokens);
        compact_for_round(
            ctx,
            session,
            state,
            CompactionPhase::PostTool,
            &mut history,
            &mut tokens,
            tool_tokens,
        )
        .await;

        if state.invalid_tool_rounds >= MAX_INVALID_TOOL_ROUNDS {
            return TurnStep::Finish {
                exit: TurnExit::Failed {
                    error: "invalid_tool_calls".to_string(),
                },
                reason: TurnExitReason::InvalidToolCalls,
            };
        }
        return TurnStep::Continue;
    }

    if turn.finish_reason == FinishReason::Length {
        return match truncation::handle_text(ctx, state, &turn, ctx.state.config.truncation_retries)
            .await
        {
            truncation::TruncationAction::Retry => TurnStep::Continue,
            truncation::TruncationAction::Fail { error } => TurnStep::Finish {
                exit: TurnExit::Failed { error },
                reason: TurnExitReason::Truncated,
            },
        };
    }

    if turn.text.trim().is_empty() {
        return match empty::handle(ctx, state, &turn).await {
            empty::EmptyAction::Retry => TurnStep::Continue,
            empty::EmptyAction::Fail { error } => TurnStep::Finish {
                exit: TurnExit::Failed { error },
                reason: TurnExitReason::EmptyResponse,
            },
        };
    }

    let content = combine_text(&mut state.truncated_text, &turn.text);
    if content.chars().count() >= output::STOP_PATH_MIN_CHARS
        && output::is_runaway_repetition(&content)
    {
        let meta = MessageMeta {
            finish_reason: Some("repetition".to_string()),
            reasoning_content: turn.reasoning_content.clone(),
            reasoning_carrier: turn.reasoning_carrier,
            files_json: take_pending_files(ctx, runtime),
            ..Default::default()
        };
        match session
            .push_message_meta(
                store,
                "assistant",
                output::REPETITION_NOTICE,
                None,
                None,
                None,
                meta,
            )
            .await
        {
            Ok(row) => {
                state.final_message_id = Some(row.id);
                state.final_response = Some(output::REPETITION_NOTICE.to_string());
            }
            Err(err) => {
                return TurnStep::Finish {
                    exit: TurnExit::Failed {
                        error: format!("保存重复回复失败: {err:#}"),
                    },
                    reason: TurnExitReason::Failed,
                };
            }
        }
        return TurnStep::Finish {
            exit: TurnExit::Failed {
                error: "response degenerated into a repetition loop".to_string(),
            },
            reason: TurnExitReason::Failed,
        };
    }
    let meta = MessageMeta {
        finish_reason: Some(turn.finish_reason.as_str().to_string()),
        reasoning_content: turn.reasoning_content.clone(),
        reasoning_carrier: turn.reasoning_carrier,
        files_json: take_pending_files(ctx, runtime),
        ..Default::default()
    };
    match session
        .push_message_meta(store, "assistant", &content, None, None, None, meta)
        .await
    {
        Ok(row) => {
            state.final_message_id = Some(row.id);
            state.final_response = Some(content);
        }
        Err(err) => {
            return TurnStep::Finish {
                exit: TurnExit::Failed {
                    error: format!("保存 assistant 回复失败: {err:#}"),
                },
                reason: TurnExitReason::Failed,
            };
        }
    }
    state.max_tokens_override = None;
    let _ = store.touch_session(&session.id).await;
    // A correction queued while this answer was streaming was not seen by the
    // model. Insert it and run another request instead of ending the turn with
    // the correction recorded before an answer that ignored it.
    if state.iteration < state.max_iterations {
        match super::apply_steering(ctx, &state.turn_id).await {
            Ok(0) => {}
            Ok(_) => {
                state.final_message_id = None;
                state.final_response = None;
                return TurnStep::Continue;
            }
            Err(err) => {
                return TurnStep::Finish {
                    exit: TurnExit::Failed {
                        error: format!("插入纠正失败: {err:#}"),
                    },
                    reason: TurnExitReason::Failed,
                };
            }
        }
    }
    TurnStep::Finish {
        exit: TurnExit::Completed,
        reason: TurnExitReason::Completed,
    }
}
