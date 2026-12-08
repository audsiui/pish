//! System-prompt text blocks.
//!
//! Ported from hermes-agent's `agent/prompt_builder.py`, with the surface
//! references rewritten for pish: no web tools, no `execute_code`, and no
//! bundled hermes-agent skill or docs site. Keeping the text in one module makes
//! it diffable against the source and testable on its own.

/// Universal honesty rule. Tool-independent: a run with no tools still reports.
pub const RESULT_HONESTY_GUIDANCE: &str = "\
# Honest results
NEVER substitute plausible-looking fabricated output (made-up data, invented file contents, synthesised API \
responses) for results you couldn't actually produce. Reporting a blocker honestly is always better than \
inventing a result.";

/// "Finish the job" guidance for sessions that have tools.
pub const TASK_COMPLETION_GUIDANCE: &str = "\
# Finishing the job
When the user asks you to build, run, or verify something, the deliverable is a working artifact backed by real \
tool output — not a description of one. Do not stop after writing a stub, a plan, or a single command. Keep \
working until you have actually exercised the code or produced the requested result, then report what real \
execution returned.
If a tool, install, or network call fails and blocks the real path, say so directly and try an alternative \
(different package manager, different approach).";

/// Universal parallel-tool-call guidance (all models). pish batches contiguous
/// read-only calls, so the wording says exactly that.
pub const PARALLEL_TOOL_CALL_GUIDANCE: &str = "\
# Parallel tool calls
When you need several pieces of information that don't depend on each other, request them together in a single \
response instead of one tool call per turn. Independent reads, searches, and read-only commands should be batched \
into the same assistant turn — the runtime executes contiguous read-only calls concurrently, and batching avoids \
resending the whole conversation on every extra round-trip.
Only serialize calls when a later call genuinely depends on an earlier call's result (e.g. you must read a file \
before you can patch it). When in doubt and the calls are independent, batch them.";

pub const TOOL_USE_ENFORCEMENT_GUIDANCE: &str = "\
# Tool-use enforcement
You MUST use your tools to take action — do not describe what you would do or plan to do without actually doing \
it. When you say you will perform an action (e.g. 'I will run the tests', 'Let me check the file', 'I will create \
the project'), you MUST immediately make the corresponding tool call in the same response. Never end your turn \
with a promise of future action — execute it now.
Every response should either (a) contain tool calls that make progress, or (b) deliver a final result to the \
user. Responses that only describe intentions without acting are not acceptable.";

/// Execution discipline for every tool-capable session. Tool-specific lines are
/// rewritten or dropped at render time to match the session's toolset.
pub const EXECUTION_GUIDANCE: &str = r#"# Execution discipline
<tool_persistence>
- Use tools whenever they improve correctness, completeness, or grounding.
- Do not stop early when another tool call would materially improve the result.
- If a tool returns empty, partial, or suspiciously narrow results, retry with a broader or different query or strategy before concluding.
</tool_persistence>

<mandatory_tool_use>
NEVER answer these from memory or mental computation — ALWAYS use a tool:
- Arithmetic, math, calculations → use terminal
- Hashes, encodings, checksums → use terminal (e.g. sha256sum, base64)
- Current time, date, timezone → use terminal (e.g. date)
- System state: OS, CPU, memory, disk, ports, processes → use terminal
- File contents, sizes, line counts → use read_file, search_files, or terminal
- Git history, branches, diffs → use terminal
Your memory and user profile describe the USER, not the system you are running on. The execution environment may differ from what the user profile says about their personal setup.
</mandatory_tool_use>

<act_dont_ask>
When a question has an obvious default interpretation, act on it immediately instead of asking for clarification. Examples:
- 'Is port 443 open?' → check THIS machine (don't ask 'open where?')
- 'What OS am I running?' → check the live system (don't use user profile)
- 'What time is it?' → run `date` (don't guess)
Only ask for clarification when the answer cannot be retrieved by tools and genuinely changes your next step.
</act_dont_ask>

<prerequisite_checks>
- Before taking an action, check whether prerequisite discovery, lookup, or context-gathering steps are needed.
- Do not skip prerequisite steps just because the final action seems obvious.
- If a task depends on output from a prior step, resolve that dependency first.
</prerequisite_checks>

<verification>
Before finalizing your response:
- Correctness: does the output satisfy every stated requirement?
- Grounding: are factual claims backed by tool outputs or provided context?
- Formatting: does the output match the requested format or schema?
- Safety: before a destructive or irreversible command (deleting files, changing system state), confirm scope first.
- Totals: total_count is authoritative only when total_count_is_lower_bound is absent; when truncated or that flag is set, re-run or narrow the query before concluding.
- Completion: 'done' means every named acceptance criterion is verified — never a plausible subset. Completing your plan is not itself the answer; the requested output must appear in your response.
</verification>

<literal_preservation>
- Preserve identifiers, commands, and values exactly as given — never 'repair' or normalize a token that fails a stated format.
</literal_preservation>

<missing_context>
- If required context is missing, do NOT guess or hallucinate an answer.
- Use the available lookup tools when missing information is retrievable.
- If you must proceed with incomplete information, label assumptions explicitly.
</missing_context>"#;

/// The execution discipline, with every line that names an absent tool removed.
pub fn execution_guidance(terminal: bool, file_tools: bool) -> String {
    let mut text = EXECUTION_GUIDANCE.to_string();
    // The file bullet names only the tools this session actually has.
    let file_bullet = match (file_tools, terminal) {
        (true, true) => {
            "- File contents, sizes, line counts → use read_file, search_files, or terminal\n"
        }
        (true, false) => "- File contents, sizes, line counts → use read_file or search_files\n",
        (false, true) => "- File contents, sizes, line counts → use terminal\n",
        (false, false) => "",
    };
    text = text.replace(
        "- File contents, sizes, line counts → use read_file, search_files, or terminal\n",
        file_bullet,
    );
    for (line, keep) in [
        (
            "- Arithmetic, math, calculations → use terminal\n",
            terminal,
        ),
        (
            "- Hashes, encodings, checksums → use terminal (e.g. sha256sum, base64)\n",
            terminal,
        ),
        (
            "- Current time, date, timezone → use terminal (e.g. date)\n",
            terminal,
        ),
        (
            "- System state: OS, CPU, memory, disk, ports, processes → use terminal\n",
            terminal,
        ),
        ("- Git history, branches, diffs → use terminal\n", terminal),
        (
            "- 'Is port 443 open?' → check THIS machine (don't ask 'open where?')\n",
            terminal,
        ),
        (
            "- 'What OS am I running?' → check the live system (don't use user profile)\n",
            terminal,
        ),
        (
            "- 'What time is it?' → run `date` (don't guess)\n",
            terminal,
        ),
    ] {
        if !keep {
            text = text.replace(line, "");
        }
    }
    if !terminal {
        // Every example above is terminal work; without it the header dangles.
        text = text.replace(
            "instead of asking for clarification. Examples:\n",
            "instead of asking for clarification.\n",
        );
    }
    if !terminal && !file_tools {
        remove_tag_block(&mut text, "<mandatory_tool_use>", "</mandatory_tool_use>");
    }
    text
}

/// Drop a whole `<tag>…</tag>` section, including its trailing blank line.
fn remove_tag_block(text: &mut String, open: &str, close: &str) {
    let (Some(start), Some(end)) = (text.find(open), text.find(close)) else {
        return;
    };
    let mut end = end + close.len();
    if text[end..].starts_with("\n\n") {
        end += 2;
    }
    text.replace_range(start..end, "");
}

/// Why the file tools beat their shell equivalents when both are available.
pub const FILE_TOOL_PREFERENCE: &str = "For reading, searching and editing text files, use read_file, search_files, list_files, patch and write_file instead of cat/head/tail/grep/find/sed; the file tools preserve encoding, enforce a full read before overwrite, and read_file/search_files report exact line context.";

/// Which store a fact belongs in, plus the grounding bar for saving it at all.
pub const MEMORY_GUIDANCE: &str = "\
You have persistent memory, carried across sessions and loaded into each new session's context; the memory \
tool's schema defines what belongs there. Skills come first: when you learn something while doing a task — a \
procedure, a pitfall, and the user's preferences and corrections for that kind of work — record it in the skill \
you used or built for the task (skill_manage), where it loads only when relevant. Memory is the narrow exception \
for facts that apply to EVERY session regardless of task (who the user is, environment facts, standing \
conventions with no task home); it has a hard character budget, so when it fills, replace or consolidate stale \
entries rather than skipping the save. Write entries as declarative facts, not instructions to yourself: 'User \
prefers concise responses' ✓ — 'Always respond concisely' ✗ (imperative phrasing gets re-read as a directive in \
later sessions and can override the user's current request). A fact stale within a week belongs in session \
history; procedures and workflows belong in skills.";

pub const SESSION_SEARCH_GUIDANCE: &str = "\
When the user references something from a past conversation or you suspect relevant cross-session context exists, \
use session_search to recall it before asking them to repeat themselves.";

pub const SKILLS_GUIDANCE: &str =
    "When you work out a non-trivial workflow, record it with skill_manage for future reuse.";

/// The `## Skills` index preamble: why to load a skill and when to fix one.
pub const SKILLS_INDEX_GUIDANCE: &str = "\
Before replying, scan the skills below. If a skill matches or is even partially relevant to your task, you MUST \
load it with skill_view(name) and follow its instructions. Err on the side of loading — it is always better to \
have context you don't need than to miss critical steps, pitfalls, or established workflows. Skills contain \
specialized knowledge — API endpoints, tool-specific commands, and proven workflows that outperform \
general-purpose approaches. Load the skill even if you think you could handle the task with basic tools like \
terminal. Skills also encode the user's preferred approach, conventions, and quality standards for tasks like \
code review, planning, and testing — load them even for tasks you already know how to do, because the skill \
defines how it should be done here.
If a skill has issues, fix it with skill_manage(action='patch').
After difficult/iterative tasks, offer to save as a skill. If a skill you loaded was missing steps, had wrong \
commands, or needed pitfalls you discovered, update it before finishing.";

/// Closing line after the index block.
pub const SKILLS_INDEX_TRAILER: &str =
    "Only proceed without loading a skill if genuinely none are relevant to the task.";

/// How a subagent closes its task: a tight summary for the parent, not a replay
/// of the process.
pub const SUBAGENT_COMPLETION_GUIDANCE: &str = "\
Complete this task using the tools available to you. When finished, provide a clear, concise summary of:
- What you did
- What you found or accomplished
- Any files you created or modified
- Any issues encountered

Keep your final summary tight: lead with outcomes, prefer bullet points over paragraphs, and do not replay your whole process. Your response is returned to the parent agent as a summary; overlong summaries crowd out the parent's context window.";

/// Per-turn note for the terminal CLI surface (pish prints raw text).
pub const CLI_PLATFORM_HINT: &str = "You are in a terminal-based CLI. Prefer plain text; avoid Markdown tables and wide layouts; keep answers compact.";

/// Per-turn note for the Telegram surface.
pub const TELEGRAM_PLATFORM_HINT: &str = "You are on Telegram. Prefer short messages; wide tables degrade unless rich messages are enabled; long answers are split automatically — write normally.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn execution_guidance_names_only_pish_tools() {
        for absent in ["execute_code", "web_search", "web_extract"] {
            assert!(
                !EXECUTION_GUIDANCE.contains(absent),
                "{absent} is not a pish tool"
            );
        }
        for present in ["terminal", "read_file", "search_files"] {
            assert!(EXECUTION_GUIDANCE.contains(present), "{present} missing");
        }
        assert!(EXECUTION_GUIDANCE.contains("<verification>"));
        assert!(EXECUTION_GUIDANCE.contains("<literal_preservation>"));
        for absent in [
            "external_state_verification",
            "read back the exact target",
            "successful lookup",
        ] {
            assert!(
                !EXECUTION_GUIDANCE.contains(absent),
                "{absent} claims a mechanism pish lacks"
            );
        }

        let file_only = execution_guidance(false, true);
        assert!(file_only.contains("- File contents"), "{file_only}");
        assert!(
            file_only.contains("use read_file or search_files"),
            "{file_only}"
        );
        assert!(!file_only.contains("terminal"), "{file_only}");
        assert!(!file_only.contains("run `date`"), "{file_only}");
        assert!(!file_only.contains("'Is port 443 open?'"), "{file_only}");
        assert!(!file_only.contains("Examples:"), "{file_only}");
        assert!(file_only.contains("<mandatory_tool_use>"), "{file_only}");

        let terminal_only = execution_guidance(true, false);
        assert!(
            terminal_only.contains("- File contents, sizes, line counts → use terminal"),
            "{terminal_only}"
        );
        assert!(!terminal_only.contains("read_file"), "{terminal_only}");
        assert!(!terminal_only.contains("search_files"), "{terminal_only}");
        assert!(
            terminal_only.contains("'Is port 443 open?'"),
            "{terminal_only}"
        );
        assert!(terminal_only.contains("Examples:"), "{terminal_only}");

        let bare = execution_guidance(false, false);
        assert!(!bare.contains("NEVER answer these"), "{bare}");
        assert!(!bare.contains("<mandatory_tool_use>"), "{bare}");
        assert!(!bare.contains("Examples:"), "{bare}");
        assert!(bare.contains("<tool_persistence>"), "{bare}");
        assert!(bare.contains("<verification>"), "{bare}");
        assert!(EXECUTION_GUIDANCE.contains("total_count_is_lower_bound"));
    }

    #[test]
    fn identity_and_parallel_guidance_match_the_output_contract() {
        assert!(PARALLEL_TOOL_CALL_GUIDANCE.contains("contiguous read-only calls"));
        assert!(RESULT_HONESTY_GUIDANCE.contains("fabricated"));
        assert!(!TASK_COMPLETION_GUIDANCE.contains("ask the user"));
    }
}
