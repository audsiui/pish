use super::compaction::emit_compaction;
use super::gate::threshold_for;
use super::model::PRUNED_MARKER;
use super::*;
use crate::compress;
use crate::daemon::AppState;
use crate::session::Session;
use crate::turn::TurnEvents;
use anyhow::Result;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Index of the earliest message that belongs to the newest `keep_rounds`
/// complete tool rounds. `None` means the history has fewer than that many
/// marked rounds, so every marked tool result is still recent.
fn recent_round_boundary<M: crate::store::MessageRef>(
    history: &[M],
    keep_rounds: usize,
) -> Option<usize> {
    let mut seen = 0usize;
    for (index, message) in history.iter().enumerate().rev() {
        let message = message.message();
        if message.role == "assistant" && message.tool_calls.is_some() {
            seen += 1;
            if seen == keep_rounds {
                return Some(index);
            }
        }
    }
    None
}

fn has_tool_round_markers<M: crate::store::MessageRef>(history: &[M]) -> bool {
    history.iter().any(|message| {
        message.message().role == "assistant" && message.message().tool_calls.is_some()
    })
}

fn protected_from<M: crate::store::MessageRef>(history: &[M]) -> usize {
    let tail = history
        .len()
        .saturating_sub(compress::PRUNE_PROTECTED_TAIL_MESSAGES);
    if !has_tool_round_markers(history) {
        return tail;
    }
    match recent_round_boundary(history, compress::PRUNE_KEEP_RECENT_ROUNDS) {
        // At least `keep` rounds exist: protect them and the trailing messages.
        Some(boundary) => boundary.min(tail),
        // Fewer than `keep` rounds exist: every tool round is recent.
        None => history.len(),
    }
}

fn is_protected_tool_status(status: Option<&str>) -> bool {
    // New rows record ok/error/timeout/skipped. Legacy rows have no status and
    // remain eligible. Every non-ok outcome is protected from archival.
    status.is_some_and(|status| status != "ok")
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the turn context the prune needs; grouping it would invent a struct with one caller"
)]
pub(crate) async fn maybe_prune<M: crate::store::MessageRef>(
    state: &Arc<AppState>,
    session: &Arc<Session>,
    cancel: &CancellationToken,
    phase: CompactionPhase,
    tokens: usize,
    history: &[M],
    events: &TurnEvents,
    turn_id: Option<&str>,
) -> Result<PruneOutcome> {
    let store = state.sessions.store();
    let threshold = threshold_for(state);
    if cancel.is_cancelled() {
        return Ok(PruneOutcome::default());
    }

    let protect_from = protected_from(history);
    struct Candidate {
        index: usize,
        message_id: String,
        stub: String,
        stub_rough: usize,
        reclaim: usize,
        chars: usize,
    }
    let archive_dir = state.paths.attachments.join(&session.id).join("pruned");
    let mut candidates: Vec<Candidate> = Vec::new();
    for (index, message) in history.iter().enumerate() {
        let message = message.message();
        if message.role != "tool" {
            continue;
        }
        if message.name.as_deref() == Some("skill_view") {
            continue;
        }
        if is_protected_tool_status(message.tool_status.as_deref()) {
            continue;
        }
        if index >= protect_from {
            continue;
        }
        if message.content.starts_with(PRUNED_MARKER) {
            continue;
        }
        let chars = if message.content.is_ascii() {
            message.content.len()
        } else {
            message.content.chars().count()
        };
        if chars < compress::PRUNE_MIN_RESULT_CHARS {
            continue;
        }
        let preview = message
            .content
            .chars()
            .take(200)
            .collect::<String>()
            .replace(['\n', '\r'], " ");
        let tool_name = message.name.as_deref().unwrap_or("tool");
        let archive_path = archive_dir.join(format!("{}.txt", message.id));
        let stub = format!(
            "[pish pruned output — {chars} chars archived at {}]\nTool: {tool_name}\nPreview: {preview}\nRecover exact details from the archive with bounded search/read before relying on this receipt.",
            archive_path.display()
        );
        let old_tokens = compress::message_tokens(message);
        let stub_rough =
            compress::estimate_message_rough(&message.role, &stub, message.tool_calls.as_deref());
        let new_tokens = stub_rough.saturating_add(compress::message_image_tokens(message));
        candidates.push(Candidate {
            index,
            message_id: message.id.clone(),
            stub,
            stub_rough,
            reclaim: old_tokens.saturating_sub(new_tokens),
            chars,
        });
    }
    if candidates.is_empty() {
        return Ok(PruneOutcome::default());
    }

    // Archive early once older eligible tool output exceeds its own watermark,
    // and also try to make progress when the prompt is over the compaction
    // threshold. Unlike a compaction, a prune pass does not have to finish the
    // job in one go: reclaiming a useful chunk now beats skipping it entirely.
    let total_candidate_chars = candidates
        .iter()
        .map(|candidate| candidate.chars)
        .sum::<usize>();
    let over_watermark = total_candidate_chars > compress::PRUNE_TOOL_OUTPUT_WATERMARK_CHARS;
    let over_budget = tokens > threshold;
    if !over_watermark && !over_budget {
        return Ok(PruneOutcome::default());
    }

    let mut selected: Vec<Candidate> = Vec::new();
    let mut selected_chars = 0usize;
    let mut selected_reclaim = 0usize;
    for candidate in candidates {
        let watermark_met = total_candidate_chars.saturating_sub(selected_chars)
            <= compress::PRUNE_TOOL_OUTPUT_WATERMARK_CHARS;
        let budget_met = !over_budget || tokens.saturating_sub(selected_reclaim) <= threshold;
        let enough_reclaim = selected_reclaim >= compress::PRUNE_MIN_RECLAIM_TOKENS;
        if watermark_met && budget_met && enough_reclaim {
            break;
        }
        selected_chars = selected_chars.saturating_add(candidate.chars);
        selected_reclaim = selected_reclaim.saturating_add(candidate.reclaim);
        selected.push(candidate);
    }
    if selected_reclaim < compress::PRUNE_MIN_RECLAIM_TOKENS {
        return Ok(PruneOutcome::default());
    }

    std::fs::create_dir_all(&archive_dir)?;
    crate::paths::restrict_dir(&archive_dir);
    let mut pruned = 0usize;
    let mut reclaimed = 0usize;
    for candidate in selected {
        if cancel.is_cancelled() {
            break;
        }
        let archive_path = archive_dir.join(format!("{}.txt", candidate.message_id));
        let content = &history[candidate.index].message().content;
        if let Err(err) = crate::paths::write_private(&archive_path, content.as_bytes()) {
            log::warn!(
                "归档被裁剪的工具结果失败 {}: {err:#}",
                archive_path.display()
            );
            continue;
        }
        if let Err(err) = store
            .update_message_content(&candidate.message_id, &candidate.stub, candidate.stub_rough)
            .await
        {
            let _ = std::fs::remove_file(&archive_path);
            log::warn!("写回裁剪后的工具结果失败: {err:#}");
            continue;
        }
        session.replace_message_content(
            &candidate.message_id,
            &candidate.stub,
            candidate.stub_rough,
        );
        pruned += 1;
        reclaimed = reclaimed.saturating_add(candidate.reclaim);
        log::debug!(
            "已裁剪工具结果 {}（{} 字符，索引 {}）",
            candidate.message_id,
            candidate.chars,
            candidate.index
        );
    }
    if pruned > 0
        && let Err(err) = session.clear_usage_anchor(store).await
    {
        // The anchor described a prompt that contained the unpruned text.
        log::warn!("清除 usage anchor 失败: {err:#}");
    }
    let outcome = PruneOutcome {
        reclaimed_tokens: reclaimed,
        pruned,
    };
    if pruned > 0 {
        log::info!(
            "工具结果已裁剪: 会话={} 条数={} 回收 tokens={}",
            session.id,
            pruned,
            reclaimed,
        );
        emit_compaction(
            events,
            turn_id,
            phase,
            "pruned",
            tokens as u64,
            tokens.saturating_sub(reclaimed) as u64,
            0,
            0,
            None,
        );
    }
    Ok(outcome)
}
