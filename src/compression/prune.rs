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
    if tokens <= threshold {
        return Ok(PruneOutcome::default());
    }
    let Some(plan) = compress::plan_window(
        history,
        state.config.context_window,
        threshold,
        state.config.compression_keep_last_messages.max(1),
    ) else {
        return Ok(PruneOutcome::default());
    };
    if cancel.is_cancelled() {
        return Ok(PruneOutcome::default());
    }

    let current_user = history
        .iter()
        .rposition(|message| message.message().role == "user");
    let protected_tail = history.len().saturating_sub(8);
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
        if message.content.len() < compress::PRUNE_MIN_RESULT_CHARS {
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
        if index >= protected_tail || index < plan.head_end {
            continue;
        }
        if current_user.is_some_and(|user| index >= user) {
            continue;
        }
        if message.content.starts_with(PRUNED_MARKER) {
            continue;
        }
        let preview = message
            .content
            .chars()
            .take(200)
            .collect::<String>()
            .replace(['\n', '\r'], " ");
        let archive_path = archive_dir.join(format!("{}.txt", message.id));
        let stub = format!(
            "[pish pruned output — {chars} chars archived at {}]\n{preview}",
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
    let reclaim_total = candidates
        .iter()
        .map(|candidate| candidate.reclaim)
        .sum::<usize>();
    if reclaim_total < compress::PRUNE_MIN_RECLAIM_TOKENS
        || tokens.saturating_sub(reclaim_total) > threshold
    {
        return Ok(PruneOutcome::default());
    }

    std::fs::create_dir_all(&archive_dir)?;
    crate::paths::restrict_dir(&archive_dir);
    let mut pruned = 0usize;
    let mut reclaimed = 0usize;
    for candidate in candidates {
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
