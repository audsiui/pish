//! Background self-review: after a completed turn, a bounded read/write pass over
//! the skill library and memory. Ported from hermes-agent's
//! `agent/background_review.py`, minus the curator/journey/approval machinery.

use std::collections::HashSet;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use futures::FutureExt;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::daemon::AppState;
use crate::provider;
use crate::reasoning::ReasoningLevel;
use crate::session::{ReviewRun, Session};
use crate::store::MessageRow;
use crate::tools::{self, ToolRuntime};
use crate::transcript;
use crate::turn_loop::{TurnContext, TurnOutcome, TurnState, TurnStatus};
use crate::usage::{self, TokenUsage};

/// Tool rounds one review may take before it is cut off.
const MAX_REVIEW_ITERATIONS: usize = 8;
/// A review tool call that hangs must not hold the session forever.
const REVIEW_TOOL_TIMEOUT: Duration = Duration::from_secs(120);
/// The only tools a review may call: it can read the library and write to it,
/// nothing else.
const REVIEW_TOOLS: [&str; 4] = ["memory", "skill_manage", "skill_view", "skills_list"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReviewKind {
    Memory,
    Skill,
    Combined,
}

/// Shared by the memory-only and combined prompts: the memory tool has two
/// targets and the fork must pick one per fact.
const MEMORY_ROUTING_BLOCK: &str = "\
TWO distinct stores — pick the right one for each fact:
  • USER.md (memory tool, target='user'): who the user is — persona, preferences, communication and work style, personal details they revealed, and expectations about how you should behave.
  • MEMORY.md (memory tool, target='memory'): facts about the ENVIRONMENT you operate in — tool quirks, project conventions, config gotchas, paths and endpoints that matter.

One fact goes to ONE store, never both — writing it to both bloats both files until they hit their size limits and crowds out the facts that matter; misrouting it puts it where the next session won't look. If the tool schema lists only one target, that store is the only one enabled — use it and skip the other.

Save only facts GROUNDED in this conversation — a user message or tool result you can point to. Never infer the user's traits, skill level, role, mood or preferences from topic, tone or tools used, and never turn a one-off request into a standing preference (in either store) unless the user marked it general ('always', 'from now on', 'remember') or stated a standing like/dislike ('I hate X', 'stop doing Y'). If unsure, leave it out — a wrong fact misleads every future session.

";

/// Shared shape contract for anything written into a skill.
const LESSON_LAYER_BLOCK: &str = "\
What a skill IS: the instructions for doing a class of task the most efficient and correct way, to THIS user's specifications — the procedure, the tools and commands that work, the order, the user's preferences for how the result should look, and the pitfalls that cost time. A future session should be able to follow it and produce what the user wants on the first try. Everything below is about writing that well:
  • Procedure first: the steps in the order they are done, with the concrete commands, tool calls, and decision points. Lessons and pitfalls attach to the step they affect.
  • A pitfall is a generalizable rule + one clause of WHY (the mechanism), imperative. 'Grep the test tree for the SYMBOL before widening a helper signature — hand-rolled mocks reimplement the old shape and fail on a shard you did not run.' Not a narrative of what happened this session.
  • No PR/issue numbers, dates, ticket IDs, or quoted user text as content — the rule must stand without the incident behind it. Keep a short quote ONLY when the quote itself is the clearest statement of the rule.
  • The same lesson learned twice is ONE rule. Before adding, search the skill (and its references/) for the rule already stated; strengthen or clarify it rather than appending a second copy.
  • Not a duplicate of what the environment already teaches: repo AGENTS.md files, tool schema descriptions, and other always-loaded context. A skill carries the WORKFLOW and the pitfalls; it does not restate the codebase map or a tool's parameter list.
  • Always-on rules (standing user preferences, gates that apply to every instance of the task) live in SKILL.md itself, whole. references/ is for depth that is only needed sometimes: a decision table, a recipe, a domain note — each file topical and reusable, never '<date>-<incident>.md'. Prefer extending an existing references/ file over creating one; a skill with dozens of one-off references is the failure shape, not the goal.
  • Fix the skill in place when it is wrong: edit the sentence that misled, do not append 'UPDATE: actually...' underneath it.

";

/// Shared tail of the skill and combined prompts: what NOT to persist.
const DO_NOT_CAPTURE_BLOCK: &str = " (these become persistent self-imposed constraints that bite you later when the environment changes):
  • Environment-dependent failures: missing binaries, fresh-install errors, post-migration path mismatches, 'command not found', unconfigured credentials, uninstalled packages. The user can fix these — they are not durable rules.
  • Negative claims about tools or features ('browser tools do not work', 'X tool is broken', 'cannot use Y from a script'). These harden into refusals the agent cites against itself for months after the actual problem was fixed.
  • Session-specific transient errors that resolved before the conversation ended. If retrying worked, the lesson is the retry pattern, not the original failure.
  • One-off task narratives. A user asking 'summarize today's market' or 'analyze this PR' is not a class of work that warrants a skill.

  • Unresolved failures: if the session ended WITHOUT actually finding a working method — you tried several things, none worked, and told the user to check manually — do NOT write those attempts up as a 'reliable workflow' or 'recommended approach'. That presents an untested sequence of failures as validated guidance a future session will trust and repeat. Either say 'Nothing to save', or, only if you are independently confident of a real working alternative (not something you are merely guessing might work), capture ONLY that alternative — never the dead ends, and never dressed up as best practice.

If a tool failed because of setup state, capture the FIX (install command, config step, env var to set) under an existing setup or troubleshooting skill — never 'this tool does not work' as a standalone constraint.

";

/// Prompt for a review pass of the requested kind.
pub(crate) fn prompt_for(kind: ReviewKind) -> &'static str {
    match kind {
        ReviewKind::Memory => memory_prompt(),
        ReviewKind::Skill => skill_prompt(),
        ReviewKind::Combined => combined_prompt(),
    }
}

fn memory_prompt() -> &'static str {
    static PROMPT: LazyLock<String> = LazyLock::new(|| {
        format!(
            "Review the conversation above and consider saving to memory if appropriate.\n\nMemory has {MEMORY_ROUTING_BLOCK}If something stands out, save it once, in the right store, using the memory tool with the matching target. If nothing is worth saving, just say 'Nothing to save.' and stop."
        )
    });
    PROMPT.as_str()
}

fn skill_prompt() -> &'static str {
    static PROMPT: LazyLock<String> = LazyLock::new(|| {
        format!(
            "Review the conversation above and update the skill library. Be ACTIVE — most sessions produce at least one skill update, even if small. A pass that does nothing is a missed learning opportunity, not a neutral outcome.\n\n\
Target shape of the library: CLASS-LEVEL skills, each with a SKILL.md of always-on rules and a small `references/` set of topical depth. Not a flat list of narrow one-session skills, and not an umbrella hoarding a references/ file per session. This shapes HOW you update, not WHETHER you update.\n\n\
{LESSON_LAYER_BLOCK}\
Signals to look for (any one of these warrants action):
  • User corrected your style, tone, format, legibility, or verbosity. Frustration signals like 'stop doing X', 'this is too verbose', 'don't format like this', 'why are you explaining', 'just give me the answer', 'you always do Y and I hate it', or an explicit 'remember this' are FIRST-CLASS skill signals, not just memory signals. Update the relevant skill(s) to embed the preference so the next session starts already knowing.
  • User corrected your workflow, approach, or sequence of steps. Encode the correction as a pitfall or explicit step in the skill that governs that class of task.
  • Non-trivial technique, fix, workaround, debugging path, or tool-usage pattern emerged that a future session would benefit from. Capture it.
  • A skill that got loaded or consulted this session turned out to be wrong, missing a step, or outdated. Patch it NOW.

Preference order — prefer the earliest action that fits, but do pick one when a signal above fired:
  1. UPDATE A CURRENTLY-LOADED SKILL. Look back through the conversation for skills the user loaded via /skill-name or you read via skill_view. If any of them covers the territory of the new learning, PATCH that one first (re-load it with skill_view during this review — see Read-before-write below). It is the skill that was in play, so it's the right one to extend — whoever wrote it: hand-written, installed, and bundled skills are all yours to improve.
  2. UPDATE AN EXISTING UMBRELLA (via skills_list + skill_view). If no loaded skill fits but an existing class-level skill does, patch it. Add a subsection, a pitfall, or broaden a trigger.
  3. ADD A SUPPORT FILE under an existing umbrella. Skills can be packaged with three kinds of support files — use the right directory per kind:
     • `references/<topic>.md` — topical depth needed only sometimes: a decision table, a reproduction recipe, provider quirks, condensed domain notes or API excerpts. Name it by TOPIC and extend an existing file when one covers the topic; do not create a per-session or per-incident file, and do not paste error transcripts — distill them to the rule.
     • `templates/<name>.<ext>` — starter files meant to be copied and modified (boilerplate configs, scaffolding, a known-good example the agent can `reproduce with modifications`).
     • `scripts/<name>.<ext>` — statically re-runnable actions the skill can invoke directly (verification scripts, fixture generators, deterministic probes, anything the agent should run rather than hand-type each time).
     Add support files via skill_manage action=write_file with file_path starting 'references/', 'templates/', or 'scripts/'. The umbrella's SKILL.md should gain a one-line pointer to any new support file so future agents know it exists.
  4. CREATE A NEW CLASS-LEVEL UMBRELLA SKILL when no existing skill covers the class. The name MUST be at the class level. The name MUST NOT be a specific PR number, error string, feature codename, library-alone name, or 'fix-X / debug-Y / audit-Z-today' session artifact. If the proposed name only makes sense for today's task, it's wrong — fall back to (1), (2), or (3).

Read-before-write (ENFORCED — skill_manage refuses otherwise): before you patch or edit an existing skill's SKILL.md, call skill_view(name) for that skill during this review. Before you overwrite or remove an EXISTING supporting file, call skill_view(name, file_path=...) for that exact file. Content quoted earlier in the conversation transcript does NOT count — the guard requires a fresh load within this review, and your write must be based on what skill_view just returned. Creating a brand-new skill or adding a NEW supporting file needs no prior read. If a write is refused with a read-before-write error, call skill_view for the named target once and retry the write once; do not loop.

User-preference embedding (important): when the user expressed a style/format/workflow preference, the update belongs in the SKILL.md body, not just in memory. Memory captures 'who the user is and what the current situation and state of your operations are'; skills capture 'how to do this class of task for this user'. When they complain about how you handled a task, the skill that governs that task needs to carry the lesson.

If you notice two existing skills that overlap, pish has no automatic curator; if two existing skills overlap, note it in your reply. Never delete a skill here.

Do NOT capture{DO_NOT_CAPTURE_BLOCK}'Nothing to save.' is a real option but should NOT be the default. If the session ran smoothly with no corrections and produced no new technique, just say 'Nothing to save.' and stop. Otherwise, act."
        )
    });
    PROMPT.as_str()
}

fn combined_prompt() -> &'static str {
    static PROMPT: LazyLock<String> = LazyLock::new(|| {
        format!(
            "Review the conversation above and update two things:\n\n\
**Memory**: {MEMORY_ROUTING_BLOCK}\
**Skills**: how to do this class of task. Be ACTIVE — most sessions produce at least one skill update. A pass that does nothing is a missed learning opportunity, not a neutral outcome.\n\n\
Target shape of the skill library: CLASS-LEVEL skills with a SKILL.md of always-on rules and a small `references/` set of topical depth — not narrow one-session skills, and not an umbrella hoarding a references/ file per session.\n\n\
{LESSON_LAYER_BLOCK}\
Signals that warrant a skill update (any one is enough):
  • User corrected your style, tone, format, legibility, verbosity, or approach. Frustration is a FIRST-CLASS skill signal, not just a memory signal. 'stop doing X', 'don't format like this', 'I hate when you Y' — embed the lesson in the skill that governs that task so the next session starts fixed.
  • Non-trivial technique, fix, workaround, or debugging path emerged.
  • A skill that was loaded or consulted turned out wrong, missing, or outdated — patch it now.

Preference order for skills — pick the earliest that fits:
  1. UPDATE A CURRENTLY-LOADED SKILL. Check what skills were loaded via /skill-name or skill_view in the conversation. If one of them covers the learning, PATCH it first (re-load it with skill_view during this review — see Read-before-write below). It was in play; it's the right place, whoever wrote it.
  2. UPDATE AN EXISTING UMBRELLA (skills_list + skill_view to find the right one). Patch it.
  3. ADD A SUPPORT FILE under an existing umbrella via skill_manage action=write_file. Three kinds: `references/<topic>.md` for topical depth (decision tables, recipes, quirks, condensed domain notes) — extend an existing topical file before creating one, never a per-session file; `templates/<name>.<ext>` for starter files meant to be copied and modified; `scripts/<name>.<ext>` for statically re-runnable actions (verification, fixture generators, probes). Add a one-line pointer in SKILL.md so future agents find them.
  4. CREATE A NEW CLASS-LEVEL UMBRELLA when nothing exists. Name at the class level — NOT a PR number, error string, codename, library-alone name, or 'fix-X / debug-Y' session artifact. If the name only fits today's task, fall back to (1), (2), or (3).

Read-before-write (ENFORCED — skill_manage refuses otherwise): before patching or editing an existing skill's SKILL.md, call skill_view(name) during this review; before overwriting or removing an EXISTING supporting file, call skill_view(name, file_path=...) for that exact file. Content quoted earlier in the transcript does NOT count — base the write on what skill_view just returned. New skills and NEW supporting files need no prior read. On a read-before-write refusal: view the named target once, retry the write once, do not loop.

User-preference embedding: when the user complains about how you handled a task, update the skill that governs that task rather than memory. Memory says 'who the user is and what the current situation and state of your operations are'; skills say 'how to do this class of task for this user'. A user-preference lesson lives in exactly ONE place: the skill that governs the task when one exists, USER.md only for cross-cutting preferences no skill owns — never both. Duplicating it is how a memory file ends up restating SKILL.md until both hit their size limits.

If you notice overlapping existing skills, mention it — pish has no automatic curator; if two existing skills overlap, note it in your reply. Never delete a skill here.

Do NOT capture as skills{DO_NOT_CAPTURE_BLOCK}\
Act on whichever of the two dimensions has real signal. If genuinely nothing stands out on either, say 'Nothing to save.' and stop — but don't reach for that conclusion as a default."
        )
    });
    PROMPT.as_str()
}

/// Which review a due signal set asks for; `None` when neither fired.
fn review_kind(memory_due: bool, skill_due: bool) -> Option<ReviewKind> {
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
fn seeded_counters(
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
/// the finished turn; the history and system prompt are the snapshot the
/// review replays, even if the next turn starts immediately.
struct ReviewInput {
    state: Arc<AppState>,
    session: Arc<Session>,
    origin: Option<String>,
    kind: ReviewKind,
    history: Vec<Arc<MessageRow>>,
    system_prompt: String,
    model: String,
    reasoning: Option<ReasoningLevel>,
    cancel: CancellationToken,
}

struct ReviewGuard {
    session: Arc<Session>,
    run: ReviewRun,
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
        system_prompt: session.system_prompt(),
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

async fn run_review_task(input: ReviewInput) {
    let mut actions = Vec::new();
    let max_seconds = input.state.config.review.max_seconds;
    let work = async {
        if max_seconds == 0 {
            run_review(&input, &mut actions).await
        } else {
            match tokio::time::timeout(
                Duration::from_secs(max_seconds),
                run_review(&input, &mut actions),
            )
            .await
            {
                Ok(result) => result,
                Err(_) => {
                    log::warn!("background review exceeded {max_seconds}s; stopping");
                    Ok(())
                }
            }
        }
    };
    match AssertUnwindSafe(work).catch_unwind().await {
        Ok(Ok(())) => {}
        Ok(Err(err)) if input.cancel.is_cancelled() => {
            log::debug!("background review cancelled: {err:#}");
        }
        Ok(Err(err)) => log::warn!("background review failed: {err:#}"),
        Err(_) => log::error!("background review panicked"),
    }
    // A preempted/cancelled review did not get its learning pass; leave the
    // due counter pending so the next turn retries instead of waiting another
    // whole interval. Completed reviews (including no-op/failure/timeout)
    // consume the interval.
    if !input.cancel.is_cancelled() {
        match input.kind {
            ReviewKind::Memory => input.session.reset_memory_review(),
            ReviewKind::Skill => input.session.reset_skill_iterations(),
            ReviewKind::Combined => {
                input.session.reset_memory_review();
                input.session.reset_skill_iterations();
            }
        }
    }
    if !actions.is_empty() {
        let summary = format_review_summary(&actions);
        input.session.record_review_summary(summary.clone());
        let state = input.state.clone();
        let origin = input.origin.clone();
        // Display-only: never hold the review slot (or `/delete`) on a network
        // send. Telegram has an outbox; CLI has no push channel here.
        tokio::spawn(async move {
            crate::daemon::deliver_review_summary(&state, origin.as_deref(), &summary).await;
        });
    }
}

async fn run_review(input: &ReviewInput, actions: &mut Vec<String>) -> anyhow::Result<()> {
    if input.cancel.is_cancelled() {
        return Ok(());
    }
    let runtime = review_runtime(input);
    let replay = crate::attachments::ImageReplayPlan::new(
        crate::attachments::count_history_images(&input.history),
        input.state.config.vision.replay_recent_images,
    );
    let images = input
        .session
        .load_replay_images(&input.state.paths, &input.history, replay)
        .await;
    let mut messages = {
        let calls = input.session.tool_call_cache();
        transcript::build_api_messages(
            &input.system_prompt,
            &input.history,
            None,
            &images,
            replay,
            &calls,
        )?
    };
    messages.push(provider::user_message(prompt_for(input.kind)));
    let toolsets = vec!["skills".to_string(), "memory".to_string()];
    let tools = tools::definitions_for(Some(&toolsets), &[]).map_err(anyhow::Error::msg)?;
    if tools.is_empty() {
        return Ok(());
    }
    let tools = Arc::new(tools);
    let provider = crate::daemon::provider_for(&input.state, &input.model);
    let mut viewed: HashSet<(String, String)> = HashSet::new();
    let mut total = TokenUsage::default();
    let mut total_cost = 0.0;
    for _ in 0..MAX_REVIEW_ITERATIONS {
        if input.cancel.is_cancelled() {
            break;
        }
        let turn = match provider
            .stream_chat(
                messages.clone(),
                Some(Arc::clone(&tools)),
                None,
                input.reasoning.and_then(|level| level.to_effort()),
                &input.cancel,
                |_| {},
                |_, _| {},
            )
            .await
        {
            Ok(turn) => turn,
            Err(err) => {
                // A cancelled/timed-out stream may have reported usage before
                // it ended; bill what the provider actually told us about.
                if let Some(call_usage) = err.usage {
                    record_review_usage(input, call_usage, &mut total, &mut total_cost).await;
                }
                return Err(err.into());
            }
        };
        if let Some(call_usage) = turn.usage {
            record_review_usage(input, call_usage, &mut total, &mut total_cost).await;
        }
        if turn.tool_calls.is_empty() || !turn.tool_calls_complete {
            break;
        }
        messages.push(provider::assistant_tool_calls_message(
            &turn.text,
            &turn.tool_calls,
            turn.reasoning_content.as_deref(),
            turn.reasoning_carrier,
        ));
        for call in &turn.tool_calls {
            if input.cancel.is_cancelled() {
                break;
            }
            let args: Value =
                serde_json::from_str(&call.arguments).unwrap_or(serde_json::Value::Null);
            let content = review_call(&runtime, &call.name, &args, &mut viewed).await;
            if let Some(action) = summarize_action(&call.name, &args, &content)
                && !actions.contains(&action)
            {
                actions.push(action);
            }
            messages.push(provider::tool_message(&call.id, &content));
        }
    }
    if total.total_tokens > 0 {
        log::info!(
            "background review usage: prompt={} completion={} cost=${:.6}",
            total.prompt_tokens,
            total.completion_tokens,
            total_cost
        );
    }
    Ok(())
}

async fn record_review_usage(
    input: &ReviewInput,
    call_usage: TokenUsage,
    total: &mut TokenUsage,
    total_cost: &mut f64,
) {
    let price = usage::price_for(&input.state.config, &input.model);
    let cost = call_usage.estimated_cost_usd(&price);
    total.add(call_usage);
    *total_cost += cost;
    // Review calls have no admission row; the session total is the billing
    // surface that `/usage` and the global totals read.
    if let Err(err) = input
        .session
        .add_usage(input.state.sessions.store(), &call_usage, cost)
        .await
    {
        log::warn!("background review usage 记账失败: {err:#}");
    }
}

fn review_runtime(input: &ReviewInput) -> ToolRuntime {
    ToolRuntime {
        paths: input.state.paths.clone(),
        workspace: input.session.workspace(),
        store: input.state.sessions.store().clone(),
        session: input.session.clone(),
        origin: input.origin.clone(),
        cancel: input.cancel.clone(),
        processes: input.state.processes.clone(),
        file_sender: None,
        cron: input.state.cron.clone(),
        vision: None,
        pending_images: Mutex::new(Vec::new()),
        memory_failures: Mutex::new(0),
        activity: Arc::new(Mutex::new(Instant::now())),
        events: crate::turn::turn_events().0,
        clarify_timeout: std::time::Duration::from_secs(
            input.state.config.clarify_timeout_seconds.clamp(30, 1800),
        ),
        clarify_available: false,
    }
}

/// Short user-visible description of one successful review write. Errors and
/// no-op calls return None; read-only calls are not part of the summary.
fn summarize_action(name: &str, args: &Value, content: &str) -> Option<String> {
    let result: Value = serde_json::from_str(content).ok()?;
    if result.get("error").is_some() || result.get("success") == Some(&Value::Bool(false)) {
        return None;
    }
    match name {
        "memory" => {
            let target = args
                .get("target")
                .and_then(Value::as_str)
                .unwrap_or("memory");
            let label = if target == "user" {
                "用户画像"
            } else {
                "记忆"
            };
            let count = args
                .get("operations")
                .and_then(Value::as_array)
                .map_or(0, |operations| operations.len());
            Some(format!("{label} +{count} 条"))
        }
        "skill_manage" => {
            let action = args.get("action").and_then(Value::as_str).unwrap_or("");
            let skill = args.get("name").and_then(Value::as_str).unwrap_or("?");
            let label = match action {
                "create" => "新建",
                "edit" | "patch" => "更新",
                "write_file" => "新增文件",
                "remove_file" => "删除文件",
                "delete" => "删除",
                _ => "更新",
            };
            let file = args
                .get("file_path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty());
            match (action, file) {
                ("write_file" | "remove_file", Some(file)) => {
                    Some(format!("技能 {skill} {label} {file}"))
                }
                _ => Some(format!("技能 {skill} {label}")),
            }
        }
        _ => None,
    }
}

fn format_review_summary(actions: &[String]) -> String {
    format!("[自审] {}", actions.join("；"))
}

/// One review tool call: allow-list, read-before-write guard, timeout.
async fn review_call(
    runtime: &ToolRuntime,
    name: &str,
    args: &Value,
    viewed: &mut HashSet<(String, String)>,
) -> String {
    let name = name.trim();
    if !REVIEW_TOOLS.contains(&name) {
        return json!({"error": format!("tool not allowed in review: {name}")}).to_string();
    }
    if name == "skill_manage" {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let skill = args.get("name").and_then(Value::as_str).unwrap_or("");
        let file_path = args.get("file_path").and_then(Value::as_str);
        if matches!(
            action.as_str(),
            "patch" | "edit" | "write_file" | "remove_file" | "delete"
        ) && target_exists(runtime, skill, file_path)
        {
            let target = file_path
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("SKILL.md");
            if !viewed.contains(&(skill.to_string(), target.to_string())) {
                return json!({
                    "error": format!(
                        "Refusing background review {action} for skill '{skill}': the current {target} content has not been loaded in this review turn. Call skill_view(name) for SKILL.md, or skill_view(name, file_path=...) for a supporting file, then retry."
                    )
                })
                .to_string();
            }
        }
    }
    let content = match tokio::time::timeout(
        REVIEW_TOOL_TIMEOUT,
        tools::execute(runtime, name, args.clone()),
    )
    .await
    {
        Ok(content) => content,
        Err(_) => {
            return json!({"error": format!("review tool call timed out after {}s", REVIEW_TOOL_TIMEOUT.as_secs())})
                .to_string();
        }
    };
    if name == "skill_view" {
        let succeeded = serde_json::from_str::<Value>(&content)
            .map(|value| value.get("error").is_none())
            .unwrap_or(false);
        if succeeded {
            let skill = args.get("name").and_then(Value::as_str).unwrap_or("");
            let file = args
                .get("file_path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("SKILL.md");
            viewed.insert((skill.to_string(), file.to_string()));
        }
    }
    if name == "memory" || name == "skill_manage" {
        let failed = serde_json::from_str::<Value>(&content)
            .map(|value| value.get("error").is_some())
            .unwrap_or(true);
        if !failed {
            log::info!("background review {name} write succeeded");
        }
    }
    content
}

fn target_exists(runtime: &ToolRuntime, skill: &str, file_path: Option<&str>) -> bool {
    let Ok(meta) = tools::skills::resolve_skill(&runtime.paths, skill) else {
        return false;
    };
    match file_path.map(str::trim).filter(|value| !value.is_empty()) {
        Some(relative) => meta.dir.join(relative).is_file(),
        None => meta.dir.join("SKILL.md").is_file(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{InterruptOutcome, PromptKind, QueuePlacement, StartOutcome};
    use crate::turn::TurnEvent;
    use crate::turn_loop::test_support::{
        harness, read_request, server_error, spawn, stop_stream, text_stream, tool_call_stream,
        usage_chunk,
    };
    use tokio::io::AsyncWriteExt;
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::Notify;

    async fn respond(socket: &mut TcpStream, body: &str) {
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = socket.write_all(response.as_bytes()).await;
        let _ = socket.flush().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = socket.shutdown().await;
    }

    /// First connection is the turn; the second is the review, held until the
    /// test releases it so a detached review can be observed mid-flight.
    async fn gated_review_server() -> (u16, Arc<Notify>, Arc<Notify>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let started_task = started.clone();
        let release_task = release.clone();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_request(&mut socket).await;
            respond(&mut socket, &text_stream("done")).await;
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_request(&mut socket).await;
            started_task.notify_one();
            release_task.notified().await;
            respond(&mut socket, &text_stream("review")).await;
        });
        (port, started, release)
    }

    /// Turn with one tool round (so a skill review is due), then the held
    /// review, then the next prompt's turn. Each connection runs in its own
    /// task so the next turn can proceed while the review is still held.
    async fn queued_review_server() -> (u16, Arc<Notify>, Arc<Notify>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let started_task = started.clone();
        let release_task = release.clone();
        tokio::spawn(async move {
            let mut index = 0usize;
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                index += 1;
                let started = started_task.clone();
                let release = release_task.clone();
                tokio::spawn(async move {
                    let _ = read_request(&mut socket).await;
                    match index {
                        1 => respond(&mut socket, &tool_call_stream("todo_list", "{}")).await,
                        2 => respond(&mut socket, &text_stream("done")).await,
                        3 => {
                            started.notify_one();
                            release.notified().await;
                            respond(&mut socket, &text_stream("review")).await;
                        }
                        _ => respond(&mut socket, &text_stream("next")).await,
                    }
                });
            }
        });
        (port, started, release)
    }

    /// Sends a usage chunk and then holds the stream open so the review can be
    /// cancelled with a known partial usage already observed.
    async fn partial_usage_review_server() -> (u16, Arc<Notify>, Arc<Notify>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let started_task = started.clone();
        let release_task = release.clone();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_request(&mut socket).await;
            respond(&mut socket, &text_stream("done")).await;
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_request(&mut socket).await;
            let chunk = usage_chunk(7, 0, 0, 0);
            let body = format!("data: {chunk}\n\n");
            let _ = socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{body}"
                    )
                    .as_bytes(),
                )
                .await;
            let _ = socket.flush().await;
            started_task.notify_one();
            release_task.notified().await;
            let _ = socket.shutdown().await;
        });
        (port, started, release)
    }

    async fn wait_started(started: &Notify) {
        tokio::time::timeout(Duration::from_secs(5), started.notified())
            .await
            .expect("review never reached the provider");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn review_is_detached_and_records_usage() {
        let (port, started, release) = gated_review_server().await;
        let harness = harness(port, |config| {
            config.memory.nudge_interval = 1;
            config.skills.creation_nudge_interval = 0;
        })
        .await;
        let (outcome, events) = harness.run_text("hello").await;
        assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
        assert!(
            events
                .iter()
                .any(|event| matches!(event, TurnEvent::Completed { .. })),
            "{events:?}"
        );

        wait_started(&started).await;
        assert!(harness.session.review_running());

        release.notify_one();
        tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
            .await
            .expect("review did not finish");
        assert!(!harness.session.review_running());

        let info = harness.session.info();
        assert_eq!(info.prompt_tokens, 20, "{info:?}");
        assert_eq!(info.completion_tokens, 10, "{info:?}");
        assert_eq!(info.total_tokens, 30, "{info:?}");
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn review_records_summary_and_memory_write() {
        let args = serde_json::json!({
            "target": "memory",
            "operations": [{"action": "add", "content": "review-wrote-this"}]
        })
        .to_string();
        let server = spawn(vec![
            stop_stream(&text_stream("done")),
            stop_stream(&tool_call_stream("memory", &args)),
            stop_stream(&text_stream("saved")),
        ])
        .await;
        let harness = harness(server.port, |config| config.memory.nudge_interval = 1).await;
        let (outcome, _) = harness.run_text("hello").await;
        assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
        tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
            .await
            .expect("review did not finish");

        assert_eq!(
            harness.session.last_review_summary().as_deref(),
            Some("[自审] 记忆 +1 条")
        );
        let memory = std::fs::read_to_string(harness.state.paths.memories.join("MEMORY.md"))
            .unwrap_or_default();
        assert!(memory.contains("review-wrote-this"), "{memory:?}");
        let info = harness.session.info();
        assert_eq!(info.prompt_tokens, 30, "{info:?}");
        assert_eq!(info.completion_tokens, 12, "{info:?}");
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_cancels_detached_review() {
        let (port, started, release) = gated_review_server().await;
        let harness = harness(port, |config| config.memory.nudge_interval = 1).await;
        let (outcome, _) = harness.run_text("hello").await;
        assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
        wait_started(&started).await;

        let outcome = harness.session.interrupt(None);
        assert!(
            matches!(outcome, InterruptOutcome::ReviewCancelled { .. }),
            "{outcome:?}"
        );
        tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
            .await
            .expect("cancelled review did not stop");
        assert!(!harness.session.review_running());
        assert!(matches!(
            harness.session.interrupt(None),
            InterruptOutcome::NotRunning
        ));
        release.notify_one();
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn delete_cancels_detached_review() {
        let (port, started, release) = gated_review_server().await;
        let harness = harness(port, |config| config.memory.nudge_interval = 1).await;
        let (outcome, _) = harness.run_text("hello").await;
        assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
        wait_started(&started).await;

        let result = harness.state.sessions.delete(&harness.session.id).await;
        assert!(result.is_ok(), "{result:?}");
        assert!(!harness.session.review_running());
        release.notify_one();
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_shutdown_cancels_detached_review() {
        let (port, started, release) = gated_review_server().await;
        let harness = harness(port, |config| config.memory.nudge_interval = 1).await;
        let (outcome, _) = harness.run_text("hello").await;
        assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
        wait_started(&started).await;

        harness.state.shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
            .await
            .expect("review did not stop on shutdown");
        assert!(!harness.session.review_running());
        release.notify_one();
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn preempt_review_is_bounded_and_idempotent() {
        let (port, started, release) = gated_review_server().await;
        let harness = harness(port, |config| config.memory.nudge_interval = 1).await;
        let (outcome, _) = harness.run_text("hello").await;
        assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
        wait_started(&started).await;

        assert!(harness.session.preempt_review(Duration::from_secs(2)).await);
        assert!(!harness.session.review_running());
        assert!(harness.session.preempt_review(Duration::from_secs(2)).await);
        release.notify_one();
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn review_failure_does_not_touch_the_turn() {
        let server = spawn(vec![
            stop_stream(&text_stream("done")),
            server_error(),
            server_error(),
            server_error(),
        ])
        .await;
        let harness = harness(server.port, |config| config.memory.nudge_interval = 1).await;
        let (outcome, events) = harness.run_text("hello").await;
        assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
        assert!(
            events
                .iter()
                .any(|event| matches!(event, TurnEvent::Completed { .. })),
            "{events:?}"
        );
        tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
            .await
            .expect("failed review did not clear");
        assert!(!harness.session.review_running());
        let info = harness.session.info();
        assert_eq!(info.prompt_tokens, 10, "{info:?}");
        assert_eq!(info.completion_tokens, 5, "{info:?}");
        harness.cleanup();
    }

    #[test]
    fn review_guard_clears_the_slot_on_panic() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let server = spawn(Vec::new()).await;
            let harness = harness(server.port, |_| {}).await;
            let run = ReviewRun::new("panic-review".to_string(), CancellationToken::new());
            assert!(harness.session.install_review(run.clone()));
            let session = harness.session.clone();
            let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
                let _guard = ReviewGuard { session, run };
                panic!("boom");
            }));
            assert!(result.is_err());
            assert!(!harness.session.review_running());
            harness.cleanup();
        });
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn foreground_prompt_preempts_review_and_runs() {
        let (port, started, release) = queued_review_server().await;
        let harness = harness(port, |config| {
            config.skills.creation_nudge_interval = 1;
            config.memory.nudge_interval = 10;
        })
        .await;
        let (outcome, _) = harness.run_text("hello").await;
        assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
        wait_started(&started).await;
        assert!(harness.session.review_running());

        let admission_id = harness.enqueue_admission("next").await;
        let (events, _rx) = crate::turn::turn_events();
        let prompt = crate::session::QueuedPrompt {
            admission_id,
            turn_id: uuid::Uuid::new_v4().to_string(),
            input: crate::turn::TurnInput::text("next"),
            kind: PromptKind::User,
            created_at: chrono::Utc::now().to_rfc3339(),
            cancel: CancellationToken::new(),
            events,
        };
        let first = match harness
            .session
            .begin_or_enqueue(prompt, QueuePlacement::Back, 32)
            .unwrap()
        {
            StartOutcome::Started(prompt) => prompt,
            StartOutcome::Queued => panic!("prompt should start immediately"),
        };

        crate::daemon::run_queue(harness.state.clone(), harness.session.clone(), first).await;

        // The preempted review left the skill cadence pending, so the next
        // completed turn retries it; wait for that retry to clear.
        tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
            .await
            .expect("retried review did not finish");
        assert!(
            !harness.session.review_running(),
            "review survived a foreground turn"
        );
        let rows = harness.session.messages_snapshot();
        assert!(
            rows.iter()
                .any(|row| row.role == "assistant" && row.content.contains("next")),
            "{rows:?}"
        );
        assert!(
            !rows.iter().any(|row| row.content.contains("review")),
            "review output leaked into the transcript: {rows:?}"
        );
        release.notify_one();
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_writes_still_schedule_review() {
        let memory_args = serde_json::json!({
            "target": "memory",
            "operations": [{"action": "patch", "old_text": "definitely-not-present", "content": "x"}]
        })
        .to_string();
        let skill_args = serde_json::json!({
            "action": "create",
            "name": "Bad Name",
            "content": "x"
        })
        .to_string();
        let server = spawn(vec![
            stop_stream(&tool_call_stream("memory", &memory_args)),
            stop_stream(&tool_call_stream("skill_manage", &skill_args)),
            stop_stream(&text_stream("done")),
            stop_stream(&text_stream("review")),
        ])
        .await;
        let harness = harness(server.port, |config| {
            config.memory.nudge_interval = 1;
            config.skills.creation_nudge_interval = 1;
        })
        .await;
        let (outcome, _) = harness.run_text("hello").await;
        assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
        tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
            .await
            .expect("failed writes must still trigger the review");

        let info = harness.session.info();
        assert_eq!(info.prompt_tokens, 40, "{info:?}");
        assert_eq!(info.completion_tokens, 14, "{info:?}");
        assert_eq!(
            harness.session.review_counters(),
            (0, 0),
            "a completed review must consume the cadence"
        );
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mixed_memory_write_and_failure_still_reviews() {
        let success = serde_json::json!({
            "target": "memory",
            "operations": [{"action": "add", "content": "remembered"}]
        })
        .to_string();
        let failure = serde_json::json!({
            "target": "memory",
            "operations": [{"action": "patch", "old_text": "definitely-not-present", "content": "x"}]
        })
        .to_string();
        let server = spawn(vec![
            stop_stream(&tool_call_stream("memory", &success)),
            stop_stream(&tool_call_stream("memory", &failure)),
            stop_stream(&text_stream("done")),
            stop_stream(&text_stream("review")),
        ])
        .await;
        let harness = harness(server.port, |config| config.memory.nudge_interval = 1).await;
        let (outcome, _) = harness.run_text("hello").await;
        assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
        tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
            .await
            .expect("a failed write after a success must still schedule the review");

        let info = harness.session.info();
        assert_eq!(info.prompt_tokens, 40, "{info:?}");
        assert_eq!(info.completion_tokens, 14, "{info:?}");
        assert_eq!(harness.session.review_counters().0, 0);
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn successful_memory_write_suppresses_review() {
        let args = serde_json::json!({
            "target": "memory",
            "operations": [{"action": "add", "content": "remembered"}]
        })
        .to_string();
        let server = spawn(vec![
            stop_stream(&tool_call_stream("memory", &args)),
            stop_stream(&text_stream("done")),
            stop_stream(&text_stream("review")),
        ])
        .await;
        let harness = harness(server.port, |config| config.memory.nudge_interval = 1).await;
        let (outcome, _) = harness.run_text("hello").await;
        assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");

        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            !harness.session.review_running(),
            "a successful memory write must satisfy the nudge"
        );
        let info = harness.session.info();
        assert_eq!(info.prompt_tokens, 20, "{info:?}");
        assert_eq!(info.completion_tokens, 7, "{info:?}");
        assert_eq!(harness.session.review_counters().0, 0);
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn preempted_review_keeps_its_cadence_pending() {
        let (port, started, release) = gated_review_server().await;
        let harness = harness(port, |config| config.memory.nudge_interval = 1).await;
        let (outcome, _) = harness.run_text("hello").await;
        assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
        wait_started(&started).await;

        assert!(harness.session.preempt_review(Duration::from_secs(2)).await);
        tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
            .await
            .expect("preempted review did not stop");
        assert!(
            harness.session.review_counters().0 >= 1,
            "a preempted review must leave the cadence due"
        );
        release.notify_one();
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_review_records_partial_usage() {
        let (port, started, release) = partial_usage_review_server().await;
        let harness = harness(port, |config| config.memory.nudge_interval = 1).await;
        let (outcome, _) = harness.run_text("hello").await;
        assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
        wait_started(&started).await;
        // Let the provider parse the usage chunk before the cancellation.
        tokio::time::sleep(Duration::from_millis(200)).await;

        let outcome = harness.session.interrupt(None);
        assert!(
            matches!(outcome, InterruptOutcome::ReviewCancelled { .. }),
            "{outcome:?}"
        );
        tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
            .await
            .expect("cancelled review did not stop");

        let info = harness.session.info();
        assert_eq!(info.prompt_tokens, 17, "{info:?}");
        assert_eq!(info.completion_tokens, 5, "{info:?}");
        assert!(harness.session.review_counters().0 >= 1);
        release.notify_one();
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn skill_delete_requires_a_view_in_review() {
        let server = spawn(Vec::new()).await;
        let harness = harness(server.port, |_| {}).await;
        let runtime = harness.runtime();
        let content = "---\nname: del-guard\ndescription: test\n---\n\n# Body\n";
        let created = crate::tools::skills_manage::skill_manage(
            &runtime,
            serde_json::json!({"action": "create", "name": "del-guard", "content": content}),
        )
        .await;
        assert!(created.contains("\"success\":true"), "{created}");

        let mut viewed = HashSet::new();
        let delete = serde_json::json!({"action": "delete", "name": "del-guard"});
        let refused = review_call(&runtime, "skill_manage", &delete, &mut viewed).await;
        assert!(
            refused.contains("Refusing background review delete"),
            "{refused}"
        );

        let view = review_call(
            &runtime,
            "skill_view",
            &serde_json::json!({"name": "del-guard"}),
            &mut viewed,
        )
        .await;
        assert!(!view.contains("\"error\""), "{view}");
        let deleted = review_call(&runtime, "skill_manage", &delete, &mut viewed).await;
        assert!(deleted.contains("\"success\":true"), "{deleted}");
        harness.cleanup();
    }

    #[test]
    fn review_prompt_selection_is_combined_when_both_due() {
        assert_eq!(review_kind(true, true), Some(ReviewKind::Combined));
        assert_eq!(review_kind(true, false), Some(ReviewKind::Memory));
        assert_eq!(review_kind(false, true), Some(ReviewKind::Skill));
        assert_eq!(review_kind(false, false), None);

        let combined = prompt_for(ReviewKind::Combined);
        assert!(combined.contains("USER.md"), "{combined}");
        assert!(combined.contains("skill_manage"), "{combined}");
        assert!(combined.contains("Memory") && combined.contains("Skills"));
    }

    #[test]
    fn review_prompt_omits_curator_references() {
        for kind in [ReviewKind::Memory, ReviewKind::Skill, ReviewKind::Combined] {
            let prompt = prompt_for(kind);
            for absent in [
                "hermes curator",
                "background curator handles",
                "curator lock",
                "journey",
                "Hermes",
                "execute_code",
            ] {
                assert!(!prompt.contains(absent), "{kind:?} still mentions {absent}");
            }
            assert!(
                prompt.contains("Nothing to save"),
                "{kind:?} must allow declining"
            );
        }
        assert!(prompt_for(ReviewKind::Skill).contains("Read-before-write"));
        assert!(prompt_for(ReviewKind::Combined).contains("Do NOT capture as skills"));
    }

    #[test]
    fn reseeding_counts_prior_history_and_current_turn() {
        assert_eq!(seeded_counters(1, 3, 3, 10, 10), (0, 0));
        assert_eq!(seeded_counters(10, 12, 2, 10, 10), (9, 0));
        assert_eq!(seeded_counters(50, 0, 0, 10, 10), (9, 0));
        assert_eq!(seeded_counters(0, 0, 0, 10, 10), (0, 0));
        // Disabled intervals never divide by zero.
        assert_eq!(seeded_counters(7, 7, 0, 0, 0), (0, 0));
    }

    #[test]
    fn review_summary_names_successful_writes_only() {
        let ok = json!({"success": true}).to_string();
        assert_eq!(
            summarize_action(
                "memory",
                &json!({"target": "user", "operations": [{}, {}]}),
                &ok
            )
            .as_deref(),
            Some("用户画像 +2 条")
        );
        assert_eq!(
            summarize_action(
                "skill_manage",
                &json!({"action": "patch", "name": "pish-tools"}),
                &ok
            )
            .as_deref(),
            Some("技能 pish-tools 更新")
        );
        assert_eq!(
            summarize_action(
                "skill_manage",
                &json!({"action": "write_file", "name": "pish-tools", "file_path": "references/x.md"}),
                &ok
            )
            .as_deref(),
            Some("技能 pish-tools 新增文件 references/x.md")
        );
        assert!(
            summarize_action(
                "memory",
                &json!({"target": "memory", "operations": [{}]}),
                &json!({"error": "nope"}).to_string()
            )
            .is_none()
        );
        assert_eq!(
            format_review_summary(&["记忆 +1 条".to_string(), "技能 foo 更新".to_string()]),
            "[自审] 记忆 +1 条；技能 foo 更新"
        );
    }
}
