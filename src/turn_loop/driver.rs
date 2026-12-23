use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use teloxide::types::MessageId;

use crate::channel::ChannelRoute;
use crate::compress;
use crate::compression;
use crate::compression::CompactionPhase;
use crate::daemon;
use crate::provider::ChatErrorKind;
use crate::session::{MemoryRecallStep, Session};
use crate::store::MessageMeta;
use crate::tools;
use crate::tools::ToolRuntime;
use crate::transcript;
use crate::turn::TurnEvent;
use crate::usage::TokenUsage;

use super::accounting::budget_exhausted;
use super::assistant::handle_assistant_turn;
use super::compaction::compact_for_round;
use super::finalize;
use super::finalize::TurnExit;
use super::lease::TurnLeaseGuard;
use super::overflow::{local_overflow_message, provider_overflow_message};
use super::retry;
use super::{
    TurnContext, TurnExitReason, TurnOutcome, TurnState, TurnStatus, TurnStep, cancellation_reason,
    emit, interruption_reason, watchdog_interval,
};

/// Run one full turn: lease, prompt replay, model/tool rounds, compression,
/// retries and terminal bookkeeping. The caller only wires panic boundaries.
pub(crate) async fn run_turn(ctx: TurnContext) -> TurnOutcome {
    let state_handle = ctx.state.clone();
    let session = ctx.session.clone();
    let store = state_handle.sessions.store().clone();
    let config = state_handle.config.clone();
    let turn_id = ctx.turn_id.clone();
    let started_at = Instant::now();
    log::info!(
        "回合开始: 会话={} 回合={} admission={} 类型={} 来源={} 模型={} 输入字符={} 图片={} 附件={} 最大轮次={} 后台={}",
        session.id,
        turn_id,
        ctx.admission_id.as_deref().unwrap_or("-"),
        session.info().kind,
        ctx.input
            .origin
            .as_ref()
            .map(ChannelRoute::as_wire)
            .unwrap_or_else(|| "-".to_string()),
        session.model(),
        ctx.input.text.chars().count(),
        ctx.input.images.len(),
        ctx.input.attachments.len(),
        ctx.options.max_iterations,
        ctx.input.background,
    );
    let mut state = TurnState::new(
        turn_id.clone(),
        ctx.admission_id.clone(),
        ctx.options.max_iterations,
    );
    // Start from the anchor persisted by an earlier turn: `budget_tokens`
    // verifies it still describes the history before trusting it.
    state.usage_anchor = session.usage_anchor();

    let mut lease = None;
    if ctx.admission_id.is_some() {
        let holder = format!("{}:{}", state_handle.instance_id, turn_id);
        match TurnLeaseGuard::acquire(
            &store,
            &session.id,
            &holder,
            ctx.cancel.clone(),
            ctx.cancel_reason.clone(),
        )
        .await
        {
            Ok(mut guard) => {
                let start_state = async {
                    if let Some(admission_id) = ctx.admission_id.as_deref() {
                        store.mark_admission_started(admission_id, &turn_id).await?;
                    }
                    store.set_active_turn(&session.id, Some(&turn_id)).await?;
                    Ok::<(), anyhow::Error>(())
                }
                .await;
                if let Err(err) = start_state {
                    let error = format!("启动回合状态写入失败: {err:#}");
                    emit(
                        &ctx,
                        TurnEvent::Failed {
                            turn_id: turn_id.clone(),
                            error: error.clone(),
                            exit_reason: TurnExitReason::Failed.as_str().to_string(),
                        },
                    );
                    if let Some(admission_id) = ctx.admission_id.as_deref() {
                        let _ = store
                            .finish_admission(
                                admission_id,
                                crate::store::AdmissionStatus::Failed,
                                "start_state_failed",
                                Some(&error),
                            )
                            .await;
                    }
                    // The lease is already durable; release it before returning
                    // or it blocks this session for its TTL.
                    guard.release().await;
                    ctx.session.finish_turn_state(&turn_id);
                    return TurnOutcome {
                        status: TurnStatus::Failed,
                        exit_reason: TurnExitReason::Failed,
                        final_response: None,
                        message_id: None,
                        usage: TokenUsage::default(),
                        estimated_cost_usd: 0.0,
                        iterations: 0,
                    };
                }
                lease = Some(guard);
            }
            Err(err) => {
                let error = format!("{err:#}");
                emit(
                    &ctx,
                    TurnEvent::Failed {
                        turn_id: turn_id.clone(),
                        error: error.clone(),
                        exit_reason: TurnExitReason::LeaseLost.as_str().to_string(),
                    },
                );
                if let Some(admission_id) = ctx.admission_id.as_deref() {
                    let _ = store
                        .finish_admission(
                            admission_id,
                            crate::store::AdmissionStatus::Failed,
                            "lease_busy",
                            Some(&error),
                        )
                        .await;
                }
                ctx.session.finish_turn_state(&turn_id);
                return TurnOutcome {
                    status: TurnStatus::Failed,
                    exit_reason: TurnExitReason::LeaseLost,
                    final_response: None,
                    message_id: None,
                    usage: TokenUsage::default(),
                    estimated_cost_usd: 0.0,
                    iterations: 0,
                };
            }
        }
    }

    session.register_turn(
        &turn_id,
        ctx.admission_id.as_deref(),
        ctx.events.clone(),
        ctx.cancel.clone(),
    );
    emit(
        &ctx,
        TurnEvent::Started {
            turn_id: turn_id.clone(),
            admission_id: ctx.admission_id.clone(),
        },
    );

    // Persist the pixels now: a restored session must replay the same images,
    // not a dead "[image attached]" marker.
    let attachments_json = if ctx.input.images.is_empty() {
        None
    } else {
        match crate::attachments::save_images(&ctx.state.paths, &session.id, &ctx.input.images) {
            Ok(stored) => {
                Some(serde_json::to_string(&stored).expect("StoredImage is always serializable"))
            }
            Err(err) => {
                let error = format!("保存图片附件失败: {err:#}");
                if let Some(mut guard) = lease.take() {
                    guard.release().await;
                }
                return finalize::finish(
                    &ctx,
                    &mut state,
                    TurnExit::Failed { error },
                    TurnExitReason::Failed,
                    None,
                )
                .await;
            }
        }
    };
    let stored_text = ctx.input.text.clone();
    if let Err(err) = session
        .push_message_meta(
            &store,
            "user",
            &stored_text,
            None,
            None,
            None,
            MessageMeta {
                attachments_json,
                files_json: crate::attachments::stored_files_json(&ctx.input.attachments),
                finish_reason: ctx.input.background.then(|| "notice".to_string()),
                ..Default::default()
            },
        )
        .await
    {
        let error = format!("{err:#}");
        if let Some(mut guard) = lease.take() {
            guard.release().await;
        }
        return finalize::finish(
            &ctx,
            &mut state,
            TurnExit::Failed { error },
            TurnExitReason::Failed,
            None,
        )
        .await;
    }
    // A session may already carry synthetic preset turns; the title is still
    // derived from the first real user message because the title starts empty.
    if !session.is_subagent() && !ctx.input.background && session.info().title.trim().is_empty() {
        let title_source = if stored_text.trim().is_empty() && !ctx.input.attachments.is_empty() {
            crate::attachments::ATTACHMENT_ONLY_TEXT
        } else {
            stored_text.as_str()
        };
        let title = crate::title::derive_title(title_source);
        if let Err(err) = session.set_title(&store, &title).await {
            log::warn!("设置会话标题失败: {err:#}");
        } else {
            crate::title::spawn_generate(
                state_handle.clone(),
                session.clone(),
                title_source.to_string(),
                title,
            );
        }
    }
    let _ = store.touch_session(&session.id).await;

    let runtime = build_runtime(&ctx, &session, state.activity.clone());
    let payload = daemon::tool_payload_for(
        &ctx.state,
        session.toolsets().as_deref(),
        &ctx.options.excluded_tools,
    );
    let tool_tokens = payload.tokens;
    let tool_payload = (!payload.definitions.is_empty()).then_some(payload.clone());
    // Automatic memory recall runs on real user turns; cron, subagents,
    // background notices, trivial prompts and sessions without the memory
    // toolset skip it. The session caches the last report and refreshes it
    // every `recall_interval` non-trivial user turns (or immediately after the
    // memory bank changes / finishes embedding).
    let recall_interval = ctx.state.config.memory.recall_interval;
    let mut fresh_recall = false;
    let recalled = if session.cron()
        || session.is_subagent()
        || ctx.input.background
        || !tools::toolsets::allows(session.toolsets().as_deref(), "memory")
        || recall_interval == 0
        || crate::memory_bank::is_trivial_prompt(&stored_text)
    {
        None
    } else {
        let generation = ctx.state.memory_bank.generation();
        match session.begin_memory_recall(recall_interval, generation) {
            MemoryRecallStep::Reuse(report) => report,
            MemoryRecallStep::Query => {
                fresh_recall = true;
                let report = ctx
                    .state
                    .memory_bank
                    .recall_report(
                        &stored_text,
                        &ctx.state.config.memory.embedding,
                        &ctx.state.config.memory.rerank,
                        ctx.state.config.memory.recall_min_rerank_score,
                    )
                    .await;
                session.finish_memory_recall(generation, report.clone());
                report
            }
        }
    };
    if fresh_recall
        && let Some(report) = recalled.as_ref()
        && !report.entries.is_empty()
    {
        emit(
            &ctx,
            TurnEvent::MemoryRecalled {
                turn_id: turn_id.clone(),
                entries: report.entries.clone(),
            },
        );
    }

    let watchdog = {
        let activity = state.activity.clone();
        let cancel = ctx.cancel.clone();
        let reason = ctx.cancel_reason.clone();
        let timeout_seconds = ctx
            .options
            .inactivity_timeout_seconds
            .filter(|seconds| *seconds > 0)
            .unwrap_or(config.turn_inactivity_timeout_seconds);
        let timeout = Duration::from_secs(timeout_seconds);
        let check_interval = watchdog_interval(timeout);
        (timeout_seconds > 0).then(move || {
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(check_interval);
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    ticker.tick().await;
                    if cancel.is_cancelled() {
                        break;
                    }
                    let idle = activity.lock().expect("lock poisoned").elapsed();
                    if idle >= timeout {
                        *reason.lock().expect("lock poisoned") =
                            Some("inactivity_timeout".to_string());
                        cancel.cancel();
                        break;
                    }
                }
            })
        })
    };

    let mut checkpoint_injected = false;
    let (exit, exit_reason) = 'turn: loop {
        if ctx.cancel.is_cancelled() {
            break 'turn (
                TurnExit::Interrupted {
                    reason: cancellation_reason(&ctx),
                },
                interruption_reason(&ctx),
            );
        }
        if state.iteration >= state.max_iterations {
            break 'turn budget_exhausted(&ctx, &session, &mut state).await;
        }
        state.iteration += 1;
        emit(
            &ctx,
            TurnEvent::Step {
                turn_id: turn_id.clone(),
                iteration: state.iteration,
                max_iterations: state.max_iterations,
            },
        );

        // Apply queued corrections only at a round boundary: the previous
        // round's assistant/tool group is complete, so a user row cannot split
        // an open tool-call group.
        if let Err(err) = super::apply_steering(&ctx, &turn_id).await {
            break 'turn (
                TurnExit::Failed {
                    error: format!("插入纠正失败: {err:#}"),
                },
                TurnExitReason::Failed,
            );
        }

        // One snapshot per round: prune, compress, and the request itself all
        // budget against the same view of the history. The platform note is
        // request-only; the session keeps its bare prompt.
        let note_tokens = crate::prompt::platform_note(ctx.input.origin.as_ref(), session.cron())
            .map_or(0, compress::estimate_tokens_rough);
        let mut system_prompt = crate::prompt::request_system_prompt(
            session.system_prompt(),
            ctx.input.origin.as_ref(),
            session.cron(),
        );
        let mut history = session.messages_snapshot();
        let mut tokens = state.budget(&history, &system_prompt, tool_tokens);
        let attempts_before = state.compression_attempts;
        compact_for_round(
            &ctx,
            &session,
            &mut state,
            CompactionPhase::PreApi,
            &mut history,
            &mut tokens,
            tool_tokens,
        )
        .await;
        // A successful compaction rebuilds and persists the prompt. The request
        // must carry the rebuilt one, and the post-compaction count (measured
        // from the bare base) needs the request-only note added back.
        if state.compression_attempts != attempts_before {
            system_prompt = crate::prompt::request_system_prompt(
                session.system_prompt(),
                ctx.input.origin.as_ref(),
                session.cron(),
            );
            tokens = tokens.saturating_add(note_tokens);
        }
        // Compaction can run for minutes; a cancel that landed inside it must
        // not be reported as a size failure by the checks below.
        if ctx.cancel.is_cancelled() {
            break 'turn (
                TurnExit::Interrupted {
                    reason: cancellation_reason(&ctx),
                },
                interruption_reason(&ctx),
            );
        }
        let checkpoint_hint = if !checkpoint_injected
            && state.iteration.saturating_mul(10) >= state.max_iterations.saturating_mul(9)
            && history.last().is_some_and(|last| last.role == "tool")
        {
            checkpoint_injected = true;
            Some(format!(
                "[SYSTEM NOTICE — iteration budget checkpoint] You have used {} of {} iterations. Call todo_list with your updated checklist now (mark verified items completed, keep one in_progress), then continue until the task is complete.",
                state.iteration, state.max_iterations
            ))
        } else {
            None
        };
        let mut hints: Vec<String> = Vec::new();
        let todo_visible = {
            let calls = session.tool_call_cache();
            transcript::answered_tool_result_visible(&history, "todo_list", &calls)
        };
        if !todo_visible {
            match store.list_todos(&session.id).await {
                Ok(rows) => {
                    if let Some(block) = crate::tools::todo::format_for_injection(&rows) {
                        hints.push(block);
                    }
                }
                Err(err) => log::warn!("读取 todo 清单用于注入失败: {err:#}"),
            }
        }
        if let Some(hint) = state.request_hint.take() {
            hints.push(hint);
        }
        if let Some(hint) = checkpoint_hint {
            hints.push(hint);
        }
        if let Some(note) = crate::tools::skills::index_delta_note(&session, &ctx.state.paths) {
            hints.push(note);
        }
        if let Some(report) = recalled.as_ref() {
            hints.push(report.block.clone());
        }
        let hint = (!hints.is_empty()).then(|| hints.join("\n\n"));
        let hint_tokens = hint.as_deref().map_or(0, compress::estimate_tokens_rough);
        state.request_anchor = history.last().map(|row| compression::RequestAnchor {
            base_len: history.len(),
            base_last_id: row.id.clone(),
            base_last_seq: row.seq,
            system_prompt_hash: compression::system_prompt_hash(&system_prompt),
            tool_tokens: tool_tokens as u64,
            hint_tokens: hint_tokens as u64,
        });
        let replay_recent = ctx.state.config.vision.replay_recent_images;
        // Repair before counting: a merged user row carries both attachment
        // lists, so the replay plan must see the repaired slot order. The
        // cache guard is scoped because a `MutexGuard` is not `Send`.
        let prepared = {
            let calls = session.tool_call_cache();
            transcript::repair_sequence(&history, &calls)
        };
        let replay = crate::attachments::ImageReplayPlan::new(
            crate::attachments::count_history_images(prepared.as_ref()),
            replay_recent,
        );
        let images = session
            .load_replay_images(&ctx.state.paths, prepared.as_ref(), replay)
            .await;
        let messages = {
            let calls = session.tool_call_cache();
            match transcript::build_repaired_api_messages(
                &system_prompt,
                prepared.as_ref(),
                hint.as_deref(),
                &images,
                replay,
                &calls,
            ) {
                Ok(messages) => messages,
                Err(err) => {
                    break 'turn (
                        TurnExit::Failed {
                            error: format!("{err:#}"),
                        },
                        TurnExitReason::Failed,
                    );
                }
            }
        };

        // Compression had its passes; a request still over the usable window
        // would only bounce off the provider. Stop with numbers and a way out.
        // The round budget predates the request hint, which this adds back.
        let max_tokens = state
            .max_tokens_override
            .or(ctx.state.config.max_output_tokens);
        let request_tokens = tokens.saturating_add(hint_tokens);
        let window = compression::window_budget(&ctx.state, max_tokens);
        if request_tokens > window {
            break 'turn (
                TurnExit::Failed {
                    error: local_overflow_message(
                        window,
                        request_tokens,
                        state.compression_attempts,
                    ),
                },
                TurnExitReason::ContextOverflow,
            );
        }

        let provider = daemon::provider_for(&ctx.state, &session.model());
        state.round_text.clear();
        state.round_reasoning.clear();
        state.round_reasoning_carrier = None;
        state.touch();
        let rebuild_session = session.clone();
        let rebuild_paths = ctx.state.paths.clone();
        let rebuild_origin = ctx.input.origin.clone();
        let rebuild_hint = hint.clone();
        let rebuild = move || -> retry::RebuildFuture {
            let session = rebuild_session.clone();
            let paths = rebuild_paths.clone();
            let origin = rebuild_origin.clone();
            let hint = rebuild_hint.clone();
            Box::pin(async move {
                let history = session.messages_snapshot();
                let prepared = {
                    let calls = session.tool_call_cache();
                    transcript::repair_sequence(&history, &calls)
                };
                let replay = crate::attachments::ImageReplayPlan::new(
                    crate::attachments::count_history_images(prepared.as_ref()),
                    replay_recent,
                );
                let images = session
                    .load_replay_images(&paths, prepared.as_ref(), replay)
                    .await;
                let system_prompt = crate::prompt::request_system_prompt(
                    session.system_prompt(),
                    origin.as_ref(),
                    session.cron(),
                );
                let calls = session.tool_call_cache();
                transcript::build_repaired_api_messages(
                    &system_prompt,
                    prepared.as_ref(),
                    hint.as_deref(),
                    &images,
                    replay,
                    &calls,
                )
            })
        };
        let result = retry::stream_with_retry(
            &ctx,
            &mut state,
            &provider,
            messages,
            tool_payload.clone(),
            max_tokens,
            hint_tokens,
            session
                .reasoning_level(ctx.state.config.reasoning_effort)
                .and_then(|level| level.to_effort()),
            &ctx.cancel,
            rebuild,
            |delta| {
                emit(
                    &ctx,
                    TurnEvent::Text {
                        turn_id: turn_id.clone(),
                        text: delta.to_string(),
                    },
                );
            },
            |delta, _| {
                emit(
                    &ctx,
                    TurnEvent::Reasoning {
                        turn_id: turn_id.clone(),
                        text: delta.to_string(),
                    },
                );
            },
        )
        .await;

        match result {
            Ok(turn) => match handle_assistant_turn(
                &ctx,
                &session,
                &store,
                &mut state,
                &runtime,
                turn,
                payload.catalog.as_ref(),
            )
            .await
            {
                TurnStep::Continue => continue,
                TurnStep::Finish { exit, reason } => break 'turn (exit, reason),
            },
            Err(err) => {
                let interrupted = err.kind == ChatErrorKind::Interrupted;
                let has_partial = !state.round_text.trim().is_empty();
                if has_partial {
                    let mark = if interrupted { "interrupted" } else { "failed" };
                    if let Err(err) =
                        finalize::persist_partial(&ctx, &mut state, mark, Some(&runtime)).await
                    {
                        state.persistence_error = Some(format!("保存部分回复失败: {err:#}"));
                    }
                }
                if interrupted {
                    break 'turn (
                        TurnExit::Interrupted {
                            reason: cancellation_reason(&ctx),
                        },
                        interruption_reason(&ctx),
                    );
                }
                if matches!(err.status, Some(400) | Some(413))
                    && retry::is_context_overflow(&err.message)
                {
                    // The provider proved the request does not fit. Our own
                    // estimate fit the configured window, so the model's real
                    // window is what disagrees; keep its numbers.
                    log::warn!("模型拒绝超窗请求: {err}");
                    break 'turn (
                        TurnExit::Failed {
                            error: provider_overflow_message(
                                window,
                                state.compression_attempts,
                                &err.to_string(),
                            ),
                        },
                        TurnExitReason::ContextOverflow,
                    );
                }
                break 'turn (
                    TurnExit::Failed {
                        error: format!("{err}"),
                    },
                    TurnExitReason::Failed,
                );
            }
        }
    };

    if let Some(watchdog) = watchdog {
        watchdog.abort();
    }
    if let Some(mut guard) = lease.take() {
        guard.release().await;
    }
    let outcome = finalize::finish(&ctx, &mut state, exit, exit_reason, Some(&runtime)).await;
    log::info!(
        "回合结束: 会话={} 回合={} 状态={:?} 原因={} 迭代={} 耗时毫秒={} 消息={} prompt_tokens={} completion_tokens={} cached_tokens={} reasoning_tokens={} 成本美元={:.6}",
        session.id,
        turn_id,
        outcome.status,
        outcome.exit_reason.as_str(),
        outcome.iterations,
        started_at.elapsed().as_millis(),
        outcome.message_id.as_deref().unwrap_or("-"),
        outcome.usage.prompt_tokens,
        outcome.usage.completion_tokens,
        outcome.usage.cached_tokens,
        outcome.usage.reasoning_tokens,
        outcome.estimated_cost_usd,
    );
    // The review is a detached task: the user's turn is already complete, and
    // the queue must be free to start the next prompt. It owns its own cancel
    // token and snapshots history before this return.
    crate::review::maybe_spawn(&ctx, &state, &outcome);
    outcome
}

pub(crate) fn build_runtime(
    ctx: &TurnContext,
    session: &Arc<Session>,
    activity: Arc<Mutex<Instant>>,
) -> ToolRuntime {
    let telegram_config = ctx.state.config.telegram.clone();
    let file_client = ctx.state.telegram_client.get().cloned();
    let origin_message_id = ctx.input.origin_message_id;
    let file_sender: Option<tools::FileSender> =
        if matches!(ctx.input.origin, Some(ChannelRoute::Telegram { .. })) {
            Some(Arc::new(move |chat_id: i64, path: PathBuf| {
                let config = telegram_config.clone();
                let client = file_client.clone();
                Box::pin(async move {
                    let client = client.ok_or_else(|| {
                        anyhow::anyhow!("Telegram 客户端未初始化（daemon 启动时 telegram 未启用）")
                    })?;
                    let reply_to = origin_message_id.map(MessageId);
                    crate::telegram::send_file(&client, &config, chat_id, &path, reply_to).await?;
                    Ok(format!("已发送文件: {}", path.display()))
                })
            }))
        } else {
            None
        };
    let vision = ctx
        .state
        .config
        .vision_model
        .as_ref()
        .map(|model| daemon::provider_for(&ctx.state, model));
    ToolRuntime {
        paths: ctx.state.paths.clone(),
        workspace: session.workspace(),
        store: ctx.state.sessions.store().clone(),
        session: session.clone(),
        state: ctx.state.clone(),
        excluded_tools: ctx.options.excluded_tools.clone(),
        origin: ctx.input.origin.clone(),
        cancel: ctx.cancel.clone(),
        processes: ctx.state.processes.clone(),
        file_sender,
        cron: ctx.state.cron.clone(),
        vision,
        pending_images: std::sync::Mutex::new(Vec::new()),
        pending_files: std::sync::Mutex::new(Vec::new()),
        memory_failures: std::sync::Mutex::new(0),
        activity,
        events: ctx.events.clone(),
        clarify_timeout: std::time::Duration::from_secs(
            ctx.state.config.clarify_timeout_seconds.clamp(30, 1800),
        ),
        clarify_available: ctx.clarify_available,
    }
}
