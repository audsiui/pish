pub(crate) mod admission;
mod args;
mod coerce;
mod empty;
mod finalize;
mod lease;
mod normalize;
mod output;
pub(crate) mod retry;
mod tool_batch;
mod truncation;
mod validation;

#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;

use anyhow::Context;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

use crate::compress;
use crate::compression::{self, CompactionPhase};
use crate::daemon::{self, AppState};
use crate::provider::{AssistantTurn, ChatErrorKind, FinishReason};
use crate::reasoning::ReasoningCarrier;
use crate::session::Session;
use crate::store::{MessageMeta, Store};
use crate::tools::{self, ToolCatalog, ToolRuntime};
use crate::transcript;
use crate::turn::{TurnEvent, TurnEvents, TurnInput};
use crate::usage::{self, TokenUsage};

use finalize::TurnExit;
pub(crate) use lease::TurnLeaseGuard;

const MAX_INVALID_TOOL_ROUNDS: u32 = 3;
const WATCHDOG_INTERVAL: Duration = Duration::from_secs(30);

pub(crate) struct TurnContext {
    pub state: Arc<AppState>,
    pub session: Arc<Session>,
    pub turn_id: String,
    pub input: TurnInput,
    pub admission_id: Option<String>,
    pub cancel: CancellationToken,
    pub cancel_reason: Arc<Mutex<Option<String>>>,
    pub events: TurnEvents,
    /// The submitting surface renders `ClarifyRequested` and answers it. Set
    /// by the entry that owns a live viewer; a delivery-only consumer (headless
    /// CLI, restarted queue delivery) never answers, so clarify must report
    /// unavailable instead of blocking for the timeout.
    pub clarify_available: bool,
    pub options: TurnOptions,
}

pub(crate) struct TurnOptions {
    pub max_iterations: u32,
    pub excluded_tools: Vec<&'static str>,
}

impl Default for TurnOptions {
    fn default() -> Self {
        Self {
            max_iterations: 500,
            excluded_tools: Vec::new(),
        }
    }
}

pub(crate) struct TurnState {
    #[allow(dead_code)]
    pub turn_id: String,
    #[allow(dead_code)]
    pub admission_id: Option<String>,
    pub iteration: u32,
    pub max_iterations: u32,
    pub compression_attempts: u32,
    pub empty_response_retries: u32,
    pub truncation_retries: u32,
    pub invalid_tool_rounds: u32,
    pub usage: TokenUsage,
    pub estimated_cost_usd: f64,
    pub final_message_id: Option<String>,
    pub final_response: Option<String>,
    pub round_text: String,
    pub round_reasoning: String,
    pub round_reasoning_carrier: Option<ReasoningCarrier>,
    pub request_hint: Option<String>,
    /// Tool rounds executed this turn; drives the skill-review cadence.
    pub tool_iterations: u32,
    /// Set when the turn successfully wrote to the skill library.
    pub skill_manage_written: bool,
    /// Set when a skill_manage call failed or timed out.
    pub skill_manage_write_failed: bool,
    /// Set when the turn successfully wrote memory; satisfies the memory nudge.
    pub memory_written: bool,
    /// Set when a memory call failed or timed out.
    pub memory_write_failed: bool,
    pub max_tokens_override: Option<u32>,
    pub truncated_text: String,
    pub activity: Arc<Mutex<Instant>>,
    /// Where the request currently in flight sits in the history, so the
    /// response's usage can be turned into a budget anchor.
    pub request_anchor: Option<compression::RequestAnchor>,
    /// Provider-reported prompt size of the last answered request.
    pub usage_anchor: Option<compression::UsageAnchor>,
    /// A canonical write failed after the turn had already produced text.
    /// The terminal status must reflect it instead of claiming success.
    pub persistence_error: Option<String>,
}

impl TurnState {
    fn new(turn_id: String, admission_id: Option<String>, max_iterations: u32) -> Self {
        Self {
            turn_id,
            admission_id,
            iteration: 0,
            max_iterations: max_iterations.max(1),
            compression_attempts: 0,
            empty_response_retries: 0,
            truncation_retries: 0,
            invalid_tool_rounds: 0,
            usage: TokenUsage::default(),
            estimated_cost_usd: 0.0,
            final_message_id: None,
            final_response: None,
            round_text: String::new(),
            round_reasoning: String::new(),
            round_reasoning_carrier: None,
            request_hint: None,
            tool_iterations: 0,
            skill_manage_written: false,
            skill_manage_write_failed: false,
            memory_written: false,
            memory_write_failed: false,
            max_tokens_override: None,
            truncated_text: String::new(),
            activity: Arc::new(Mutex::new(Instant::now())),
            request_anchor: None,
            usage_anchor: None,
            persistence_error: None,
        }
    }

    fn touch(&self) {
        if let Ok(mut activity) = self.activity.lock() {
            *activity = Instant::now();
        }
    }

    /// Prompt size for the next request, from the anchor when it still fits.
    fn budget(
        &self,
        history: &[std::sync::Arc<crate::store::MessageRow>],
        system_prompt: &str,
        tool_tokens: usize,
    ) -> usize {
        compression::budget_tokens(
            self.usage_anchor.as_ref(),
            history,
            system_prompt,
            tool_tokens,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TurnStatus {
    Completed,
    Failed,
    Interrupted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TurnExitReason {
    Completed,
    Interrupted,
    Failed,
    MaxIterations,
    EmptyResponse,
    Truncated,
    ContentFilter,
    ContextOverflow,
    InvalidToolCalls,
    LeaseLost,
    InactivityTimeout,
}

impl TurnExitReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Interrupted => "interrupted",
            Self::Failed => "failed",
            Self::MaxIterations => "max_iterations",
            Self::EmptyResponse => "empty_response",
            Self::Truncated => "truncated",
            Self::ContentFilter => "content_filter",
            Self::ContextOverflow => "context_overflow",
            Self::InvalidToolCalls => "invalid_tool_calls",
            Self::LeaseLost => "lease_lost",
            Self::InactivityTimeout => "inactivity_timeout",
        }
    }
}

#[derive(Debug)]
pub(crate) struct TurnOutcome {
    pub status: TurnStatus,
    pub exit_reason: TurnExitReason,
    /// Read by the turn-loop tests; the daemon persists the same values
    /// through the session, so no production code consumes them.
    #[allow(dead_code)]
    pub final_response: Option<String>,
    pub message_id: Option<String>,
    #[allow(dead_code)]
    pub usage: TokenUsage,
    #[allow(dead_code)]
    pub estimated_cost_usd: f64,
}

enum TurnStep {
    Continue,
    Finish {
        exit: TurnExit,
        reason: TurnExitReason,
    },
}

/// Terminal copy for a request this process already knows is too large: the
/// numbers are our own estimate, so they explain the failure.
fn local_overflow_message(window: usize, request: usize, attempts: u32) -> String {
    let compressed = if attempts == 0 {
        String::new()
    } else {
        format!("本轮已压缩 {attempts} 次仍未放下；")
    };
    format!(
        "上下文超出模型窗口（估算 {request} / 可用 {window} tokens）。{compressed}\
         请拆小本轮输入、换更大窗口的模型，或 /new 开新会话。"
    )
}

/// Terminal copy for a request the provider rejected. The pre-send estimate fit
/// the configured window, so the model's real window (or its tokeniser) is the
/// thing that disagrees; the provider's own words are the only real numbers.
fn provider_overflow_message(window: usize, attempts: u32, detail: &str) -> String {
    let compressed = if attempts == 0 {
        String::new()
    } else {
        format!("本轮已压缩 {attempts} 次仍未放下；")
    };
    let detail = detail.split_whitespace().collect::<Vec<_>>().join(" ");
    let detail: String = detail.chars().take(400).collect();
    format!(
        "上下文超出模型窗口（模型拒绝，配置可用 {window} tokens）。{compressed}\
         请确认 context_window/max_output_tokens 与模型实际窗口一致，或拆小本轮输入、/new 开新会话。\n模型返回：{detail}"
    )
}

/// Prune, then summarize until the round's budget fits the trigger, the attempt
/// budget runs out, or a pass stops cutting the prompt by more than 5%.
///
/// `history` and `tokens` are the round's single snapshot; both are refreshed
/// after every mutation so the request is never built from a stale view.
async fn compact_for_round(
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

/// Run one full turn: lease, prompt replay, model/tool rounds, compression,
/// retries and terminal bookkeeping. The caller only wires panic boundaries.
pub(crate) async fn run_turn(ctx: TurnContext) -> TurnOutcome {
    let state_handle = ctx.state.clone();
    let session = ctx.session.clone();
    let store = state_handle.sessions.store().clone();
    let config = state_handle.config.clone();
    let turn_id = ctx.turn_id.clone();
    let mut state = TurnState::new(
        turn_id.clone(),
        ctx.admission_id.clone(),
        ctx.options.max_iterations,
    );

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
            Ok(guard) => {
                if let Some(admission_id) = ctx.admission_id.as_deref()
                    && let Err(err) = store.mark_admission_started(admission_id, &turn_id).await
                {
                    log::warn!("标记 admission started 失败: {err:#}");
                }
                if let Err(err) = store.set_active_turn(&session.id, Some(&turn_id)).await {
                    log::warn!("写入 active_turn 失败: {err:#}");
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
                )
                .await;
            }
        }
    };
    let stored_text = ctx.input.text.clone();
    let first_user = session.messages_snapshot().is_empty();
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
        )
        .await;
    }
    if first_user && session.info().title.trim().is_empty() {
        let title = derive_title(&stored_text);
        if let Err(err) = session.set_title(&store, &title).await {
            log::warn!("设置会话标题失败: {err:#}");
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

    let watchdog = {
        let activity = state.activity.clone();
        let cancel = ctx.cancel.clone();
        let reason = ctx.cancel_reason.clone();
        (config.turn_inactivity_timeout_seconds > 0).then(move || {
            let timeout = Duration::from_secs(config.turn_inactivity_timeout_seconds);
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(WATCHDOG_INTERVAL);
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    ticker.tick().await;
                    if cancel.is_cancelled() {
                        break;
                    }
                    let idle = activity
                        .lock()
                        .map(|activity| activity.elapsed())
                        .unwrap_or_default();
                    if idle >= timeout {
                        if let Ok(mut slot) = reason.lock() {
                            *slot = Some("inactivity_timeout".to_string());
                        }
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
        if let Err(err) = session.drain_steering(&store).await {
            break 'turn (
                TurnExit::Failed {
                    error: format!("插入纠正失败: {err:#}"),
                },
                TurnExitReason::Failed,
            );
        }

        // One snapshot per round: prune, compress, and the request itself all
        // budget against the same view of the history.
        let system_prompt = session.system_prompt();
        let mut history = session.messages_snapshot();
        let mut tokens = state.budget(&history, &system_prompt, tool_tokens);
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
        if !checkpoint_injected
            && state.iteration.saturating_mul(10) >= state.max_iterations.saturating_mul(9)
            && let Some(last) = history.last_mut()
            && last.role == "tool"
        {
            Arc::make_mut(last).content.push_str(&format!(
                "\n\n[SYSTEM NOTICE — iteration budget checkpoint] You have used {} of {} iterations. Checkpoint durable progress now, then continue; do not stop solely because of this warning.",
                state.iteration, state.max_iterations
            ));
            checkpoint_injected = true;
        }
        state.request_anchor = history.last().map(|row| compression::RequestAnchor {
            base_len: history.len(),
            base_last_id: row.id.clone(),
            base_last_seq: row.seq,
        });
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
        if let Some(note) =
            crate::prompt::platform_note(ctx.input.origin.as_deref(), session.cron())
        {
            hints.push(note.to_string());
        }
        if let Some(note) = crate::tools::skills::index_delta_note(&session, &ctx.state.paths) {
            hints.push(note);
        }
        let hint = (!hints.is_empty()).then(|| hints.join("\n\n"));
        let replay_recent = ctx.state.config.vision.replay_recent_images;
        let replay = crate::attachments::ImageReplayPlan::new(
            crate::attachments::count_history_images(&history),
            ctx.state.config.vision.replay_recent_images,
        );
        let images = session
            .load_replay_images(&ctx.state.paths, &history, replay)
            .await;
        let messages = {
            let calls = session.tool_call_cache();
            match transcript::build_api_messages(
                &system_prompt,
                &history,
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
        let hint_tokens = hint.as_deref().map_or(0, compress::estimate_tokens_rough);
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
            || {
                let history = session.messages_snapshot();
                let replay = crate::attachments::ImageReplayPlan::new(
                    crate::attachments::count_history_images(&history),
                    replay_recent,
                );
                let calls = session.tool_call_cache();
                transcript::build_api_messages(
                    &session.system_prompt(),
                    &history,
                    hint.as_deref(),
                    &images,
                    replay,
                    &calls,
                )
            },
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
                    if let Err(err) = finalize::persist_partial(&ctx, &mut state, mark).await {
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
    let outcome = finalize::finish(&ctx, &mut state, exit, exit_reason).await;
    // The review is a detached task: the user's turn is already complete, and
    // the queue must be free to start the next prompt. It owns its own cancel
    // token and snapshots history before this return.
    crate::review::maybe_spawn(&ctx, &state, &outcome);
    outcome
}

fn build_runtime(
    ctx: &TurnContext,
    session: &Arc<Session>,
    activity: Arc<Mutex<Instant>>,
) -> ToolRuntime {
    let telegram_config = ctx.state.config.telegram.clone();
    let file_client = ctx.state.telegram_client.get().cloned();
    let file_sender: tools::FileSender = Arc::new(move |origin, path| {
        let config = telegram_config.clone();
        let client = file_client.clone();
        Box::pin(async move {
            let client = client.ok_or_else(|| {
                anyhow::anyhow!("Telegram 客户端未初始化（daemon 启动时 telegram 未启用）")
            })?;
            let chat = origin
                .strip_prefix("telegram:")
                .ok_or_else(|| anyhow::anyhow!("只有 Telegram 入口支持发送文件"))?;
            let chat_id = chat.parse::<i64>().context("无效的 Telegram chat id")?;
            crate::telegram::send_file(&client, &config, chat_id, &path).await?;
            Ok(format!("已发送文件: {}", path.display()))
        })
    });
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
        origin: ctx.input.origin.clone(),
        cancel: ctx.cancel.clone(),
        processes: ctx.state.processes.clone(),
        file_sender: Some(file_sender),
        cron: ctx.state.cron.clone(),
        vision,
        pending_images: std::sync::Mutex::new(Vec::new()),
        memory_failures: std::sync::Mutex::new(0),
        activity,
        events: ctx.events.clone(),
        clarify_timeout: std::time::Duration::from_secs(
            ctx.state.config.clarify_timeout_seconds.clamp(30, 1800),
        ),
        clarify_available: ctx.clarify_available,
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_assistant_turn(
    ctx: &TurnContext,
    session: &Arc<Session>,
    store: &Store,
    state: &mut TurnState,
    runtime: &ToolRuntime,
    mut turn: AssistantTurn,
    catalog: &ToolCatalog,
) -> TurnStep {
    let usage = turn.usage.unwrap_or_else(|| {
        let prompt =
            compress::estimate_tokens(&session.system_prompt(), &session.messages_snapshot())
                as u64;
        let mut completion = turn.text.clone();
        for call in &turn.tool_calls {
            completion.push_str(&call.arguments);
        }
        TokenUsage::new(prompt, compress::estimate_tokens_rough(&completion) as u64)
    });
    record_response_usage(ctx, session, state, usage).await;
    state.touch();

    if turn.finish_reason == FinishReason::ContentFilter {
        let content = combine_text(&mut state.truncated_text, &turn.text);
        if !content.trim().is_empty() {
            match session
                .push_message_meta(
                    store,
                    "assistant",
                    &content,
                    None,
                    None,
                    None,
                    MessageMeta {
                        finish_reason: Some("content_filter".to_string()),
                        reasoning_content: turn.reasoning_content.clone(),
                        reasoning_carrier: turn.reasoning_carrier,
                        ..Default::default()
                    },
                )
                .await
            {
                Ok(row) => {
                    state.final_message_id = Some(row.id);
                    state.final_response = Some(content);
                }
                Err(err) => log::warn!("保存 content_filter 回复失败: {err:#}"),
            }
        }
        state.max_tokens_override = None;
        return TurnStep::Finish {
            exit: TurnExit::Failed {
                error: "content_filter".to_string(),
            },
            reason: TurnExitReason::ContentFilter,
        };
    }

    if !turn.tool_calls.is_empty() {
        state.tool_iterations = state.tool_iterations.saturating_add(1);
        if !turn.tool_calls_complete {
            return match truncation::handle_incomplete_tool_calls(
                ctx,
                state,
                &turn,
                ctx.state.config.truncation_retries,
            )
            .await
            {
                truncation::TruncationAction::Retry => TurnStep::Continue,
                truncation::TruncationAction::Fail { error } => TurnStep::Finish {
                    exit: TurnExit::Failed { error },
                    reason: TurnExitReason::Truncated,
                },
            };
        }

        let mut used = {
            let history = session.messages_snapshot();
            let cache = session.tool_call_cache();
            normalize::taken_ids(&history, &cache)
        };
        normalize::normalize(&mut turn.tool_calls, catalog, &mut used);

        let content = combine_text(&mut state.truncated_text, &turn.text);
        let calls_json =
            serde_json::to_string(&turn.tool_calls).unwrap_or_else(|_| "[]".to_string());
        if let Err(err) = session
            .push_message_meta(
                store,
                "assistant",
                &content,
                Some(&calls_json),
                None,
                None,
                MessageMeta {
                    finish_reason: Some("tool_calls".to_string()),
                    reasoning_content: turn.reasoning_content.clone(),
                    reasoning_carrier: turn.reasoning_carrier,
                    ..Default::default()
                },
            )
            .await
        {
            return TurnStep::Finish {
                exit: TurnExit::Failed {
                    error: format!("保存 assistant tool_calls 失败: {err:#}"),
                },
                reason: TurnExitReason::Failed,
            };
        }
        state.max_tokens_override = None;

        let batch = validation::validate(&turn.tool_calls, catalog);
        for invalid in &batch.invalid {
            let content = invalid.content.to_string();
            if let Err(err) = session
                .push_message_meta(
                    store,
                    "tool",
                    &content,
                    None,
                    Some(&invalid.id),
                    (!invalid.name.is_empty()).then_some(invalid.name.as_str()),
                    MessageMeta {
                        finish_reason: None,
                        tool_status: Some("error".to_string()),
                        tool_duration_ms: Some(0),
                        attachments_json: None,
                        ..Default::default()
                    },
                )
                .await
            {
                log::warn!("保存非法工具调用结果失败: {err:#}");
            }
        }
        if batch.valid.is_empty() {
            state.invalid_tool_rounds += 1;
        } else {
            state.invalid_tool_rounds = 0;
            let records = match tool_batch::execute(
                runtime,
                batch.valid,
                &ctx.cancel,
                &ctx.events,
                &ctx.turn_id,
            )
            .await
            {
                Ok(records) => records,
                Err(err) => {
                    return TurnStep::Finish {
                        exit: TurnExit::Failed {
                            error: format!("保存工具结果失败: {err:#}"),
                        },
                        reason: TurnExitReason::Failed,
                    };
                }
            };
            for record in &records {
                match record.name.as_str() {
                    "memory" => match record.status {
                        tool_batch::ToolStatus::Ok => state.memory_written = true,
                        tool_batch::ToolStatus::Error | tool_batch::ToolStatus::Timeout => {
                            state.memory_write_failed = true;
                        }
                        tool_batch::ToolStatus::Skipped => {}
                    },
                    "skill_manage" => match record.status {
                        tool_batch::ToolStatus::Ok => state.skill_manage_written = true,
                        tool_batch::ToolStatus::Error | tool_batch::ToolStatus::Timeout => {
                            state.skill_manage_write_failed = true;
                        }
                        tool_batch::ToolStatus::Skipped => {}
                    },
                    _ => {}
                }
            }
        }

        let pending = runtime.take_pending_images();
        if !pending.is_empty() {
            let markers = pending
                .iter()
                .map(|stored| stored.marker())
                .collect::<Vec<_>>()
                .join(", ");
            match serde_json::to_string(&pending) {
                Ok(json) => {
                    if let Err(err) = session
                        .push_message_meta(
                            store,
                            "user",
                            &markers,
                            None,
                            None,
                            None,
                            MessageMeta {
                                attachments_json: Some(json),
                                ..Default::default()
                            },
                        )
                        .await
                    {
                        log::warn!("保存图片附件消息失败: {err:#}");
                    }
                }
                Err(err) => log::warn!("序列化图片附件失败: {err:#}"),
            }
        }
        state.touch();
        let _ = store.touch_session(&session.id).await;

        let tool_tokens =
            daemon::tool_payload_for(&ctx.state, session.toolsets().as_deref(), &[]).tokens;
        let system_prompt = session.system_prompt();
        let mut history = session.messages_snapshot();
        let mut tokens = state.budget(&history, &system_prompt, tool_tokens);
        compact_for_round(
            ctx,
            session,
            state,
            CompactionPhase::PostTool,
            &mut history,
            &mut tokens,
            tool_tokens,
        )
        .await;

        if state.invalid_tool_rounds >= MAX_INVALID_TOOL_ROUNDS {
            return TurnStep::Finish {
                exit: TurnExit::Failed {
                    error: "invalid_tool_calls".to_string(),
                },
                reason: TurnExitReason::InvalidToolCalls,
            };
        }
        return TurnStep::Continue;
    }

    if turn.finish_reason == FinishReason::Length {
        return match truncation::handle_text(ctx, state, &turn, ctx.state.config.truncation_retries)
            .await
        {
            truncation::TruncationAction::Retry => TurnStep::Continue,
            truncation::TruncationAction::Fail { error } => TurnStep::Finish {
                exit: TurnExit::Failed { error },
                reason: TurnExitReason::Truncated,
            },
        };
    }

    if turn.text.trim().is_empty() {
        return match empty::handle(ctx, state, &turn).await {
            empty::EmptyAction::Retry => TurnStep::Continue,
            empty::EmptyAction::Fail { error } => TurnStep::Finish {
                exit: TurnExit::Failed { error },
                reason: TurnExitReason::EmptyResponse,
            },
        };
    }

    let content = combine_text(&mut state.truncated_text, &turn.text);
    if content.chars().count() >= output::STOP_PATH_MIN_CHARS
        && output::is_runaway_repetition(&content)
    {
        let meta = MessageMeta {
            finish_reason: Some("repetition".to_string()),
            reasoning_content: turn.reasoning_content.clone(),
            reasoning_carrier: turn.reasoning_carrier,
            ..Default::default()
        };
        match session
            .push_message_meta(
                store,
                "assistant",
                output::REPETITION_NOTICE,
                None,
                None,
                None,
                meta,
            )
            .await
        {
            Ok(row) => {
                state.final_message_id = Some(row.id);
                state.final_response = Some(output::REPETITION_NOTICE.to_string());
            }
            Err(err) => {
                return TurnStep::Finish {
                    exit: TurnExit::Failed {
                        error: format!("保存重复回复失败: {err:#}"),
                    },
                    reason: TurnExitReason::Failed,
                };
            }
        }
        return TurnStep::Finish {
            exit: TurnExit::Failed {
                error: "response degenerated into a repetition loop".to_string(),
            },
            reason: TurnExitReason::Failed,
        };
    }
    let meta = MessageMeta {
        finish_reason: Some(turn.finish_reason.as_str().to_string()),
        reasoning_content: turn.reasoning_content.clone(),
        reasoning_carrier: turn.reasoning_carrier,
        ..Default::default()
    };
    match session
        .push_message_meta(store, "assistant", &content, None, None, None, meta)
        .await
    {
        Ok(row) => {
            state.final_message_id = Some(row.id);
            state.final_response = Some(content);
        }
        Err(err) => {
            return TurnStep::Finish {
                exit: TurnExit::Failed {
                    error: format!("保存 assistant 回复失败: {err:#}"),
                },
                reason: TurnExitReason::Failed,
            };
        }
    }
    state.max_tokens_override = None;
    let _ = store.touch_session(&session.id).await;
    // A correction queued while this answer was streaming was not seen by the
    // model. Insert it and run another request instead of ending the turn with
    // the correction recorded before an answer that ignored it.
    if state.iteration < state.max_iterations {
        match session.drain_steering(store).await {
            Ok(0) => {}
            Ok(_) => {
                state.final_message_id = None;
                state.final_response = None;
                return TurnStep::Continue;
            }
            Err(err) => {
                return TurnStep::Finish {
                    exit: TurnExit::Failed {
                        error: format!("插入纠正失败: {err:#}"),
                    },
                    reason: TurnExitReason::Failed,
                };
            }
        }
    }
    TurnStep::Finish {
        exit: TurnExit::Completed,
        reason: TurnExitReason::Completed,
    }
}

/// Last-resort summary when the iteration budget is exhausted: one request with
/// no tools, so the user always gets a description of what remains.
async fn budget_exhausted(
    ctx: &TurnContext,
    session: &Arc<Session>,
    state: &mut TurnState,
) -> (TurnExit, TurnExitReason) {
    let history = session.messages_snapshot();
    let replay = crate::attachments::ImageReplayPlan::new(
        crate::attachments::count_history_images(&history),
        ctx.state.config.vision.replay_recent_images,
    );
    let images = session
        .load_replay_images(&ctx.state.paths, &history, replay)
        .await;
    let mut messages = {
        let calls = session.tool_call_cache();
        match transcript::build_api_messages(
            &session.system_prompt(),
            &history,
            None,
            &images,
            replay,
            &calls,
        ) {
            Ok(messages) => messages,
            Err(err) => {
                return (
                    TurnExit::Failed {
                        error: format!("{err:#}"),
                    },
                    TurnExitReason::MaxIterations,
                );
            }
        }
    };
    messages.push(crate::provider::user_message(format!(
        "[SYSTEM: Iteration budget exhausted after {} iterations. Do not call tools. Produce a concise summary of what was completed, what remains, and any blocker.]",
        state.max_iterations
    )));
    let provider = daemon::provider_for(&ctx.state, &session.model());
    match retry::complete_without_tools(&provider, messages, &ctx.cancel).await {
        Ok((summary, usage)) => {
            let usage = usage.unwrap_or_else(|| {
                TokenUsage::new(
                    compress::estimate_tokens(
                        &session.system_prompt(),
                        &session.messages_snapshot(),
                    ) as u64,
                    compress::estimate_tokens_rough(&summary) as u64,
                )
            });
            record_response_usage(ctx, session, state, usage).await;
            if !summary.trim().is_empty() {
                emit(
                    ctx,
                    TurnEvent::Text {
                        turn_id: ctx.turn_id.clone(),
                        text: summary.clone(),
                    },
                );
                match session
                    .push_message_meta(
                        ctx.state.sessions.store(),
                        "assistant",
                        &summary,
                        None,
                        None,
                        None,
                        MessageMeta {
                            finish_reason: Some("stop".to_string()),
                            ..Default::default()
                        },
                    )
                    .await
                {
                    Ok(row) => {
                        state.final_message_id = Some(row.id);
                        state.final_response = Some(summary);
                    }
                    Err(err) => log::warn!("保存预算耗尽摘要失败: {err:#}"),
                }
            }
            let _ = ctx.state.sessions.store().touch_session(&session.id).await;
            (TurnExit::Completed, TurnExitReason::MaxIterations)
        }
        Err(err) => (
            TurnExit::Failed {
                error: format!("max_iterations: {err}"),
            },
            TurnExitReason::MaxIterations,
        ),
    }
}

async fn record_response_usage(
    ctx: &TurnContext,
    session: &Arc<Session>,
    state: &mut TurnState,
    usage: TokenUsage,
) -> f64 {
    let price = usage::price_for(&ctx.state.config, &session.model());
    let cost = usage.estimated_cost_usd(&price);
    state.usage.add(usage);
    state.estimated_cost_usd += cost;
    state.usage_anchor = state
        .request_anchor
        .as_ref()
        .map(|anchor| compression::UsageAnchor {
            prompt_tokens: usage.prompt_tokens,
            completion_tokens: usage.completion_tokens,
            base_len: anchor.base_len,
            base_last_id: anchor.base_last_id.clone(),
            base_last_seq: anchor.base_last_seq,
        });
    if let Some(anchor) = state.usage_anchor.as_ref() {
        let store = ctx.state.sessions.store();
        if let Err(err) = session.set_usage_anchor(store, anchor).await {
            log::warn!("保存 usage anchor 失败: {err:#}");
        }
    }
    if let Err(err) = session
        .add_usage(ctx.state.sessions.store(), &usage, cost)
        .await
    {
        log::warn!("累计会话 usage 失败: {err:#}");
    }
    if let Some(admission_id) = ctx.admission_id.as_deref()
        && let Err(err) = ctx
            .state
            .sessions
            .store()
            .update_admission_usage(admission_id, usage, cost)
            .await
    {
        log::warn!("累计 admission usage 失败: {err:#}");
    }
    emit(
        ctx,
        TurnEvent::Usage {
            turn_id: ctx.turn_id.clone(),
            usage,
            estimated_cost_usd: cost,
        },
    );
    compression::apply_usage_verdict(
        &ctx.state,
        session,
        usage.prompt_tokens,
        &ctx.events,
        &ctx.turn_id,
    )
    .await;
    cost
}

pub(crate) async fn record_compaction_usage(
    ctx: &TurnContext,
    state: &mut TurnState,
    outcome: &compression::CompressionOutcome,
) {
    log::debug!(
        "compaction {} -> {} tokens in {} attempt(s)",
        outcome.before_tokens,
        outcome.after_tokens,
        outcome.attempts
    );
    state.usage.add(outcome.usage);
    state.estimated_cost_usd += outcome.estimated_cost_usd;
    state.usage_anchor = None;
    if let Err(err) = ctx
        .session
        .clear_usage_anchor(ctx.state.sessions.store())
        .await
    {
        log::warn!("清除 usage anchor 失败: {err:#}");
    }
    if let Err(err) = ctx
        .session
        .add_usage(
            ctx.state.sessions.store(),
            &outcome.usage,
            outcome.estimated_cost_usd,
        )
        .await
    {
        log::warn!("累计压缩 usage 失败: {err:#}");
    }
    if let Some(admission_id) = ctx.admission_id.as_deref()
        && let Err(err) = ctx
            .state
            .sessions
            .store()
            .update_admission_usage(admission_id, outcome.usage, outcome.estimated_cost_usd)
            .await
    {
        log::warn!("累计 admission 压缩 usage 失败: {err:#}");
    }
    emit(
        ctx,
        TurnEvent::Usage {
            turn_id: ctx.turn_id.clone(),
            usage: outcome.usage,
            estimated_cost_usd: outcome.estimated_cost_usd,
        },
    );
}

pub(crate) fn emit(ctx: &TurnContext, event: TurnEvent) {
    let _ = ctx.events.send(event);
}

fn combine_text(truncated: &mut String, text: &str) -> String {
    let prefix = std::mem::take(truncated);
    output::merge_continuation(&prefix, text)
}

fn interruption_reason(ctx: &TurnContext) -> TurnExitReason {
    let reason = ctx
        .cancel_reason
        .lock()
        .ok()
        .and_then(|value| value.clone());
    match reason.as_deref() {
        Some("lease_lost") => TurnExitReason::LeaseLost,
        Some("inactivity_timeout") => TurnExitReason::InactivityTimeout,
        _ => TurnExitReason::Interrupted,
    }
}

fn cancellation_reason(ctx: &TurnContext) -> String {
    ctx.cancel_reason
        .lock()
        .ok()
        .and_then(|value| value.clone())
        .unwrap_or_else(|| "user_stop".to_string())
}

pub(crate) fn derive_title(text: &str) -> String {
    let first_line = text.lines().next().unwrap_or("").trim();
    if first_line.is_empty() {
        return "新对话".to_string();
    }
    first_line.chars().take(50).collect()
}
