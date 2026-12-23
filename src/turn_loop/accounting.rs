use std::sync::Arc;

use crate::compress;
use crate::compression;
use crate::daemon;
use crate::session::Session;
use crate::store::MessageMeta;
use crate::transcript;
use crate::turn::TurnEvent;
use crate::usage::{self, TokenUsage};

use super::finalize::TurnExit;
use super::retry;
use super::{TurnContext, TurnExitReason, TurnState, emit};

/// Last-resort summary when the iteration budget is exhausted: one request with
/// no tools, so the user always gets a description of what remains.
pub(crate) async fn budget_exhausted(
    ctx: &TurnContext,
    session: &Arc<Session>,
    state: &mut TurnState,
) -> (TurnExit, TurnExitReason) {
    let history = session.messages_snapshot();
    let prepared = {
        let calls = session.tool_call_cache();
        transcript::repair_sequence(&history, &calls)
    };
    let replay = crate::attachments::ImageReplayPlan::new(
        crate::attachments::count_history_images(prepared.as_ref()),
        ctx.state.config.vision.replay_recent_images,
    );
    let images = session
        .load_replay_images(&ctx.state.paths, prepared.as_ref(), replay)
        .await;
    let mut messages = {
        let calls = session.tool_call_cache();
        match transcript::build_repaired_api_messages(
            &session.system_prompt(),
            prepared.as_ref(),
            None,
            &images,
            replay,
            &calls,
        ) {
            Ok(messages) => messages,
            Err(err) => {
                return (
                    TurnExit::Failed {
                        error: format!("{err:#}"),
                    },
                    TurnExitReason::MaxIterations,
                );
            }
        }
    };
    messages.push(crate::provider::user_message(format!(
        "[SYSTEM: Iteration budget exhausted after {} iterations. Do not call tools. Produce a concise summary of what was completed, what remains, and any blocker.]",
        state.max_iterations
    )));
    let provider = daemon::provider_for(&ctx.state, &session.model());
    // The summary request has no streamed deltas to feed the watchdog, so keep
    // the turn alive while it waits for the provider.
    let _heartbeat =
        super::compaction::spawn_activity_heartbeat(state.activity.clone(), ctx.cancel.clone());
    match retry::complete_without_tools(&provider, messages, &ctx.cancel).await {
        Ok((summary, usage)) => {
            let (usage, reported) = match usage {
                Some(usage) => (usage, true),
                None => (
                    TokenUsage::new(
                        compress::estimate_tokens(
                            &session.system_prompt(),
                            &session.messages_snapshot(),
                        ) as u64,
                        compress::estimate_tokens_rough(&summary) as u64,
                    ),
                    false,
                ),
            };
            // This request deliberately omitted tools. Its prompt count must
            // not overwrite a valid anchor from the last real tool request.
            state.request_anchor = None;
            record_response_usage(ctx, session, state, usage, reported).await;
            if !summary.trim().is_empty() {
                emit(
                    ctx,
                    TurnEvent::Text {
                        turn_id: ctx.turn_id.clone(),
                        text: summary.clone(),
                    },
                );
                match session
                    .push_message_meta(
                        ctx.state.sessions.store(),
                        "assistant",
                        &summary,
                        None,
                        None,
                        None,
                        MessageMeta {
                            finish_reason: Some("stop".to_string()),
                            ..Default::default()
                        },
                    )
                    .await
                {
                    Ok(row) => {
                        state.final_message_id = Some(row.id);
                        state.final_response = Some(summary);
                    }
                    Err(err) => log::warn!(
                        "保存预算耗尽摘要失败: 会话={} 回合={} error={err:#}",
                        session.id,
                        ctx.turn_id
                    ),
                }
            }
            let _ = ctx.state.sessions.store().touch_session(&session.id).await;
            (TurnExit::Completed, TurnExitReason::MaxIterations)
        }
        Err(err) => {
            if err.kind == crate::provider::ChatErrorKind::Interrupted || ctx.cancel.is_cancelled()
            {
                return (
                    TurnExit::Interrupted {
                        reason: super::cancellation_reason(ctx),
                    },
                    super::interruption_reason(ctx),
                );
            }
            (
                TurnExit::Failed {
                    error: format!("max_iterations: {err}"),
                },
                TurnExitReason::MaxIterations,
            )
        }
    }
}

pub(crate) async fn record_response_usage(
    ctx: &TurnContext,
    session: &Arc<Session>,
    state: &mut TurnState,
    usage: TokenUsage,
    provider_reported: bool,
) -> f64 {
    let model = session.model();
    let price = usage::price_for(&ctx.state.config, &model);
    let priced = ctx.state.config.pricing.contains_key(&model);
    let cost = usage.estimated_cost_usd(&price);
    state.usage.add(usage);
    state.estimated_cost_usd += cost;
    state.usage_anchor = state
        .request_anchor
        .as_ref()
        .filter(|_| usage.prompt_tokens > 0)
        .map(|anchor| compression::UsageAnchor {
            prompt_tokens: usage.prompt_tokens,
            completion_tokens: usage.completion_tokens,
            base_len: anchor.base_len,
            base_last_id: anchor.base_last_id.clone(),
            base_last_seq: anchor.base_last_seq,
            revision: compression::ANCHOR_REVISION,
            system_prompt_hash: anchor.system_prompt_hash,
            tool_tokens: anchor.tool_tokens,
            hint_tokens: anchor.hint_tokens,
        });
    if let Some(anchor) = state.usage_anchor.as_ref() {
        let store = ctx.state.sessions.store();
        if let Err(err) = session.set_usage_anchor(store, anchor).await {
            log::warn!(
                "保存 usage anchor 失败: 会话={} 回合={} error={err:#}",
                session.id,
                ctx.turn_id
            );
        }
    }
    if let Err(err) = session
        .add_usage_with_admission(
            ctx.state.sessions.store(),
            &usage,
            cost,
            ctx.admission_id.as_deref(),
            &model,
            priced,
        )
        .await
    {
        log::warn!(
            "累计会话 usage 失败: 会话={} 回合={} error={err:#}",
            session.id,
            ctx.turn_id
        );
    }
    emit(
        ctx,
        TurnEvent::Usage {
            turn_id: ctx.turn_id.clone(),
            usage,
            estimated_cost_usd: cost,
        },
    );
    // Only a provider-reported prompt count can judge whether the last
    // summary helped; a local estimate would systematically under-report and
    // clear a legitimate compression cooldown.
    if provider_reported {
        compression::apply_usage_verdict(
            &ctx.state,
            session,
            usage.prompt_tokens,
            &ctx.events,
            &ctx.turn_id,
        )
        .await;
    }
    cost
}

/// Bill a failed attempt that still reported usage. It must not move the
/// compression anchor: the request did not complete, so the provider's prompt
/// count does not describe a history prefix this turn can reuse.
pub(crate) async fn record_error_usage(
    ctx: &TurnContext,
    state: &mut TurnState,
    usage: TokenUsage,
) {
    if usage == TokenUsage::default() {
        return;
    }
    let model = ctx.session.model();
    let price = usage::price_for(&ctx.state.config, &model);
    let priced = ctx.state.config.pricing.contains_key(&model);
    let cost = usage.estimated_cost_usd(&price);
    state.usage.add(usage);
    state.estimated_cost_usd += cost;
    if let Err(err) = ctx
        .session
        .add_usage_with_admission(
            ctx.state.sessions.store(),
            &usage,
            cost,
            ctx.admission_id.as_deref(),
            &model,
            priced,
        )
        .await
    {
        log::warn!("累计失败请求 usage 失败: {err:#}");
    }
    emit(
        ctx,
        TurnEvent::Usage {
            turn_id: ctx.turn_id.clone(),
            usage,
            estimated_cost_usd: cost,
        },
    );
}

pub(crate) async fn record_compaction_usage(
    ctx: &TurnContext,
    state: &mut TurnState,
    outcome: &compression::CompressionOutcome,
) {
    log::debug!(
        "压缩 {} -> {} tokens，尝试 {} 次",
        outcome.before_tokens,
        outcome.after_tokens,
        outcome.attempts
    );
    state.usage.add(outcome.usage);
    state.estimated_cost_usd += outcome.estimated_cost_usd;
    state.usage_anchor = None;
    // The compaction rewrote the history that the in-flight request anchor
    // described; a retry must not turn that stale anchor into a new usage anchor.
    state.request_anchor = None;
    if let Err(err) = ctx
        .session
        .clear_usage_anchor(ctx.state.sessions.store())
        .await
    {
        log::warn!("清除 usage anchor 失败: {err:#}");
    }
    let priced = ctx
        .state
        .config
        .pricing
        .contains_key(&outcome.billing_model);
    if let Err(err) = ctx
        .session
        .add_usage_with_admission(
            ctx.state.sessions.store(),
            &outcome.usage,
            outcome.estimated_cost_usd,
            ctx.admission_id.as_deref(),
            &outcome.billing_model,
            priced,
        )
        .await
    {
        log::warn!("累计压缩 usage 失败: {err:#}");
    }
    emit(
        ctx,
        TurnEvent::Usage {
            turn_id: ctx.turn_id.clone(),
            usage: outcome.usage,
            estimated_cost_usd: outcome.estimated_cost_usd,
        },
    );
}
