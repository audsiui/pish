use super::gate::threshold_for;
use super::model::COOLDOWN_SECONDS;
use super::model::CompressionRequest;
use super::*;
use crate::daemon::AppState;
use crate::session::Session;
use crate::turn::TurnEvent;
use crate::turn::TurnEvents;
use anyhow::Result;
use anyhow::bail;
use chrono::Duration as ChronoDuration;
use futures::FutureExt;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(crate) async fn start_compaction(
    state: Arc<AppState>,
    session: Arc<Session>,
    events: TurnEvents,
) -> Result<String> {
    if session.is_queue_paused() {
        bail!("上一回合被程序重启或中断打断，队列已暂停：请先丢弃未知回合，或重试上一轮");
    }
    if !session.begin_compaction() {
        bail!("会话正忙，请等当前回合结束");
    }
    let turn_id = format!("compact-{}", uuid::Uuid::new_v4());
    let cancel = CancellationToken::new();
    session.register_turn(&turn_id, None, events.clone(), cancel.clone());

    let state2 = state.clone();
    let session2 = session.clone();
    let events2 = events.clone();
    let turn_id2 = turn_id.clone();
    tokio::spawn(async move {
        let cancel2 = cancel.clone();
        let result = AssertUnwindSafe(async {
            let timeout_seconds = state2.config.compression_timeout_seconds;
            let tool_tokens =
                crate::daemon::tool_payload_for(&state2, session2.toolsets().as_deref(), &[])
                    .tokens;
            let history = session2.messages_snapshot();
            let tokens = crate::compression::budget_tokens(
                session2.usage_anchor().as_ref(),
                &history,
                &session2.system_prompt(),
                tool_tokens,
            );
            let future = maybe_compress(CompressionRequest {
                state: &state2,
                session: &session2,
                cancel: &cancel2,
                phase: CompactionPhase::Manual,
                force: true,
                attempt: 0,
                max_attempts: state2.config.max_compression_attempts.max(1),
                tokens,
                history: &history,
                tool_tokens,
                events: &events2,
                turn_id: Some(&turn_id2),
            });
            if timeout_seconds == 0 {
                return future.await;
            }
            match tokio::time::timeout(std::time::Duration::from_secs(timeout_seconds), future)
                .await
            {
                Ok(result) => result,
                Err(_) => {
                    cancel2.cancel();
                    let _ = events2.send(TurnEvent::Compaction {
                        turn_id: turn_id2.clone(),
                        phase: "manual".to_string(),
                        status: "timeout".to_string(),
                        before_tokens: 0,
                        after_tokens: 0,
                        attempt: 0,
                        max_attempts: 0,
                        error: Some(format!("压缩超时（{timeout_seconds}s）")),
                    });
                    Err(anyhow::anyhow!("压缩超时"))
                }
            }
        })
        .catch_unwind()
        .await;
        match result {
            Ok(Ok(outcome)) => {
                if outcome.compressed {
                    let priced = state2.config.pricing.contains_key(&outcome.billing_model);
                    if let Err(err) = session2
                        .add_usage_attributed(
                            state2.sessions.store(),
                            &outcome.usage,
                            outcome.estimated_cost_usd,
                            &outcome.billing_model,
                            priced,
                        )
                        .await
                    {
                        log::warn!("累计手动压缩 usage 失败: {err:#}");
                    }
                }
            }
            Ok(Err(err)) => log::warn!("手动压缩失败: session={} error={err:#}", session2.id),
            Err(_) => {
                log::error!("压缩任务 panic，会话 {}", session2.id);
                let _ = events2.send(TurnEvent::Compaction {
                    turn_id: turn_id2.clone(),
                    phase: "manual".to_string(),
                    status: "failed".to_string(),
                    before_tokens: 0,
                    after_tokens: 0,
                    attempt: 0,
                    max_attempts: 0,
                    error: Some("压缩发生 panic".to_string()),
                });
            }
        }
        session2.finish_turn_state(&turn_id2);
        if let Some(queued) = session2.finish_compaction() {
            crate::daemon::spawn_run_queue(state2.clone(), session2.clone(), queued);
        } else {
            crate::daemon::deliver_pending_notices(state2.clone(), session2.clone()).await;
        }
        // Publish only after finish_compaction()/notice delivery settled the
        // activity (Idle, next queued turn Running, or a notice turn Running).
        crate::webui::publish_upsert(&state2, &session2).await;
    });
    Ok(turn_id)
}

pub(super) fn cooldown_seconds(failures: u32) -> ChronoDuration {
    let index = failures
        .saturating_sub(1)
        .min(COOLDOWN_SECONDS.len() as u32 - 1) as usize;
    ChronoDuration::seconds(COOLDOWN_SECONDS[index])
}

/// Provider usage landed; a still-oversized prompt means the last summary did
/// not actually help. Two such verdicts install a cooldown.
pub(crate) async fn apply_usage_verdict(
    state: &Arc<AppState>,
    session: &Arc<Session>,
    prompt_tokens: u64,
    events: &TurnEvents,
    turn_id: &str,
) {
    let threshold = threshold_for(state);
    let store = state.sessions.store();
    match session
        .apply_compression_verdict(store, prompt_tokens, threshold)
        .await
    {
        Ok(crate::session::CompressionVerdict::Ineffective { count }) => {
            let _ = events.send(TurnEvent::Compaction {
                turn_id: turn_id.to_string(),
                phase: "verdict".to_string(),
                status: "ineffective".to_string(),
                before_tokens: prompt_tokens,
                after_tokens: threshold as u64,
                attempt: count,
                max_attempts: 2,
                error: None,
            });
        }
        Ok(_) => {}
        Err(err) => log::warn!("记录压缩有效性失败: {err:#}"),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper; a parameter struct would only rename the same values without a second call site to justify it"
)]
pub(super) fn emit_compaction(
    events: &TurnEvents,
    turn_id: Option<&str>,
    phase: CompactionPhase,
    status: &str,
    before_tokens: u64,
    after_tokens: u64,
    attempt: u32,
    max_attempts: u32,
    error: Option<&str>,
) {
    let Some(turn_id) = turn_id else {
        return;
    };
    let _ = events.send(TurnEvent::Compaction {
        turn_id: turn_id.to_string(),
        phase: phase.as_str().to_string(),
        status: status.to_string(),
        before_tokens,
        after_tokens,
        attempt,
        max_attempts,
        error: error.map(ToString::to_string),
    });
}
