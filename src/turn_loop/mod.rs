mod accounting;
pub(crate) mod admission;
pub(crate) mod args;
mod assistant;
mod coerce;
mod compaction;
mod driver;
mod empty;
mod finalize;
mod lease;
mod normalize;
mod output;
mod overflow;
pub(crate) mod retry;
mod tool_batch;
mod truncation;
mod validation;

#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::compression;
use crate::daemon::AppState;
use crate::reasoning::ReasoningCarrier;
use crate::session::Session;
use crate::turn::{TurnEvent, TurnEvents, TurnInput};
use crate::usage::TokenUsage;

pub(crate) use accounting::record_compaction_usage;
#[cfg(test)]
pub(crate) use assistant::handle_assistant_turn;
pub(crate) use driver::run_turn;
use finalize::TurnExit;

pub(crate) const MAX_INVALID_TOOL_ROUNDS: u32 = 3;
pub(crate) const WATCHDOG_INTERVAL: Duration = Duration::from_secs(30);

/// Check the inactivity deadline often enough that a configured timeout is not
/// rounded up to the full 30 second steady-state interval.
pub(crate) fn watchdog_interval(timeout: Duration) -> Duration {
    (timeout / 2).clamp(Duration::from_millis(100), WATCHDOG_INTERVAL)
}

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
    /// by the entry that owns a live viewer; a delivery-only consumer (restored
    /// queue delivery) never answers, so clarify must report unavailable
    /// instead of blocking for the timeout.
    pub clarify_available: bool,
    pub options: TurnOptions,
    /// Set for a notice turn that delivers background subagent results: its
    /// events are also mirrored to the session's notice stream, which the chat
    /// surface renders as a subagent result rather than the user's own turn.
    pub notice: bool,
}

#[derive(Clone)]
pub(crate) struct TurnOptions {
    pub max_iterations: u32,
    pub excluded_tools: Vec<&'static str>,
    /// Override the global inactivity timeout for this turn; `None` inherits it.
    pub inactivity_timeout_seconds: Option<u64>,
}

impl Default for TurnOptions {
    fn default() -> Self {
        Self {
            max_iterations: 500,
            excluded_tools: Vec::new(),
            inactivity_timeout_seconds: None,
        }
    }
}

pub(crate) struct TurnState {
    #[allow(dead_code)] // Kept for turn diagnostics and test assertions.
    pub turn_id: String,
    #[allow(dead_code)] // Kept for turn diagnostics and test assertions.
    pub admission_id: Option<String>,
    pub iteration: u32,
    pub max_iterations: u32,
    /// Provider requests (including retries) spent this turn across all
    /// streaming rounds. Bounded so retries cannot multiply without limit.
    pub total_api_attempts: u32,
    pub compression_attempts: u32,
    pub empty_response_retries: u32,
    pub truncation_retries: u32,
    pub invalid_tool_rounds: u32,
    /// True once this turn has written its own user row. Pre-start failures
    /// and lease contention must not append transcript rows to another turn.
    pub user_message_persisted: bool,
    pub usage: TokenUsage,
    pub estimated_cost_usd: f64,
    pub final_message_id: Option<String>,
    pub final_response: Option<String>,
    pub round_text: String,
    pub round_reasoning: String,
    pub round_reasoning_carrier: Option<ReasoningCarrier>,
    pub request_hint: Vec<String>,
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
    pub(crate) fn new(turn_id: String, admission_id: Option<String>, max_iterations: u32) -> Self {
        Self {
            turn_id,
            admission_id,
            iteration: 0,
            max_iterations: max_iterations.max(1),
            total_api_attempts: 0,
            compression_attempts: 0,
            empty_response_retries: 0,
            truncation_retries: 0,
            invalid_tool_rounds: 0,
            user_message_persisted: false,
            usage: TokenUsage::default(),
            estimated_cost_usd: 0.0,
            final_message_id: None,
            final_response: None,
            round_text: String::new(),
            round_reasoning: String::new(),
            round_reasoning_carrier: None,
            request_hint: Vec::new(),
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
        *self.activity.lock().expect("lock poisoned") = Instant::now();
    }

    /// Add a one-off request hint without discarding a hint left by another
    /// retry path (for example truncation followed by an empty reply).
    pub(crate) fn push_hint(&mut self, hint: &str) {
        if !self.request_hint.iter().any(|existing| existing == hint) {
            self.request_hint.push(hint.to_string());
        }
    }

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
    LeaseBusy,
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
            Self::LeaseBusy => "lease_busy",
            Self::InactivityTimeout => "inactivity_timeout",
        }
    }
}

#[derive(Debug)]
pub(crate) struct TurnOutcome {
    pub status: TurnStatus,
    pub exit_reason: TurnExitReason,
    pub final_response: Option<String>,
    pub message_id: Option<String>,
    #[allow(dead_code)] // Read by turn-loop tests; persisted session totals hold the real values.
    pub usage: TokenUsage,
    #[allow(dead_code)] // Read by turn-loop tests; persisted session totals hold the real values.
    pub estimated_cost_usd: f64,
    /// Model round-trips spent this turn (a subagent reports it as `api_calls`).
    pub iterations: u32,
}

pub(crate) enum TurnStep {
    Continue,
    Finish {
        exit: TurnExit,
        reason: TurnExitReason,
    },
}

pub(crate) fn take_pending_files(
    ctx: &TurnContext,
    runtime: &crate::tools::ToolRuntime,
) -> Option<String> {
    let files = runtime.take_pending_files();
    if files.is_empty() {
        return None;
    }
    for file in &files {
        let _ = ctx.events.send(TurnEvent::FileSent {
            turn_id: ctx.turn_id.clone(),
            file: file.clone(),
        });
    }
    crate::attachments::stored_files_json(&files)
}

pub(crate) fn emit(ctx: &TurnContext, event: TurnEvent) {
    if ctx.notice {
        let _ = ctx.session.notice_events().send(event.clone());
    }
    let _ = ctx.events.send(event);
}

/// Apply pending corrections/notices at a safe step boundary and notify
/// surfaces about the inserted rows.
pub(crate) async fn apply_steering(ctx: &TurnContext, turn_id: &str) -> anyhow::Result<usize> {
    let store = ctx.state.sessions.store();
    let inserted = ctx
        .session
        .drain_steering(store, &ctx.state.paths, turn_id)
        .await?;
    let count = inserted.len();
    if count > 0 {
        emit(
            ctx,
            TurnEvent::Steered {
                turn_id: turn_id.to_string(),
                messages: inserted,
            },
        );
    }
    Ok(count)
}

pub(crate) fn combine_text(truncated: &mut String, text: &str) -> String {
    let prefix = std::mem::take(truncated);
    output::merge_continuation(&prefix, text)
}

pub(crate) fn interruption_reason(ctx: &TurnContext) -> TurnExitReason {
    let reason = ctx.cancel_reason.lock().expect("lock poisoned").clone();
    match reason.as_deref() {
        Some("lease_lost") => TurnExitReason::LeaseLost,
        Some("inactivity_timeout") => TurnExitReason::InactivityTimeout,
        _ => TurnExitReason::Interrupted,
    }
}

pub(crate) fn cancellation_reason(ctx: &TurnContext) -> String {
    ctx.cancel_reason
        .lock()
        .expect("lock poisoned")
        .clone()
        .unwrap_or_else(|| "user_stop".to_string())
}
