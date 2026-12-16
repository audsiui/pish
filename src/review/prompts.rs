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
  • MEMORY.md (memory tool, target='memory'): standing environment facts, conventions and gotchas that matter every session; keep it to short rules and summaries.
  • Memory bank (memory_manage / memory_search / memory_view): durable exact details — paths, commands, IDs, dates, error strings, decisions and their reasons — stored in local SQLite and automatically recalled each turn by semantic search. There is no index in the system prompt: use memory_list or memory_search to find existing entries before adding, and memory_view(name) to read one in full.

A standing rule and its exact evidence are two linked records — the rule in MEMORY.md, the verbatim evidence in a memory-bank entry; do not copy the same detail into both. A fact stale within a week belongs in session history, not core memory or a bank entry.

Save only facts GROUNDED in this conversation — a user message or tool result you can point to. Never infer the user's traits, skill level, role, mood or preferences from topic, tone or tools used, and never turn a one-off request into a standing preference (in any store) unless the user marked it general ('always', 'from now on', 'remember') or stated a standing like/dislike ('I hate X', 'stop doing Y'). If unsure, leave it out — a wrong fact misleads every future session.

If MEMORY.md is at or above ~80% of its budget, move exact details to the memory bank (memory_manage) and keep one-line rules in core. When updating existing memory, patch the affected span and leave the rest untouched — add/patch/remove for core memory, create/edit/patch/append/delete for memory-bank entries — instead of rewriting a whole file or entry. Before editing, appending, patching or deleting an existing memory-bank entry during review, call memory_view(name) first; the review guard requires that read.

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
            "Review the conversation above and consider saving to memory if appropriate.\n\n{MEMORY_ROUTING_BLOCK}If something stands out, save it in the matching store. If nothing is worth saving, just say 'Nothing to save.' and stop."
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
Signals to look for (any one of these warrants action):
  • User corrected your style, tone, format, legibility, or verbosity. Frustration signals like 'stop doing X', 'this is too verbose', 'don't format like this', 'why are you explaining', 'just give me the answer', 'you always do Y and I hate it', or an explicit 'remember this' are FIRST-CLASS skill signals, not just memory signals. Update the relevant skill(s) to embed the preference so the next session starts already knowing.
  • User corrected your workflow, approach, or sequence of steps. Encode the correction as a pitfall or explicit step in the skill that governs that class of task.
  • Non-trivial technique, fix, workaround, debugging path, or tool-usage pattern emerged that a future session would benefit from. Capture it.
  • A skill that got loaded or consulted this session turned out to be wrong, missing a step, or outdated. Patch it NOW.

Preference order — prefer the earliest action that fits, but do pick one when a signal above fired:
  1. UPDATE A CURRENTLY-LOADED SKILL. Look back through the conversation for skills the user loaded via /skill-name or you read via skill_view. If any of them covers the territory of the new learning, PATCH that one first (re-load it with skill_view during this review). It is the skill that was in play, so it's the right one to extend — whoever wrote it: hand-written, installed, and bundled skills are all yours to improve.
  2. UPDATE AN EXISTING UMBRELLA (via skills_list + skill_view). If no loaded skill fits but an existing class-level skill does, patch it. Add a subsection, a pitfall, or broaden a trigger.
  3. ADD A SUPPORT FILE under an existing umbrella. Skills can be packaged with three kinds of support files — use the right directory per kind:
     • `references/<topic>.md` — topical depth needed only sometimes: a decision table, a reproduction recipe, provider quirks, condensed domain notes or API excerpts. Name it by TOPIC and extend an existing file when one covers the topic; do not create a per-session or per-incident file, and do not paste error transcripts — distill them to the rule.
     • `templates/<name>.<ext>` — starter files meant to be copied and modified (boilerplate configs, scaffolding, a known-good example the agent can `reproduce with modifications`).
     • `scripts/<name>.<ext>` — statically re-runnable actions the skill can invoke directly (verification scripts, fixture generators, deterministic probes, anything the agent should run rather than hand-type each time).
     Add support files via skill_manage action=write_file with file_path starting 'references/', 'templates/', or 'scripts/'. The umbrella's SKILL.md should gain a one-line pointer to any new support file so future agents know it exists.
  4. CREATE A NEW CLASS-LEVEL UMBRELLA SKILL when no existing skill covers the class. The name MUST be at the class level. The name MUST NOT be a specific PR number, error string, feature codename, library-alone name, or 'fix-X / debug-Y / audit-Z-today' session artifact. If the proposed name only makes sense for today's task, it's wrong — fall back to (1), (2), or (3).

This review refuses patch, edit, write_file and remove_file on an existing skill or supporting file until you load it with skill_view(name) in this review (pass file_path for a supporting file); content quoted earlier in the transcript may be stale. New skills and new supporting files need no prior read.

User-preference embedding (important): when the user expressed a style/format/workflow preference for a task class, put the lesson in the SKILL.md body of the skill that governs that task, not duplicated in memory. If no skill owns the preference, store the cross-cutting preference in USER.md instead. Memory captures 'who the user is and what the current situation and state of your operations are'; skills capture 'how to do this class of task for this user'.

If two existing skills overlap, note it in your reply — pish has no automatic curator. Never delete a skill here.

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
Signals that warrant a skill update (any one is enough):
  • User corrected your style, tone, format, legibility, verbosity, or approach. Frustration is a FIRST-CLASS skill signal, not just a memory signal. 'stop doing X', 'don't format like this', 'I hate when you Y' — embed the lesson in the skill that governs that task so the next session starts fixed.
  • Non-trivial technique, fix, workaround, or debugging path emerged.
  • A skill that was loaded or consulted turned out wrong, missing, or outdated — patch it now.

Preference order for skills — pick the earliest that fits:
  1. UPDATE A CURRENTLY-LOADED SKILL. Check what skills were loaded via /skill-name or skill_view in the conversation. If one of them covers the learning, PATCH it first (re-load it with skill_view during this review). It was in play; it's the right place, whoever wrote it.
  2. UPDATE AN EXISTING UMBRELLA (skills_list + skill_view to find the right one). Patch it.
  3. ADD A SUPPORT FILE under an existing umbrella via skill_manage action=write_file. Three kinds: `references/<topic>.md` for topical depth (decision tables, recipes, quirks, condensed domain notes) — extend an existing topical file before creating one, never a per-session file; `templates/<name>.<ext>` for starter files meant to be copied and modified; `scripts/<name>.<ext>` for statically re-runnable actions (verification, fixture generators, probes). Add a one-line pointer in SKILL.md so future agents find them.
  4. CREATE A NEW CLASS-LEVEL UMBRELLA when nothing exists. Name at the class level — NOT a PR number, error string, codename, library-alone name, or 'fix-X / debug-Y' session artifact. If the name only fits today's task, fall back to (1), (2), or (3).

This review refuses patch, edit, write_file and remove_file on an existing skill or supporting file until you load it with skill_view(name) in this review (pass file_path for a supporting file); content quoted earlier in the transcript may be stale. New skills and new supporting files need no prior read.

User-preference embedding: when the user complains about how you handled a task, update the skill that governs that task rather than memory. Memory says 'who the user is and what the current situation and state of your operations are'; skills say 'how to do this class of task for this user'. A user-preference lesson lives in exactly ONE place: the skill that governs the task when one exists, USER.md only for cross-cutting preferences no skill owns — never both. Duplicating it is how a memory file ends up restating SKILL.md until both hit their size limits.

If two existing skills overlap, note it in your reply — pish has no automatic curator. Never delete a skill here.

Do NOT capture as skills{DO_NOT_CAPTURE_BLOCK}\
Act on whichever of the two dimensions has real signal. If neither dimension has a grounded signal, say 'Nothing to save.' and stop."
        )
    });
    PROMPT.as_str()
}
