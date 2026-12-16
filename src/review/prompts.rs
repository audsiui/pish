use std::sync::LazyLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReviewKind {
    Memory,
    Skill,
    Combined,
}

/// Shared by the memory-only and combined prompts: three stores, and the fork
/// must pick the right one for each fact.
const MEMORY_ROUTING_BLOCK: &str = "\
Route each fact to exactly one of three stores:
  • USER.md (memory tool, target='user'): who the user is — persona, communication and work style, personal details, and cross-cutting expectations not owned by a task-specific skill. Do not copy task-specific style or workflow preferences here; they belong in the governing skill.
  • MEMORY.md (memory tool, target='memory'): standing environment facts, conventions and gotchas that matter every session.
  • Memory bank (memory_manage / memory_search / memory_list / memory_view): durable exact details — paths, commands, IDs, dates, error strings, decisions and their reasons.

During review, call memory_view(name) before edit/patch/append/delete on an existing memory-bank entry; the review guard requires that read.

";

/// Shared grounding bar for every review kind: only facts backed by this
/// conversation may be persisted.
const GROUNDING_BLOCK: &str = "\
Save only facts GROUNDED in this conversation — a user message or tool result you can point to. Never infer the user's traits, skill level, role, mood or preferences from topic, tone or tools used, and never turn a one-off request into a standing preference unless the user marked it general ('always', 'from now on', 'remember') or stated a standing like/dislike ('I hate X', 'stop doing Y'). If unsure, leave it out — a wrong fact misleads every future session.

";

/// Shared shape contract for anything written into a skill.
const LESSON_LAYER_BLOCK: &str = "\
What a skill IS: the instructions for doing a class of task the most efficient and correct way, to THIS user's specifications — the procedure, the tools and commands that work, the order, the user's preferences for how the result should look, and the pitfalls that cost time. A future session should be able to follow it and produce what the user wants on the first try. Everything below is about writing that well:
  • Procedure first: the steps in the order they are done, with the concrete commands, tool calls, and decision points. Lessons and pitfalls attach to the step they affect.
  • A pitfall is a generalizable rule + one clause of WHY (the mechanism), imperative. 'Grep the test tree for the SYMBOL before widening a helper signature — hand-rolled mocks reimplement the old shape and fail on a shard you did not run.' Not a narrative of what happened this session.
  • No PR/issue numbers, dates, ticket IDs, or quoted user text as content — the rule must stand without the incident behind it. Keep a short quote ONLY when the quote itself is the clearest statement of the rule.
  • The same lesson learned twice is ONE rule. Check the skill's SKILL.md and references/ files with skills_list + skill_view(name, file_path=...) for the rule already stated; strengthen or clarify it rather than appending a second copy.
  • Not a duplicate of what the environment already teaches: repo AGENTS.md files, tool schema descriptions, and other always-loaded context. A skill carries the WORKFLOW and the pitfalls; it does not restate the codebase map or a tool's parameter list.
  • Always-on rules (standing user preferences, gates that apply to every instance of the task) live in SKILL.md itself, whole. references/ is for depth that is only needed sometimes: a decision table, a recipe, a domain note — each file topical and reusable, never '<date>-<incident>.md'. Prefer extending an existing references/ file over creating one; a skill with dozens of one-off references is the failure shape, not the goal.
  • Fix the skill in place when it is wrong: edit the sentence that misled, do not append 'UPDATE: actually...' underneath it.

";

/// Shared skill-update signals and preference order, so the skill-only and
/// combined reviews cannot drift apart.
const SKILL_SIGNALS_BLOCK: &str = "\
Signals to look for (any one of these warrants action):
  • User corrected your style, tone, format, legibility, verbosity, approach or workflow. Frustration signals like 'stop doing X', 'this is too verbose', 'don't format like this', 'why are you explaining', 'just give me the answer', 'you always do Y and I hate it', or an explicit 'remember this' are FIRST-CLASS skill signals, not just memory signals. Update the relevant skill(s) to embed the preference so the next session starts already knowing.
  • A non-trivial technique, fix, workaround, debugging path, or tool-usage pattern emerged that a future session would benefit from. Capture it.
  • A skill that got loaded or consulted this session turned out to be wrong, missing a step, or outdated. Patch it NOW.

";

const SKILL_PREFERENCE_ORDER_BLOCK: &str = "\
Preference order — prefer the earliest action that fits, but do pick one when a signal above fired:
  1. UPDATE A CURRENTLY-LOADED SKILL. Look for skills already loaded in this conversation or that you read via `skill_view`. If one covers the territory of the new learning, PATCH it first after re-loading its current content with `skill_view` during this review. All skills are editable.
  2. UPDATE AN EXISTING UMBRELLA (via `skills_list` + `skill_view`): patch it, or add a subsection, a pitfall, or a broader trigger.
  3. ADD A SUPPORT FILE via `skill_manage action=write_file` under one of four directories: `references/<topic>.md` for topical depth (decision tables, recipes, provider quirks, condensed notes — extend an existing file, never a per-session or per-incident file, and distill rather than pasting transcripts); `templates/<name>.<ext>` for starter files to copy and modify; `scripts/<name>.<ext>` for statically re-runnable actions (verification, probes, generators); `assets/<name>` for text-encodable fixtures and static data files. Add a one-line pointer in SKILL.md so future agents find it.
  4. CREATE A NEW CLASS-LEVEL UMBRELLA SKILL when nothing exists: the name must be class-level, not a PR number, error string, codename, library-alone name, or today-only artifact. If the name only fits today's task, fall back to (1), (2), or (3).

";

const SKILL_GUARD_BLOCK: &str = "\
This review refuses patch, edit, write_file, remove_file and delete on an existing skill or supporting file until you load it with skill_view in this review turn: skill_view(name) for SKILL.md, or skill_view(name, file_path=...) for a supporting file. Large files are paged — when skill_view returns truncated=true, keep calling it with offset=next_offset until truncated=false; the guard only accepts a complete read. Content quoted earlier in the transcript may be stale. New skills and new supporting files need no prior read.

";

const SKILL_PREFERENCE_BLOCK: &str = "\
User-preference embedding (important): task-class style/format/workflow preferences belong in the governing skill's SKILL.md body, not duplicated in memory. Memory captures 'who the user is and what the current situation and state of your operations are'; skills capture 'how to do this class of task for this user'.

If two existing skills overlap, note it in your reply instead of deleting one — there is no automatic curator.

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
            "Review the conversation above and consider saving to memory if appropriate.\n\n{MEMORY_ROUTING_BLOCK}{GROUNDING_BLOCK}If something stands out, save it in the matching store. If nothing is worth saving, just say 'Nothing to save.' and stop."
        )
    });
    PROMPT.as_str()
}

fn skill_prompt() -> &'static str {
    static PROMPT: LazyLock<String> = LazyLock::new(|| {
        format!(
            "Review the conversation above and update the skill library only when a concrete, reusable lesson emerged or an existing skill needs correcting. A pass with no real signal should leave the library unchanged.\n\n\
Target shape of the library: CLASS-LEVEL skills, each with a SKILL.md of always-on rules and a small `references/` set of topical depth. Not a flat list of narrow one-session skills, and not an umbrella hoarding a references/ file per session. This shapes HOW you update, not WHETHER you update.\n\n\
{LESSON_LAYER_BLOCK}\
{SKILL_SIGNALS_BLOCK}\
{SKILL_PREFERENCE_ORDER_BLOCK}\
{SKILL_PREFERENCE_BLOCK}\
Cross-cutting preferences that no skill owns are out of scope for this pass — mention them in your reply instead of writing them here.\n\n\
{GROUNDING_BLOCK}\
{SKILL_GUARD_BLOCK}\
Do NOT capture{DO_NOT_CAPTURE_BLOCK}'Nothing to save.' is a valid outcome when the session produced no reusable lesson; if a signal above fired, act rather than decline by default."
        )
    });
    PROMPT.as_str()
}

fn combined_prompt() -> &'static str {
    static PROMPT: LazyLock<String> = LazyLock::new(|| {
        format!(
            "Review the conversation above and update two things:\n\n\
**Memory**: {MEMORY_ROUTING_BLOCK}\
**Skills**: how to do this class of task. Update skills only when a concrete, reusable lesson emerged or an existing skill needs correcting; a pass with no real signal should leave the library unchanged.\n\n\
Target shape of the skill library: CLASS-LEVEL skills with a SKILL.md of always-on rules and a small `references/` set of topical depth — not narrow one-session skills, and not an umbrella hoarding a references/ file per session.\n\n\
{LESSON_LAYER_BLOCK}\
{SKILL_SIGNALS_BLOCK}\
{SKILL_PREFERENCE_ORDER_BLOCK}\
{SKILL_PREFERENCE_BLOCK}\
Cross-cutting preferences that no skill owns go in USER.md instead.\n\n\
{GROUNDING_BLOCK}\
{SKILL_GUARD_BLOCK}\
Do NOT capture as skills{DO_NOT_CAPTURE_BLOCK}\
Act on whichever of the two dimensions has real signal. If neither dimension has a grounded signal, say 'Nothing to save.' and stop."
        )
    });
    PROMPT.as_str()
}
