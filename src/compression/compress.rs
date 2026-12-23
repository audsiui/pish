use super::compaction::cooldown_seconds;
use super::compaction::emit_compaction;
use super::gate::CompactionGate;
use super::gate::is_summary_refusal;
use super::gate::summary_budget;
use super::gate::threshold_for;
use super::model::CompressionRequest;
use super::model::REFUSED_COOLDOWN_SECONDS;
use super::model::SUMMARY_SYSTEM_PROMPT;
use super::model::archive_note;
use super::*;
use crate::compress;
use crate::daemon::provider_for;
use crate::prompt::{build_cron_system_prompt, build_system_prompt};
use crate::provider::ChatErrorKind;
use crate::provider::FinishReason;
use crate::provider::system_message;
use crate::provider::user_message;
use crate::session::Session;
use crate::store::MessageRow;
use crate::turn::TurnEvents;
use crate::usage;
use crate::usage::TokenUsage;
use anyhow::Result;
use anyhow::bail;
use chrono::Duration as ChronoDuration;
use chrono::Utc;
use std::sync::Arc;

pub(crate) async fn maybe_compress(req: CompressionRequest<'_>) -> Result<CompressionOutcome> {
    let CompressionRequest {
        state,
        session,
        cancel,
        phase,
        force,
        attempt,
        max_attempts,
        tokens,
        history,
        tool_tokens,
        events,
        turn_id,
    } = req;
    let store = state.sessions.store();
    let keep_last = state.config.compression_keep_last_messages.max(1);
    let threshold = threshold_for(state);

    let (mut failures, cooldown_until) = session.compression_state();
    let (mut ineffective, _, _) = session.compression_quality_state();
    let now = Utc::now();
    if force {
        if failures > 0 || cooldown_until.is_some() {
            session.set_compression_state(store, 0, None).await?;
            failures = 0;
        }
        if ineffective > 0 {
            session
                .set_compression_quality(store, 0, false, None)
                .await?;
            ineffective = 0;
        }
    }
    let cooldown_active = cooldown_until.is_some_and(|until| until > now);
    match compaction_gate(
        force,
        cooldown_active,
        ineffective,
        attempt,
        max_attempts,
        tokens,
        threshold,
    ) {
        CompactionGate::Skip("cooldown") => {
            let until = cooldown_until.expect("an active cooldown has a deadline");
            emit_compaction(
                events,
                turn_id,
                phase,
                "cooldown",
                0,
                0,
                attempt,
                max_attempts,
                Some(&format!(
                    "compression cooldown until {}",
                    until.to_rfc3339()
                )),
            );
            return Ok(CompressionOutcome::skipped(tokens));
        }
        CompactionGate::Skip("limit") => {
            emit_compaction(
                events,
                turn_id,
                phase,
                "limit",
                tokens as u64,
                0,
                attempt,
                max_attempts,
                Some("compression attempt limit reached"),
            );
            return Ok(CompressionOutcome::skipped(tokens));
        }
        CompactionGate::Skip(_) => return Ok(CompressionOutcome::skipped(tokens)),
        CompactionGate::Go { probe } => {
            if probe {
                // One probe after the cooldown expired; a second ineffective
                // verdict installs a new cooldown.
                ineffective = 1;
                session
                    .set_compression_quality(store, ineffective, false, None)
                    .await?;
            }
        }
    }

    // The floor is what no summary can remove: system prompt plus tool schema.
    // Retrying it every turn would burn the provider without ever succeeding.
    let floor =
        compress::estimate_tokens_rough(&session.system_prompt()).saturating_add(tool_tokens);
    if floor >= threshold {
        session
            .set_compression_state(
                store,
                failures,
                Some(now + ChronoDuration::seconds(REFUSED_COOLDOWN_SECONDS)),
            )
            .await?;
        session
            .set_compression_quality(
                store,
                ineffective.saturating_add(1),
                true,
                Some("compression floor exceeds threshold"),
            )
            .await?;
        emit_compaction(
            events,
            turn_id,
            phase,
            "floor",
            tokens as u64,
            0,
            attempt,
            max_attempts,
            Some("compression floor exceeds threshold"),
        );
        return Ok(CompressionOutcome::skipped(tokens));
    }

    let Some(plan) =
        compress::plan_window(history, state.config.context_window, threshold, keep_last)
    else {
        emit_compaction(
            events,
            turn_id,
            phase,
            "noop",
            tokens as u64,
            0,
            attempt,
            max_attempts,
            Some("no compressible window"),
        );
        return Ok(CompressionOutcome::skipped(tokens));
    };
    let Some((start_seq, end_seq)) = compress::summary_seq_range(history, plan) else {
        emit_compaction(
            events,
            turn_id,
            phase,
            "noop",
            tokens as u64,
            0,
            attempt,
            max_attempts,
            Some("no compressible range"),
        );
        return Ok(CompressionOutcome::skipped(tokens));
    };

    let summary_range = &history[plan.head_end..plan.tail_start];
    let previous_summary = summary_range
        .iter()
        .rev()
        .find(|row| row.role == "summary")
        .map(|row| row.content.trim().to_string());
    let new_turns: Vec<Arc<MessageRow>> = summary_range
        .iter()
        .filter(|row| row.role != "summary")
        .cloned()
        .collect();
    if new_turns.is_empty() {
        emit_compaction(
            events,
            turn_id,
            phase,
            "noop",
            tokens as u64,
            0,
            attempt,
            max_attempts,
            Some("no new turns outside the existing summary"),
        );
        return Ok(CompressionOutcome::skipped(tokens));
    }
    let transcript = compress::transcript(&new_turns);
    let budget = summary_budget(&transcript);
    let bounded_previous = previous_summary
        .as_deref()
        .map(compress::bound_summary_input);
    let source = summary_source(bounded_previous.as_deref(), &transcript, budget);
    let model = state
        .config
        .compression_model
        .clone()
        .unwrap_or_else(|| session.model());
    let price = usage::price_for(&state.config, &model);
    let messages = vec![system_message(SUMMARY_SYSTEM_PROMPT), user_message(source)];
    emit_compaction(
        events,
        turn_id,
        phase,
        "started",
        tokens as u64,
        0,
        attempt,
        max_attempts,
        None,
    );

    let provider = provider_for(state, &model);
    let timeout_seconds = state.config.compression_timeout_seconds;
    let result = if phase != CompactionPhase::Manual && timeout_seconds > 0 {
        let deadline = std::time::Duration::from_secs(timeout_seconds);
        // The summary request gets its own token so a timeout can cancel the
        // in-flight provider call (and its retries) without cancelling the turn.
        let summary_cancel = cancel.child_token();
        match tokio::time::timeout(
            deadline,
            crate::turn_loop::retry::complete_turn_with_retry(&provider, messages, &summary_cancel),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => {
                summary_cancel.cancel();
                // A deadline that fires after the user cancelled is an
                // interruption, not a provider failure.
                if cancel.is_cancelled() {
                    emit_compaction(
                        events,
                        turn_id,
                        phase,
                        "cancelled",
                        tokens as u64,
                        0,
                        attempt,
                        max_attempts,
                        Some("compression cancelled"),
                    );
                    return Ok(CompressionOutcome::cancelled(tokens));
                }
                // Put the slow summariser on the cooldown ladder so the next
                // round does not wait the whole deadline again, then hand the
                // turn back: the caller knows whether the request still fits.
                let failures = failures.saturating_add(1);
                session
                    .set_compression_state(
                        store,
                        failures,
                        Some(Utc::now() + cooldown_seconds(failures)),
                    )
                    .await?;
                session
                    .set_compression_quality(store, ineffective, false, Some("compression timeout"))
                    .await?;
                emit_compaction(
                    events,
                    turn_id,
                    phase,
                    "timeout",
                    tokens as u64,
                    0,
                    attempt,
                    max_attempts,
                    Some(&format!("压缩超时（{timeout_seconds}s）")),
                );
                log::warn!(
                    "自动压缩超时（{timeout_seconds}s），本轮继续不压缩: session={} phase={}",
                    session.id,
                    phase.as_str(),
                );
                return Ok(CompressionOutcome::timed_out(tokens));
            }
        }
    } else {
        crate::turn_loop::retry::complete_turn_with_retry(&provider, messages, cancel).await
    };
    let summary_turn = match result {
        Ok(turn) => turn,
        Err(err) => {
            if err.kind == ChatErrorKind::Interrupted {
                emit_compaction(
                    events,
                    turn_id,
                    phase,
                    "cancelled",
                    tokens as u64,
                    0,
                    attempt,
                    max_attempts,
                    Some("compression cancelled"),
                );
                return Ok(CompressionOutcome::cancelled(tokens));
            }
            record_failure(
                session,
                store,
                failures,
                ineffective,
                events,
                turn_id,
                phase,
                tokens,
                attempt,
                max_attempts,
                &format!("{err}"),
            )
            .await?;
            return Err(anyhow::anyhow!("压缩请求失败: {err}"));
        }
    };
    let summary_text = summary_turn.text.trim();
    let summary_usage = summary_turn.usage;
    let unusable = summary_text.is_empty()
        || is_summary_refusal(summary_text)
        || matches!(
            summary_turn.finish_reason,
            FinishReason::Length | FinishReason::ContentFilter
        );
    if unusable {
        record_failure(
            session,
            store,
            failures,
            ineffective,
            events,
            turn_id,
            phase,
            tokens,
            attempt,
            max_attempts,
            "压缩摘要不可用",
        )
        .await?;
        bail!("压缩摘要不可用");
    }
    let summary = summary_text;

    // A summary that cannot shrink the prompt would only hide the original.
    let system_prompt = session.system_prompt();
    let before_messages = compress::estimate_tokens_rough(&system_prompt).saturating_add(
        history
            .iter()
            .map(|row| compress::message_tokens(row))
            .sum::<usize>(),
    );
    let summarized = history[plan.head_end..plan.tail_start]
        .iter()
        .map(|row| compress::message_tokens(row))
        .sum::<usize>();
    let summary_tokens = compress::estimate_tokens_rough(summary).saturating_add(16);
    let restated = plan
        .restate_user
        .map(|index| compress::message_tokens(&history[index]))
        .unwrap_or(0);
    let after_messages = before_messages
        .saturating_sub(summarized)
        .saturating_add(summary_tokens)
        .saturating_add(restated);
    if after_messages >= before_messages {
        let next_ineffective = ineffective.saturating_add(1);
        let cooldown = (next_ineffective >= 2)
            .then(|| Utc::now() + ChronoDuration::seconds(REFUSED_COOLDOWN_SECONDS));
        session
            .set_compression_state(store, failures, cooldown)
            .await?;
        session
            .set_compression_quality(
                store,
                next_ineffective,
                false,
                Some("compression refused: would grow"),
            )
            .await?;
        emit_compaction(
            events,
            turn_id,
            phase,
            "noop",
            tokens as u64,
            0,
            attempt,
            max_attempts,
            Some("compression refused: would grow"),
        );
        return Ok(CompressionOutcome::skipped(tokens));
    }

    let stored_summary = format!(
        "{summary}\n\n{}",
        archive_note(
            session.toolsets().as_deref(),
            session.cron(),
            session.is_subagent()
        )
    );
    let restate_content = plan.restate_user.map(|index| {
        format!(
            "[Active request restated after context compaction]\n{}",
            history[index].content
        )
    });
    let restate_attachments = plan
        .restate_user
        .and_then(|index| history[index].attachments_json.clone());
    let restate_files = plan
        .restate_user
        .and_then(|index| history[index].files_json.clone());
    let restated_user = restate_content.as_deref().map(|content| {
        (
            content,
            restate_attachments.as_deref(),
            restate_files.as_deref(),
        )
    });
    store
        .replace_range_with_summary_and_restate(
            &session.id,
            start_seq,
            end_seq,
            &stored_summary,
            restated_user,
        )
        .await?;

    // A subagent keeps its focused prompt: rebuilding with the parent builder
    // would hand a compacting child the preset persona, memory and runtime
    // blocks it is deliberately scoped out of.
    let prompt = if session.is_subagent() {
        crate::prompt::build_subagent_system_prompt(
            &state.paths,
            &session.workspace(),
            &session.model(),
            session.toolsets().as_deref(),
        )
    } else if session.cron() {
        build_cron_system_prompt(
            &state.paths,
            &state.config,
            &session.workspace(),
            &session.model(),
            session.toolsets().as_deref(),
            Some(&session.info().created_at),
        )
    } else {
        build_system_prompt(
            &state.paths,
            &state.config,
            &session.workspace(),
            &session.model(),
            session.toolsets().as_deref(),
            Some(&session.info().created_at),
        )
    };
    session.set_system_prompt(store, &prompt).await?;
    session.reload_messages(store).await?;
    // The prompt the old anchor described no longer exists.
    session.clear_usage_anchor(store).await?;
    session.set_compression_state(store, 0, None).await?;
    session
        .set_compression_quality(store, 0, true, None)
        .await?;

    let messages = session.messages_snapshot();
    let after_tokens =
        compress::estimate_request_tokens(&session.system_prompt(), &messages, tool_tokens);
    emit_compaction(
        events,
        turn_id,
        phase,
        "completed",
        tokens as u64,
        after_tokens as u64,
        attempt,
        max_attempts,
        None,
    );

    let summary_usage = summary_usage.unwrap_or_else(|| {
        TokenUsage::new(
            compress::estimate_tokens_rough(&transcript) as u64,
            compress::estimate_tokens_rough(summary) as u64,
        )
    });
    let cost = summary_usage.estimated_cost_usd(&price);
    log::info!(
        "会话已压缩 {}: {} -> {} tokens，保留消息数={}，阶段={}，模型={}，尝试={}，保留参数={}",
        session.id,
        tokens,
        after_tokens,
        messages.len(),
        phase.as_str(),
        model,
        attempt,
        keep_last,
    );
    Ok(CompressionOutcome {
        compressed: true,
        before_tokens: tokens,
        after_tokens,
        attempts: attempt.saturating_add(1),
        usage: summary_usage,
        estimated_cost_usd: cost,
        billing_model: model,
        cancelled: false,
        timed_out: false,
        restated_user: plan.restate_user.is_some(),
    })
}

/// Build the user message for one summarization call. A first compaction
/// starts fresh; only a follow-up has a previous summary to preserve and
/// continue.
pub(super) fn summary_source(previous: Option<&str>, transcript: &str, budget: usize) -> String {
    let mut source = String::new();
    match previous {
        Some(previous) => {
            source.push_str("PREVIOUS SUMMARY:\n");
            source.push_str(previous);
            source.push_str("\n\nNEW TURNS TO INCORPORATE:\n");
            source.push_str(transcript);
            source.push_str(&format!(
                "\n\nPreserve all still-relevant information from the previous summary, continue \
                 numbered actions, move answered questions to Resolved Questions, and update Active \
                 Task to the user's most recent unfulfilled request. Target ~{budget} tokens."
            ));
        }
        None => {
            source.push_str("TURNS TO SUMMARIZE:\n");
            source.push_str(transcript);
            source.push_str(&format!(
                "\n\nSummarize these turns fresh: number Completed Actions starting at 1, move \
                 answered questions to Resolved Questions, and update Active Task to the user's \
                 most recent unfulfilled request (or write \"None\" if it was fully resolved). \
                 Target ~{budget} tokens."
            ));
        }
    }
    source
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper; a parameter struct would only rename the same values without a second call site to justify it"
)]
async fn record_failure(
    session: &Arc<Session>,
    store: &crate::store::Store,
    failures: u32,
    ineffective: u32,
    events: &TurnEvents,
    turn_id: Option<&str>,
    phase: CompactionPhase,
    tokens: usize,
    attempt: u32,
    max_attempts: u32,
    error: &str,
) -> Result<()> {
    let failures = failures.saturating_add(1);
    let cooldown = Utc::now() + cooldown_seconds(failures);
    session
        .set_compression_state(store, failures, Some(cooldown))
        .await?;
    session
        .set_compression_quality(
            store,
            ineffective,
            false,
            Some(&format!("compression failed: {error}")),
        )
        .await?;
    emit_compaction(
        events,
        turn_id,
        phase,
        "failed",
        tokens as u64,
        0,
        attempt,
        max_attempts,
        Some(error),
    );
    Ok(())
}
