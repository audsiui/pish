use std::sync::Arc;

use crate::channel::ChannelRoute;
use crate::daemon::AppState;
use crate::session::SessionNotice;
use crate::store::SubagentRunRow;

use super::delivery::BatchProgress;
use super::result::{apply_static_summary_budget, apply_summary_budget_shared};
use super::{SubagentResult, SubagentTokens, delivery};

/// Startup recovery: nothing from the previous process can still be running, so
/// every unfinished run becomes `unknown` and only runs whose incremental
/// notice was never delivered are replayed. Each replay carries one run id and
/// uses the deterministic `subagent-delivery:{subagent_id}` key, so a replay of
/// the same run is idempotent against its own earlier attempt.
pub(crate) async fn recover(state: Arc<AppState>) {
    let pending: Vec<crate::store::SubagentDelegationRow> =
        match state.sessions.store().recover_subagent_delegations().await {
            Ok(rows) => rows,
            Err(err) => {
                log::warn!("恢复子代理台账失败: {err:#}");
                return;
            }
        };
    if pending.is_empty() {
        return;
    }
    for delegation in pending {
        let runs: Vec<SubagentRunRow> = match state
            .sessions
            .store()
            .list_subagent_runs(&delegation.delegation_id)
            .await
        {
            Ok(rows) => rows,
            Err(err) => {
                log::warn!(
                    "读取子代理运行记录失败 {}: {err:#}",
                    delegation.delegation_id
                );
                continue;
            }
        };
        let total = runs.len();
        let undelivered = runs
            .into_iter()
            .filter(|run| run.delivered_at.is_none())
            .collect::<Vec<_>>();
        if undelivered.is_empty() {
            continue;
        }
        let delivered_before = total.saturating_sub(undelivered.len());
        let mut results = undelivered
            .iter()
            .map(|row| {
                row.result_json
                    .as_deref()
                    .and_then(|json| serde_json::from_str::<SubagentResult>(json).ok())
                    .unwrap_or_else(|| {
                        unknown_result(
                            row.task_index as usize,
                            &row.subagent_id,
                            &row.child_session_id,
                        )
                    })
            })
            .collect::<Vec<_>>();
        // `result_json` keeps the full child output, so a restart must apply
        // the same per-notice share of the budget the live path applied before
        // formatting each notice. Only load the parent when a summary actually
        // needs the headroom; unknown/unfinished runs have no summary to budget.
        let budget_summary = results.iter().any(|result| result.summary.is_some());
        let parent = if budget_summary {
            match state.sessions.resume(&delegation.parent_session_id).await {
                Ok(parent) => Some(parent),
                Err(err) => {
                    log::warn!(
                        "恢复子代理结果时无法读取父会话 {}: {err:#}",
                        delegation.parent_session_id
                    );
                    None
                }
            }
        } else {
            None
        };
        let origin = delegation
            .origin
            .as_deref()
            .and_then(ChannelRoute::parse_wire);
        for (offset, (row, result)) in undelivered.iter().zip(results.iter_mut()).enumerate() {
            if let Some(parent) = parent.as_ref() {
                apply_summary_budget_shared(
                    std::slice::from_mut(result),
                    parent,
                    &state.paths,
                    state.config.context_window,
                    state.config.max_output_tokens,
                    state.config.delegation.max_summary_chars,
                    total,
                );
            } else {
                apply_static_summary_budget(
                    std::slice::from_mut(result),
                    &state.paths,
                    state.config.delegation.max_summary_chars,
                );
            }
            let progress = BatchProgress {
                total,
                finished: delivered_before + offset + 1,
                remaining: undelivered[offset + 1..]
                    .iter()
                    .map(|run| (run.task_index as usize, run.subagent_id.clone()))
                    .collect(),
            };
            let text = delivery::format_result_notice(
                &delegation.delegation_id,
                std::slice::from_ref(result),
                &progress,
            );
            if !state.subagents.send_notice(SessionNotice {
                session_id: delegation.parent_session_id.clone(),
                origin: origin.clone(),
                text,
                delivery_id: Some(row.subagent_id.clone()),
            }) {
                log::warn!(
                    "恢复的子代理结果 {} 无法投递，保留待下次启动补投",
                    row.subagent_id
                );
            }
        }
    }
}

fn unknown_result(task_index: usize, subagent_id: &str, session_id: &str) -> SubagentResult {
    SubagentResult {
        task_index,
        subagent_id: subagent_id.to_string(),
        session_id: session_id.to_string(),
        status: "unknown".to_string(),
        exit_reason: "unknown".to_string(),
        truncated: false,
        summary: None,
        error: Some("daemon restarted before completion".to_string()),
        api_calls: 0,
        duration_seconds: 0.0,
        model: String::new(),
        tokens: SubagentTokens::default(),
        cost_usd: 0.0,
        summary_truncated: false,
        summary_full_path: None,
        error_full_path: None,
        missed_steer: None,
        missed_steer_full_path: None,
    }
}
