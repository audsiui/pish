use std::sync::Arc;

use crate::compress;
use crate::compression::{self, CompactionPhase};
use crate::session::Session;

use super::TurnContext;
use super::TurnState;
use super::accounting::record_compaction_usage;

/// Prune, then summarize until the round's budget fits the trigger, the attempt
/// budget runs out, or a pass stops cutting the prompt by more than 5%.
///
/// `history` and `tokens` are the round's single snapshot; both are refreshed
/// after every mutation so the request is never built from a stale view.
pub(crate) async fn compact_for_round(
    ctx: &TurnContext,
    session: &Arc<Session>,
    state: &mut TurnState,
    phase: CompactionPhase,
    history: &mut Vec<Arc<crate::store::MessageRow>>,
    tokens: &mut usize,
    tool_tokens: usize,
) {
    let threshold = compression::threshold_tokens(&ctx.state);
    match compression::maybe_prune(
        &ctx.state,
        session,
        &ctx.cancel,
        phase,
        *tokens,
        history.as_slice(),
        &ctx.events,
        Some(&ctx.turn_id),
    )
    .await
    {
        Ok(outcome) if outcome.pruned > 0 => {
            *history = session.messages_snapshot();
            *tokens = (*tokens).saturating_sub(outcome.reclaimed_tokens);
            // The persisted anchor was cleared by the prune; this round must
            // not keep using it for the next request.
            state.usage_anchor = None;
        }
        Ok(_) => {}
        Err(err) => log::warn!("裁剪工具结果失败，继续本轮: {err:#}"),
    }
    while *tokens > threshold {
        // The progress gate compares two sizes, so both must come from one
        // estimator: `tokens` may be the provider's anchored count, while a
        // pass reports its result as a rough estimate.
        let before = compress::estimate_request_tokens(
            &session.system_prompt(),
            history.as_slice(),
            tool_tokens,
        );
        let outcome = compression::maybe_compress(compression::CompressionRequest {
            state: &ctx.state,
            session,
            cancel: &ctx.cancel,
            phase,
            force: false,
            attempt: state.compression_attempts,
            max_attempts: ctx.state.config.max_compression_attempts,
            tokens: before,
            history: history.as_slice(),
            tool_tokens,
            events: &ctx.events,
            turn_id: Some(&ctx.turn_id),
        })
        .await;
        match outcome {
            Ok(outcome) if outcome.compressed => {
                record_compaction_usage(ctx, state, &outcome).await;
                state.compression_attempts += 1;
                *history = session.messages_snapshot();
                *tokens = outcome.after_tokens;
                if !compression::warrants_another_pass(before, *tokens, threshold) {
                    if *tokens > threshold {
                        compression::emit_blocked(
                            &ctx.events,
                            Some(&ctx.turn_id),
                            phase,
                            *tokens,
                            "compression made insufficient progress",
                        );
                    }
                    break;
                }
            }
            // A timeout or a failed/skipped pass leaves the budget where it
            // was; the pre-send fit check decides whether the turn can continue.
            Ok(_) => break,
            Err(err) => {
                log::warn!("压缩失败，继续本轮: {err:#}");
                break;
            }
        }
    }
}
