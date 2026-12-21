use std::sync::Arc;

use crate::channel::ChannelRoute;
use crate::daemon::AppState;
use crate::session::SessionNotice;

use super::result::{apply_static_summary_budget, apply_summary_budget};
use super::{SubagentResult, SubagentTokens, delivery};

/// Startup recovery: nothing from the previous process can still be running, so
/// every unfinished run becomes `unknown` and every undelivered delegation is
/// re-delivered exactly once.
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
        let runs: Vec<crate::store::SubagentRunRow> = match state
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
        let mut results = runs
            .into_iter()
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
        results.sort_by_key(|result| result.task_index);
        // `result_json` keeps the full child output, so a restart must apply
        // the same budget the live path applied before formatting the notice.
        // Only load the parent when a summary actually needs the headroom;
        // unknown/unfinished runs have no summary to budget.
        let budget_summary = results.iter().any(|result| result.summary.is_some());
        if budget_summary {
            match state.sessions.resume(&delegation.parent_session_id).await {
                Ok(parent) => apply_summary_budget(
                    &mut results,
                    &parent,
                    &state.paths,
                    state.config.context_window,
                    state.config.max_output_tokens,
                    state.config.delegation.max_summary_chars,
                ),
                Err(err) => {
                    log::warn!(
                        "恢复子代理结果时无法读取父会话 {}: {err:#}",
                        delegation.parent_session_id
                    );
                    apply_static_summary_budget(
                        &mut results,
                        &state.paths,
                        state.config.delegation.max_summary_chars,
                    );
                }
            }
        } else {
            apply_static_summary_budget(
                &mut results,
                &state.paths,
                state.config.delegation.max_summary_chars,
            );
        }
        let text = delivery::format_result_notice(&delegation.delegation_id, &results);
        if !state.subagents.send_notice(SessionNotice {
            session_id: delegation.parent_session_id,
            origin: delegation
                .origin
                .as_deref()
                .and_then(ChannelRoute::parse_wire),
            text,
            delivery_id: Some(delegation.delegation_id),
        }) {
            log::warn!("恢复的子代理结果无法投递，保留待下次启动补投");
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
