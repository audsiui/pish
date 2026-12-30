use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Instant;

use futures::FutureExt;
use tokio::sync::OwnedSemaphorePermit;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::channel::ChannelRoute;
use crate::daemon::AppState;
use crate::session::{
    PromptKind, QueuePlacement, QueuedPrompt, Session, SessionInfo, SessionNotice, StartOutcome,
};
use crate::turn::{TurnEvent, TurnInput};
use crate::turn_loop::{TurnExitReason, TurnOptions, TurnStatus};

use super::prompt::task_message;
use super::result::apply_summary_budget_shared;
use super::{SubagentResult, SubagentTokens, delivery};

/// Everything one child needs, assembled by the dispatcher.
pub(crate) struct RunSeed {
    pub delegation_id: String,
    pub subagent_id: String,
    pub child: Arc<Session>,
    pub task_index: usize,
    pub goal: String,
    pub context: Option<String>,
    pub origin: Option<ChannelRoute>,
    pub cancel: CancellationToken,
}

/// Run every child of one delegation and deliver each result as its own
/// incremental notice as soon as that child finishes. Each child task owns one
/// semaphore permit, so a finishing child frees its concurrency slot without
/// waiting for its slower siblings.
pub(crate) async fn supervise(
    state: Arc<AppState>,
    delegation_id: String,
    parent: Arc<Session>,
    parent_origin: Option<ChannelRoute>,
    seeds: Vec<RunSeed>,
    permits: Vec<OwnedSemaphorePermit>,
    options: TurnOptions,
) {
    let store = state.sessions.store().clone();
    let total = seeds.len();
    let mut pending: Vec<(usize, String)> = seeds
        .iter()
        .map(|seed| (seed.task_index, seed.subagent_id.clone()))
        .collect();
    pending.sort_by_key(|(task_index, _)| *task_index);
    let mut set: JoinSet<SubagentResult> = JoinSet::new();
    for (seed, permit) in seeds.into_iter().zip(permits) {
        let state = state.clone();
        let options = options.clone();
        let cleanup = state.clone();
        let session_id = seed.child.id.clone();
        set.spawn(async move {
            // Dropped when this child task finishes (including on panic), so
            // the slot returns immediately rather than at batch completion.
            let _permit = permit;
            let meta = (
                seed.subagent_id.clone(),
                seed.child.id.clone(),
                seed.task_index,
                seed.child.model(),
            );
            match AssertUnwindSafe(run_child(state, seed, options))
                .catch_unwind()
                .await
            {
                Ok(result) => result,
                Err(_) => {
                    // A panicked child never reached its cleanup point.
                    cleanup.processes.kill_session(&session_id).await;
                    panic_result(meta)
                }
            }
        });
    }
    let mut completed = 0usize;
    let mut finished = 0usize;
    while !set.is_empty() {
        if state.shutdown.is_cancelled() {
            // Nothing survives a shutdown: abort the children, mark every
            // unfinished run unknown, and let startup recovery re-deliver.
            set.abort_all();
            while set.join_next().await.is_some() {}
            for (_, subagent_id) in pending {
                if let Err(err) = store
                    .finish_subagent_run(&subagent_id, "unknown", None)
                    .await
                {
                    log::warn!("标记子代理 {subagent_id} 为 unknown 失败: {err:#}");
                }
                state.subagents.finish(&subagent_id);
            }
            if let Err(err) = store
                .finish_subagent_delegation(&delegation_id, "unknown")
                .await
            {
                log::warn!("标记子代理批次 {delegation_id} 为 unknown 失败: {err:#}");
            }
            return;
        }
        let Some(joined) = set.join_next().await else {
            break;
        };
        let Ok(result) = joined else {
            // Only abort/cancel surfaces here, and both are handled above or
            // below; the run row stays `unknown` for startup recovery.
            continue;
        };
        let mut result = result;
        pending.retain(|(_, id)| id != &result.subagent_id);
        finished += 1;
        if result.status == "completed" {
            completed += 1;
        }
        let payload = serde_json::to_string(&result).ok();
        if let Err(err) = store
            .finish_subagent_run(&result.subagent_id, &result.status, payload.as_deref())
            .await
        {
            log::warn!("写入子代理结果失败 {}: {err:#}", result.subagent_id);
        }
        state.subagents.finish(&result.subagent_id);
        if pending.is_empty() {
            // Persist the batch's final state before the last notice can reach
            // the parent, so an immediate `action=result` sees it settled.
            let status = if completed == finished {
                "completed"
            } else if completed > 0 {
                "partial"
            } else {
                "failed"
            };
            log::info!(
                "子代理批次已结束: 批次={} 父会话={} 状态={status} 结果数={finished}",
                delegation_id,
                parent.id,
            );
            if let Err(err) = store
                .finish_subagent_delegation(&delegation_id, status)
                .await
            {
                log::warn!("写入子代理批次状态失败 {delegation_id}: {err:#}");
            }
        }
        // Budget each incremental notice against the whole batch's share so
        // early arrivals cannot together exceed the context headroom.
        apply_summary_budget_shared(
            std::slice::from_mut(&mut result),
            &parent,
            &state.paths,
            state.config.context_window,
            state.config.max_output_tokens,
            state.config.delegation.max_summary_chars,
            total,
        );
        let progress = delivery::BatchProgress {
            total,
            finished,
            remaining: pending.clone(),
        };
        let text = delivery::format_result_notice(
            &delegation_id,
            std::slice::from_ref(&result),
            &progress,
        );
        if !state.subagents.send_notice(SessionNotice {
            session_id: parent.id.clone(),
            origin: parent_origin.clone(),
            text,
            delivery_id: Some(result.subagent_id.clone()),
        }) {
            log::warn!(
                "子代理 {} 结果无法送达父会话 {}，delivered_at 留空等待补投",
                result.subagent_id,
                parent.id
            );
        }
    }
}

async fn run_child(state: Arc<AppState>, seed: RunSeed, options: TurnOptions) -> SubagentResult {
    #[cfg(test)]
    if seed.goal == "__test_panic_child__" {
        panic!("injected child panic for tests");
    }
    let before = seed.child.info();
    let start = Instant::now();
    let (events, mut progress_rx) = crate::turn::turn_events();
    {
        let registry = state.subagents.clone();
        let subagent_id = seed.subagent_id.clone();
        tokio::spawn(async move {
            while let Ok(event) = progress_rx.recv().await {
                match event {
                    TurnEvent::ToolStarted { name, .. } => {
                        registry.note_tool_started(&subagent_id, &name);
                    }
                    TurnEvent::ToolCompleted { preview, .. } => {
                        registry.note_tool_completed(&subagent_id, &preview);
                    }
                    TurnEvent::Step {
                        iteration,
                        max_iterations,
                        ..
                    } => {
                        registry.note_step(&subagent_id, iteration, max_iterations);
                    }
                    TurnEvent::Text { text, .. } => registry.note_text(&subagent_id, &text),
                    TurnEvent::Retrying {
                        attempt,
                        max_attempts,
                        delay_ms,
                        reason,
                        ..
                    } => {
                        registry.note_retry(&subagent_id, attempt, max_attempts, delay_ms, &reason)
                    }
                    TurnEvent::Usage { .. } => registry.note_usage(&subagent_id),
                    TurnEvent::Completed { .. }
                    | TurnEvent::Interrupted { .. }
                    | TurnEvent::Failed { .. } => break,
                    _ => {}
                }
            }
        });
    }
    let input = TurnInput {
        text: task_message(&seed.goal, seed.context.as_deref()),
        images: Vec::new(),
        attachments: Vec::new(),
        background: false,
        origin: seed.origin.clone(),
        origin_message_id: None,
        clarify: false,
    };
    let prompt = QueuedPrompt {
        admission_id: uuid::Uuid::new_v4().to_string(),
        turn_id: uuid::Uuid::new_v4().to_string(),
        input,
        kind: PromptKind::User,
        created_at: crate::store::now(),
        cancel: seed.cancel.clone(),
        events: events.clone(),
        from_steer: false,
    };
    let outcome = match seed.child.begin_or_enqueue(prompt, QueuePlacement::Back, 1) {
        Ok(StartOutcome::Started(prompt)) => {
            let prompt = *prompt;
            crate::daemon::run_turn_once(
                state.clone(),
                seed.child.clone(),
                prompt.input,
                prompt.cancel,
                prompt.events,
                prompt.turn_id,
                None,
                options,
                false,
            )
            .await
        }
        Ok(StartOutcome::Queued) => {
            return failed_result(
                &seed,
                "failed",
                "session_busy",
                "subagent session is busy",
                start,
            );
        }
        Err(err) => return failed_result(&seed, "failed", "enqueue_failed", &err, start),
    };
    seed.child.finish_turn();
    // A child has no later turn and no viewer: anything it left in the
    // background would outlive its purpose, so the turn boundary reaps it.
    let killed = state.processes.kill_session(&seed.child.id).await;
    if killed > 0 {
        log::info!(
            "子代理 {} 结束时清理了 {killed} 个后台进程",
            seed.subagent_id
        );
    }
    let missed = seed.child.take_steering();
    let mut after = seed.child.info();
    // The in-memory info is never refreshed: the turn writes its error straight
    // to the row, so a failure would otherwise report the bare fallback string.
    if let Ok(Some(row)) = state.sessions.store().get_session(&seed.child.id).await {
        after.last_error = row.last_error;
        after.last_exit_reason = row.last_exit_reason;
    }
    let duration_seconds = start.elapsed().as_secs_f64();
    let final_response = outcome
        .final_response
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string);
    let (status, exit_reason, truncated, summary, error) =
        classify(outcome.status, outcome.exit_reason, final_response, &after);
    log::info!(
        "子代理已结束: 批次={} 子代理={} 任务={} 状态={} 结束原因={} API调用={} 耗时秒={:.2} 输入tokens={} 输出tokens={} 成本美元={:.6}",
        seed.delegation_id,
        seed.subagent_id,
        seed.task_index,
        status,
        exit_reason,
        outcome.iterations,
        duration_seconds,
        after.prompt_tokens.saturating_sub(before.prompt_tokens),
        after
            .completion_tokens
            .saturating_sub(before.completion_tokens),
        (after.estimated_cost_usd - before.estimated_cost_usd).max(0.0),
    );
    let result = SubagentResult {
        task_index: seed.task_index,
        subagent_id: seed.subagent_id.clone(),
        session_id: seed.child.id.clone(),
        status: status.to_string(),
        exit_reason,
        truncated,
        summary,
        error,
        api_calls: outcome.iterations,
        duration_seconds,
        model: after.model.clone(),
        tokens: SubagentTokens {
            input: after.prompt_tokens.saturating_sub(before.prompt_tokens),
            output: after
                .completion_tokens
                .saturating_sub(before.completion_tokens),
            cached: after.cached_tokens.saturating_sub(before.cached_tokens),
        },
        cost_usd: (after.estimated_cost_usd - before.estimated_cost_usd).max(0.0),
        summary_truncated: false,
        summary_full_path: None,
        error_full_path: None,
        missed_steer: (!missed.is_empty()).then(|| missed.join("\n")),
        missed_steer_full_path: None,
    };
    // The child is idle and its transcript is durable: drop it from the cache
    // so a batch of children cannot evict the parent conversation. `forget`
    // only removes a session nothing else owns, so first release both the
    // registry's live snapshot and this seed's Arc, then forget by id.
    state.subagents.finish(&result.subagent_id);
    let child_id = result.session_id.clone();
    drop(seed);
    state.sessions.forget(&child_id);
    result
}

type Classification = (&'static str, String, bool, Option<String>, Option<String>);

/// Map a turn outcome onto the reported status contract.
fn classify(
    status: TurnStatus,
    exit_reason: TurnExitReason,
    final_response: Option<String>,
    info: &SessionInfo,
) -> Classification {
    let last_error = || {
        info.last_error
            .clone()
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| "subagent failed".to_string())
    };
    match (status, exit_reason) {
        (TurnStatus::Completed, TurnExitReason::Completed) => match final_response {
            Some(summary) => (
                "completed",
                "completed".to_string(),
                false,
                Some(summary),
                None,
            ),
            None => (
                "failed",
                "empty_response".to_string(),
                false,
                None,
                Some("subagent completed without a final response".to_string()),
            ),
        },
        (TurnStatus::Completed, TurnExitReason::MaxIterations) => (
            "completed",
            "max_iterations".to_string(),
            true,
            final_response,
            None,
        ),
        (TurnStatus::Completed, TurnExitReason::Truncated) => (
            "completed",
            "truncated".to_string(),
            true,
            final_response,
            None,
        ),
        (TurnStatus::Completed, TurnExitReason::EmptyResponse) => (
            "failed",
            "empty_response".to_string(),
            false,
            None,
            Some("subagent completed without a final response".to_string()),
        ),
        (TurnStatus::Completed, other) => (
            "completed",
            other.as_str().to_string(),
            false,
            final_response,
            None,
        ),
        (TurnStatus::Failed, other) => (
            "failed",
            other.as_str().to_string(),
            false,
            None,
            Some(last_error()),
        ),
        (TurnStatus::Interrupted, TurnExitReason::InactivityTimeout) => (
            "timeout",
            "inactivity_timeout".to_string(),
            false,
            None,
            Some("subagent inactivity timeout".to_string()),
        ),
        (TurnStatus::Interrupted, other) => (
            "interrupted",
            other.as_str().to_string(),
            false,
            final_response,
            None,
        ),
    }
}

fn failed_result(
    seed: &RunSeed,
    status: &str,
    exit_reason: &str,
    error: &str,
    start: Instant,
) -> SubagentResult {
    SubagentResult {
        task_index: seed.task_index,
        subagent_id: seed.subagent_id.clone(),
        session_id: seed.child.id.clone(),
        status: status.to_string(),
        exit_reason: exit_reason.to_string(),
        truncated: false,
        summary: None,
        error: Some(error.to_string()),
        api_calls: 0,
        duration_seconds: start.elapsed().as_secs_f64(),
        model: seed.child.model(),
        tokens: SubagentTokens::default(),
        cost_usd: 0.0,
        summary_truncated: false,
        summary_full_path: None,
        error_full_path: None,
        missed_steer: None,
        missed_steer_full_path: None,
    }
}

/// A panicked child still has to report something the parent can act on.
fn panic_result(meta: (String, String, usize, String)) -> SubagentResult {
    let (subagent_id, session_id, task_index, model) = meta;
    SubagentResult {
        task_index,
        subagent_id,
        session_id,
        status: "failed".to_string(),
        exit_reason: "error".to_string(),
        truncated: false,
        summary: None,
        error: Some("subagent task panicked".to_string()),
        api_calls: 0,
        duration_seconds: 0.0,
        model,
        tokens: SubagentTokens::default(),
        cost_usd: 0.0,
        summary_truncated: false,
        summary_full_path: None,
        error_full_path: None,
        missed_steer: None,
        missed_steer_full_path: None,
    }
}
