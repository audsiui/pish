use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::daemon::AppState;
use crate::reasoning::ReasoningLevel;
use crate::session::{ReviewRun, Session};
use crate::store::MessageRow;
use crate::tools;
use crate::turn_loop::{TurnContext, TurnOutcome, TurnState, TurnStatus};

use super::prompts::ReviewKind;
use super::run::run_review_task;

/// Which review a due signal set asks for; `None` when neither fired.
pub(super) fn review_kind(memory_due: bool, skill_due: bool) -> Option<ReviewKind> {
    match (memory_due, skill_due) {
        (true, true) => Some(ReviewKind::Combined),
        (true, false) => Some(ReviewKind::Memory),
        (false, true) => Some(ReviewKind::Skill),
        (false, false) => None,
    }
}

/// Counters recovered from persisted history. `user_turns` includes the turn
/// that just finished; `tool_rounds` includes its tool rounds, which are
/// re-added from `current_tool_iterations` by the normal cadence.
pub(super) fn seeded_counters(
    user_turns: u32,
    tool_rounds: u32,
    current_tool_iterations: u32,
    memory_interval: u32,
    skill_interval: u32,
) -> (u32, u32) {
    (
        user_turns.saturating_sub(1) % memory_interval.max(1),
        tool_rounds.saturating_sub(current_tool_iterations) % skill_interval.max(1),
    )
}

/// How long a foreground turn lets a running review acknowledge cancellation
/// before proceeding anyway (Hermes uses the same bounded handshake).
pub(crate) const CANCEL_TIMEOUT: Duration = Duration::from_secs(2);

/// Owned inputs captured before the review is detached. Nothing here borrows
/// the finished turn; the history is the snapshot the review replays, even if
/// the next turn starts immediately. The system prompt is rebuilt from disk
/// when the review runs, so a memory write made after scheduling is visible.
pub(super) struct ReviewInput {
    pub(super) state: Arc<AppState>,
    pub(super) session: Arc<Session>,
    pub(super) origin: Option<String>,
    pub(super) kind: ReviewKind,
    pub(super) history: Vec<Arc<MessageRow>>,
    pub(super) model: String,
    pub(super) reasoning: Option<ReasoningLevel>,
    pub(super) cancel: CancellationToken,
}

pub(super) struct ReviewGuard {
    pub(super) session: Arc<Session>,
    pub(super) run: ReviewRun,
}

impl Drop for ReviewGuard {
    fn drop(&mut self) {
        self.session.finish_review(self.run.id());
        self.run.finish();
    }
}

/// Schedule a detached background review when this turn left either counter
/// due. The turn returns immediately; the review owns its cancellation and
/// never touches message history.
pub(crate) fn maybe_spawn(ctx: &TurnContext, state: &TurnState, outcome: &TurnOutcome) {
    if ctx.session.is_subagent() {
        return;
    }
    if outcome.status != TurnStatus::Completed {
        return;
    }
    let config = &ctx.state.config;
    let session = &ctx.session;
    if !config.review.enabled || session.cron() {
        return;
    }
    let memory_interval = config.memory.nudge_interval;
    let skill_interval = config.skills.creation_nudge_interval;
    // Restore cadence from persisted history on the first review opportunity
    // after a daemon restart, then reset memory when this turn already saved it.
    let (user_turns, tool_rounds) = session.review_history_counts();
    let (memory_seed, skill_seed) = seeded_counters(
        user_turns,
        tool_rounds,
        state.tool_iterations,
        memory_interval,
        skill_interval,
    );
    session.seed_review_counters(memory_seed, skill_seed);
    let memory_satisfied = state.memory_written && !state.memory_write_failed;
    if memory_satisfied {
        session.reset_memory_review();
    }
    let toolsets = session.toolsets();
    let toolsets = toolsets.as_deref();
    let memory_due = tools::toolsets::allows(toolsets, "memory")
        && !memory_satisfied
        && session.tick_memory_review(memory_interval);
    let skill_satisfied = state.skill_manage_written && !state.skill_manage_write_failed;
    let skill_due = if tools::toolsets::allows(toolsets, "skill_manage") {
        if skill_satisfied {
            // The turn already wrote to the library; do not pay for a second pass.
            session.reset_skill_iterations();
            false
        } else {
            session.add_skill_iterations(state.tool_iterations, skill_interval)
        }
    } else {
        false
    };
    let Some(kind) = review_kind(memory_due, skill_due) else {
        return;
    };

    let run = ReviewRun::new(
        uuid::Uuid::new_v4().to_string(),
        ctx.state.shutdown.child_token(),
    );
    if !session.install_review(run.clone()) {
        log::warn!(
            "background review not scheduled for session {}: another review is running or the session is closing",
            session.id
        );
        return;
    }
    let input = ReviewInput {
        state: ctx.state.clone(),
        session: session.clone(),
        origin: ctx.input.origin.clone(),
        kind,
        history: session.messages_snapshot(),
        model: session.model(),
        reasoning: session.reasoning_level(ctx.state.config.reasoning_effort),
        cancel: run.cancel_token(),
    };
    log::info!(
        "background review scheduled: {kind:?} (session {}, memory_turns={user_turns}, tool_rounds={tool_rounds})",
        session.id
    );
    tokio::spawn(async move {
        let _guard = ReviewGuard {
            session: input.session.clone(),
            run,
        };
        run_review_task(input).await;
    });
}
