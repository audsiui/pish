use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

use crate::compress;
use crate::compression::{self, CompactionPhase};
use crate::session::Session;
use tokio_util::sync::CancellationToken;

use super::TurnContext;
use super::TurnState;
use super::accounting::record_compaction_usage;

const COMPACTION_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);

/// Keeps the turn's inactivity watchdog fed while pruning/compression runs.
/// The summary request can block for minutes; the guard aborts on every exit.
pub(crate) struct Heartbeat(tokio::task::JoinHandle<()>);

impl Drop for Heartbeat {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(crate) fn spawn_activity_heartbeat(
    activity: Arc<std::sync::Mutex<Instant>>,
    cancel: CancellationToken,
) -> Heartbeat {
    Heartbeat(tokio::spawn(async move {
        let mut ticker = tokio::time::interval(COMPACTION_HEARTBEAT_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            if cancel.is_cancelled() {
                break;
            }
            *activity.lock().expect("lock poisoned") = Instant::now();
        }
    }))
}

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
    let _heartbeat = spawn_activity_heartbeat(state.activity.clone(), ctx.cancel.clone());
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
            // The persisted anchor was cleared by the prune; recompute with the
            // same rough estimator the pass-progress gate below uses instead of
            // mixing the provider's anchor with rough reclaimed tokens.
            state.usage_anchor = None;
            let system_prompt = crate::prompt::request_system_prompt(
                session.system_prompt(),
                ctx.input.origin.as_ref(),
                session.cron(),
            );
            *tokens =
                compress::estimate_request_tokens(&system_prompt, history.as_slice(), tool_tokens);
        }
        Ok(_) => {}
        Err(err) => log::warn!("裁剪工具结果失败，继续本轮: {err:#}"),
    }
    while *tokens > threshold {
        // The progress gate compares two sizes, so both must come from one
        // estimator: `tokens` may be the provider's anchored count, while a
        // pass reports its result as a rough estimate.
        let system_prompt = crate::prompt::request_system_prompt(
            session.system_prompt(),
            ctx.input.origin.as_ref(),
            session.cron(),
        );
        let before =
            compress::estimate_request_tokens(&system_prompt, history.as_slice(), tool_tokens);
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
