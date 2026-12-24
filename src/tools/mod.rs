use anyhow::Result;
use openai_dive::v1::resources::chat::{
    ChatCompletionFunction, ChatCompletionTool, ChatCompletionToolType,
};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::attachments::StoredImage;
use crate::channel::ChannelRoute;
use crate::cron::service::CronService;
use crate::paths::PishPaths;
use crate::process::{ProcessRegistry, ProcessRequest};
use crate::provider::Provider;
use crate::session::Session;
use crate::store::Store;

pub mod clarify;
pub mod cron;
pub mod delegation;
pub mod fs;
pub mod image;
pub mod memory;
pub mod memory_bank;
pub mod search;
pub mod session;
pub mod skills;
pub mod skills_manage;
pub mod todo;
pub mod toolsets;

pub type FileFuture = Pin<Box<dyn Future<Output = Result<String>> + Send>>;
pub type FileSender = Arc<dyn Fn(i64, PathBuf) -> FileFuture + Send + Sync>;

/// Runtime dependencies and per-turn state a tool call may use.
pub struct ToolRuntime {
    pub paths: PishPaths,
    pub workspace: PathBuf,
    pub store: Store,
    pub session: Arc<Session>,
    /// Daemon state; tools that spawn background work (delegation) need it.
    pub state: Arc<crate::daemon::AppState>,
    /// Tool names this turn's surface excludes; a spawned child inherits them.
    pub excluded_tools: Vec<&'static str>,
    pub origin: Option<ChannelRoute>,
    pub cancel: CancellationToken,
    pub processes: ProcessRegistry,
    pub file_sender: Option<FileSender>,
    pub cron: Arc<CronService>,
    /// Vision model for `view_image`; `None` attaches the image to the main
    /// conversation instead.
    pub vision: Option<Arc<Provider>>,
    pub pending_images: Mutex<Vec<StoredImage>>,
    /// Files the agent sent this turn; persisted on the next assistant row.
    pub pending_files: Mutex<Vec<crate::attachments::StoredFile>>,
    /// 当前 turn 内连续失败的 memory 操作数；成功一次归零。
    pub memory_failures: Mutex<u32>,
    /// Last moment the turn provably made progress; long tools keep the
    /// inactivity watchdog from cancelling a healthy turn.
    pub activity: Arc<Mutex<Instant>>,
    /// The live turn's event stream: `clarify` pushes its question here and
    /// checks `receiver_count()` before waiting for an answer nobody can give.
    pub events: crate::turn::TurnEvents,
    /// Upper bound on one `clarify` wait (the outer tool deadline adds grace).
    pub clarify_timeout: Duration,
    /// False for notice/cron turns, whose event receiver never answers.
    pub clarify_available: bool,
}

impl ToolRuntime {
    pub fn queue_image(&self, image: StoredImage) {
        self.pending_images
            .lock()
            .expect("lock poisoned")
            .push(image);
    }

    pub fn take_pending_images(&self) -> Vec<StoredImage> {
        std::mem::take(&mut *self.pending_images.lock().expect("lock poisoned"))
    }

    pub fn queue_sent_file(&self, file: crate::attachments::StoredFile) {
        self.pending_files.lock().expect("lock poisoned").push(file);
    }

    pub fn take_pending_files(&self) -> Vec<crate::attachments::StoredFile> {
        std::mem::take(&mut *self.pending_files.lock().expect("lock poisoned"))
    }
}

pub const DEFAULT_TOOL_TIMEOUT: Duration = Duration::from_secs(120);

/// The outer deadline for one tool call. A tool with its own timeout gets a
/// grace window so its own cancellation message wins; `send_file` gets a
/// larger fixed budget for 50 MB Telegram uploads.
pub fn timeout_budget(name: &str, args: &Value, clarify_timeout: Duration) -> Duration {
    let secs = |key: &str, default: u64| {
        args.get(key)
            .and_then(Value::as_u64)
            .unwrap_or(default)
            .clamp(1, 3600)
    };
    match name {
        "terminal" => Duration::from_secs(secs("timeout", 180) + 30),
        "process" if args.get("action").and_then(Value::as_str) == Some("wait") => {
            Duration::from_secs(secs("timeout", 30) + 15)
        }
        "send_file" => Duration::from_secs(300),
        // The tool waits for a person; its own deadline must be the one that
        // fires, so the outer wrapper gets a grace window instead of clipping
        // a card that is still on screen.
        "clarify" => clarify_timeout + Duration::from_secs(30),
        _ => DEFAULT_TOOL_TIMEOUT,
    }
}

/// Tool definitions for an optional toolset selection.
///
/// `None` exposes every tool; `Some([])` exposes none; `Some(list)` exposes the
/// union of those toolsets. Unknown names are rejected by `toolsets::resolve`
/// before a job is stored, so this only filters.
pub fn definitions_for(
    toolsets: Option<&[String]>,
    exclude: &[&str],
) -> Result<Vec<ChatCompletionTool>, String> {
    let tools = all_definitions();
    Ok(tools
        .into_iter()
        .filter(|tool| {
            let name = tool.function.name.as_str();
            !exclude.contains(&name) && toolsets::allows(toolsets, name)
        })
        .collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolSchedule {
    /// Safe to run concurrently with other calls in the same read-only run.
    Parallel,
    /// Must run alone, in call order.
    Serial,
}

/// Scheduling classification for every tool in `all_definitions`. Kept as an
/// explicit table so a newly added tool cannot silently inherit a default;
/// `every_tool_has_a_schedule` makes a missing entry a test failure.
const TOOL_SCHEDULES: &[(&str, ToolSchedule)] = &[
    ("read_file", ToolSchedule::Parallel),
    ("view_image", ToolSchedule::Serial),
    ("write_file", ToolSchedule::Serial),
    ("patch", ToolSchedule::Serial),
    ("list_files", ToolSchedule::Parallel),
    ("search_files", ToolSchedule::Parallel),
    ("session_search", ToolSchedule::Parallel),
    ("session_delete", ToolSchedule::Serial),
    ("terminal", ToolSchedule::Serial),
    ("process", ToolSchedule::Serial),
    ("send_file", ToolSchedule::Serial),
    ("clarify", ToolSchedule::Serial),
    ("todo_list", ToolSchedule::Serial),
    ("memory", ToolSchedule::Serial),
    ("memory_search", ToolSchedule::Serial),
    ("memory_view", ToolSchedule::Parallel),
    ("memory_list", ToolSchedule::Parallel),
    ("memory_manage", ToolSchedule::Serial),
    // skill_view records usage to disk, so it is not read-only.
    ("skill_view", ToolSchedule::Serial),
    ("skills_list", ToolSchedule::Parallel),
    ("skill_manage", ToolSchedule::Serial),
    ("delegate_task", ToolSchedule::Serial),
    ("cronjob_manage", ToolSchedule::Serial),
];

pub(crate) fn tool_schedule(name: &str) -> ToolSchedule {
    TOOL_SCHEDULES
        .iter()
        .find_map(|(tool, schedule)| (*tool == name).then_some(*schedule))
        .unwrap_or(ToolSchedule::Serial)
}

/// The tool surface for one request: names for validation plus each tool's
/// parameter schema for argument coercion. Built once per distinct tool
/// surface alongside its `ToolPayload`.
#[derive(Debug, Default)]
pub(crate) struct ToolCatalog {
    names: HashSet<String>,
    schemas: HashMap<String, Value>,
    parallel_safe: HashSet<String>,
}

impl ToolCatalog {
    pub(crate) fn from_definitions(definitions: &[ChatCompletionTool]) -> Self {
        let mut names = HashSet::with_capacity(definitions.len());
        let mut schemas = HashMap::with_capacity(definitions.len());
        let mut parallel_safe = HashSet::new();
        for tool in definitions {
            let name = tool.function.name.clone();
            if tool_schedule(&name) == ToolSchedule::Parallel {
                parallel_safe.insert(name.clone());
            }
            names.insert(name.clone());
            schemas.insert(name, tool.function.parameters.clone());
        }
        Self {
            names,
            schemas,
            parallel_safe,
        }
    }

    pub(crate) fn contains(&self, name: &str) -> bool {
        self.names.contains(name)
    }

    pub(crate) fn schema(&self, name: &str) -> Option<&Value> {
        self.schemas.get(name)
    }

    /// Whether this catalog classifies the named tool as parallel-safe.
    pub(crate) fn is_parallel_safe(&self, name: &str) -> bool {
        self.parallel_safe.contains(name)
    }

    pub(crate) fn names_sorted(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.names.iter().map(String::as_str).collect();
        names.sort_unstable();
        names
    }

    #[cfg(test)]
    pub(crate) fn test_catalog(names: &[&str]) -> Self {
        Self {
            names: names.iter().map(|name| (*name).to_string()).collect(),
            schemas: HashMap::new(),
            parallel_safe: names
                .iter()
                .filter(|name| tool_schedule(name) == ToolSchedule::Parallel)
                .map(|name| (*name).to_string())
                .collect(),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_schema(mut self, name: &str, schema: Value) -> Self {
        self.schemas.insert(name.to_string(), schema);
        self
    }
}

/// Every defined tool must have an explicit schedule entry; otherwise a new
/// tool would silently fall back to serial or (if mislabeled) run concurrently.
#[cfg(test)]
mod schedule_tests {
    use super::*;

    #[test]
    fn every_tool_has_a_schedule() {
        let mut defined: Vec<String> = all_definitions()
            .into_iter()
            .map(|tool| tool.function.name)
            .collect();
        let mut classified: Vec<String> = TOOL_SCHEDULES
            .iter()
            .map(|(name, _)| (*name).to_string())
            .collect();
        defined.sort();
        classified.sort();
        assert_eq!(
            defined, classified,
            "TOOL_SCHEDULES must list exactly every tool definition"
        );
    }
}

fn all_definitions() -> Vec<ChatCompletionTool> {
    let tools = vec![
        tool(
            "read_file",
            "Read a text file with line numbers. offset is 1-based (default 1); limit pages lines (default 2000, max 5000). truncated=true when content is incomplete; next_offset is the next line to request. A single line over 100000 chars is clipped and returns a hint to read it with terminal. Refuses binary content and files over 32 MiB. Decodes UTF-8/UTF-8 BOM/UTF-16 LE/BE; legacy 8-bit files return lossily as encoding='legacy' and cannot be rewritten. Consecutive pages covering the whole file set full_read=true and allow write_file to overwrite it.",
            schema::<fs::ReadFileArgs>(),
        ),
        tool(
            "view_image",
            "View a local image file (png/jpg/jpeg/webp/gif by extension). Returns either {ok, path, mode:'aux', description} with a text description, or {ok, path, mode:'main', attachment, image, note} which attaches the image to the next message. Fails on unsupported extension, missing/non-regular/undecodable image, or an empty description.",
            schema::<image::ViewImageArgs>(),
        ),
        tool(
            "write_file",
            "Write a text file, creating parent directories. New files are UTF-8; an existing file must have been fully read (consecutive read_file pages covering the whole file) and unmodified since, else the write is refused. Existing encoding (UTF-8/UTF-8 BOM/UTF-16) and line endings are preserved; binary and legacy 8-bit files are refused. Max 32 MiB after encoding. For .json/.yaml/.yml, syntax_error reports a new parse error introduced by this write (null otherwise). Returns {path, bytes, syntax_error}.",
            schema::<fs::WriteFileArgs>(),
        ),
        tool(
            "patch",
            "Replace an exact string in a file; no prior read is required. old must be non-empty and must exist (even with replace_all=true); fails on multiple matches unless replace_all=true. LF/CRLF differences are normalized to the file's line-ending style; new text adopts that style. Only UTF-8/UTF-16 text files are supported (binary and legacy 8-bit refused); result must stay <=32 MiB. Clears the read baseline, so write_file then requires a fresh full read. Returns {path, replacements}.",
            schema::<fs::PatchArgs>(),
        ),
        tool(
            "list_files",
            "List files under a directory, honoring hidden-file and ignore rules (.gitignore/.ignore/Git excludes); an explicit file path is returned even if hidden or ignored and bypasses glob filtering. Optional glob matches workspace-relative or absolute paths. limit defaults to 1000, max 5000; offset skips files (default 0, max 100000); order=discovery (default) or modified (newest-first, full scan). Returns files, total_count, truncated, next_offset when more remain and optional limit_reason; when the walk stopped early or some paths failed to scan, total_count_is_lower_bound is true and warning lists failures.",
            schema::<search::ListFilesArgs>(),
        ),
        tool(
            "search_files",
            "Regex-search file contents (Rust regex, line-based; no multi-line, look-around, or backreferences), honoring hidden-file and ignore rules (.gitignore/.ignore/Git excludes); an explicit file path is searched even if hidden or ignored. Optional glob matches workspace-relative or absolute paths. output_mode=content (default) returns path:line:match rows plus context rows; count returns per-file hit counts. limit defaults to 200, max 1000; context is capped at 10, offset at 100,000 and pages results; long lines are clipped at 4000 chars (clipped_lines and hint point to read_file for the full line). Returns matches/counts, total_count, truncated; total_count_is_lower_bound is true when truncated or some paths failed to scan, with warning.",
            schema::<search::SearchFilesArgs>(),
        ),
        tool(
            "session_search",
            "Search or read past conversations. Telegram/WebUI turns only see sessions in the same channel; unbound turns see all channels. Search and session lists exclude cron, subagent and preset messages; single-session reads reject cron sessions and channel mismatches. Modes: query searches (optional session_id restricts); no arguments lists recent sessions; with session_id, message_id reads one message (content_offset/content_limit and tool_calls_offset/tool_calls_limit page long content and tool_calls JSON), around_message_id returns a window around a hit, before_seq pages older messages, and neither returns the latest messages. Query syntax: keywords (implicit AND), \"quoted phrases\", AND/OR/NOT, prefix*; multi-term plain queries retry any term when AND misses. sort=relevance|newest|oldest; limit default 20, max 100. Query hits cap content at 4000 chars and return content_total_chars/content_next_offset; continue with session_id+message_id+content_offset. before/after are previews (1200/200 chars); open one by its id via message_id. Message reads return content_total_chars/content_next_offset and tool_calls_total_chars/tool_calls_next_offset.",
            schema::<session::SessionSearchArgs>(),
        ),
        tool(
            "session_delete",
            "Delete a past conversation by exact session id (find it with session_search), including its transcript, child sessions, attachments, per-session files, background processes and notification/cron references. Refuses when the session has a running turn or running subagents; only current-channel sessions can be deleted, and cron/subagent sessions or turns cannot call this tool. Cannot be undone. Returns {deleted, session_id}.",
            schema::<session::SessionDeleteArgs>(),
        ),
        tool(
            "terminal",
            "Run a shell command (PowerShell on Windows, bash on Linux). By default cwd and env changes persist across calls; passing workdir overrides the directory for this call only and disables cwd/env persistence for this call. timeout is seconds (default 180, clamped 1-3600). When truncated=true, full_output_path points to a spill file (full output up to 5000000 chars; files older than 7 days are cleaned). background=true starts a managed process (manage with process); notify (default true) requests a completion notice when it exits (suppressed for subagent turns).",
            schema::<TerminalArgs>(),
        ),
        tool(
            "process",
            "Manage background processes started with terminal background=true. Actions: list (this session), poll (status + new output since last poll), log (paged output; reads the spill file when present), wait (until exit or timeout, default 30s; returns timed_out), kill, write (raw stdin), submit (stdin + newline), close (stdin EOF; process keeps running). id is required for all actions except list; data is required for write/submit. Output beyond the 100000-char memory buffer sets truncated=true and full_output_path to the spill file (up to 5000000 chars; 7-day cleanup); read/search that path for earlier output. See schema for offset/limit/timeout defaults.",
            schema::<ProcessArgs>(),
        ),
        tool(
            "send_file",
            "Send a file to the current chat as an attachment. Supported only on Telegram and WebUI turns; errors on missing origin or Telegram without a sender. path is absolute or workspace-relative and must be an existing regular file (Telegram max 50 MiB). WebUI previews browser-viewable formats (images, audio, video, text/code, PDF, DOCX, spreadsheets) inline and downloads unsupported formats; returns {ok, sent, name, size, mime}. Telegram returns the delivery result.",
            schema::<SendFileArgs>(),
        ),
        tool(
            "clarify",
            "Ask the user 1-5 structured questions when a decision blocks progress and tools cannot resolve it. Each question offers up to 4 choices (a plain label or {label, description, preview}; the schema lists limits) or is open-ended when choices are empty; multi_select allows several picks. Telegram supports free-text/Other answers; choice questions can be skipped on all surfaces, and WebUI can skip any question (an open-ended Telegram question must be answered or the turn stopped). Needs a live chat; returns {responses, outcome}; each response has question, choices_offered, status (answered/skipped/unanswered) and user_response; outcome is submitted/timed_out/cancelled/unavailable, or error if another question is pending. The timeout is shared across questions. Not for background or cron work.",
            schema::<clarify::ClarifyArgs>(),
        ),
        tool(
            "todo_list",
            "Track multi-step work (3+ steps) or several user tasks; for 'all N items' tasks, list every instance separately. No todos reads the current list. With todos: merge=false (default) replaces the whole list; merge=true updates existing items by id and appends new items (each new item needs its own id). Status is pending/in_progress/completed/cancelled (default pending); keep one in_progress, mark completed only after verification, and cancel failed items before adding revised ones. Item content over 4000 chars is rejected with an error instead of being truncated; lists over 256 items are truncated and reported in notice. Returns {todos, summary, notice?}; repairs are reported in notice. When todo_list has no visible result in the conversation, active items are re-injected as '[Current task list]'.",
            schema::<todo::TodoArgs>(),
        ),
        tool(
            "memory",
            "Save durable standing facts across sessions. Batch all changes for one target in one call via operations [{action, content?, old_text?}]; applied atomically with the char limit checked on the final result. target='user' = who the user is; target='memory' = environment facts, conventions and notes. Keep entries short and declarative; exact details belong in the memory bank via memory_manage, with a one-line pointer here for a linked convention. Skip trivia, progress and temporary state. Check the MEMORY/USER block before adding and patch an existing entry instead of duplicating; act immediately when the user asks to remember or forget a standing fact.",
            schema::<memory::MemoryArgs>(),
        ),
        tool(
            "memory_search",
            "Search the memory bank for stored exact details, decisions, commands, paths and error strings. Returns name, description, short snippet, final score, and per-lane signals keyword_rank/vector_rank/rerank_score (null when that lane did not contribute). Use before saving a detail to check for duplicates, or when the user references or the task needs previously saved exact specifics.",
            schema::<memory_bank::MemorySearchArgs>(),
        ),
        tool(
            "memory_view",
            "Load one memory-bank entry by name. Returns name, description, full content, created_at and updated_at. Use when a recalled snippet or search result is insufficient.",
            schema::<memory_bank::MemoryViewArgs>(),
        ),
        tool(
            "memory_list",
            "List memory-bank entries (name, description, bytes, updated_at). Use to see what is stored or resolve an ambiguous name.",
            schema::<memory_bank::MemoryListArgs>(),
        ),
        tool(
            "memory_manage",
            "Create, edit, patch, append or delete one memory-bank entry: the durable store for exact details too precise for core memory (paths, commands, IDs, dates, error strings, decisions). Use when the user or task produces reusable exact details; search first with memory_search and patch or append an existing entry instead of creating a duplicate. See the schema for per-action required fields and limits. Keep entries short and focused. Returns {success, action, name}.",
            schema::<memory_bank::MemoryManageArgs>(),
        ),
        tool(
            "skill_view",
            "Load a skill's SKILL.md or one linked file by name (category/name when ambiguous); file_path defaults to SKILL.md and must stay inside the skill directory (files >1 MiB are refused). Returns skill metadata, content, linked_files, linked_files_truncated, total_chars, offset, returned_chars, truncated and next_offset. Each call returns at most 100,000 chars (limit default/max 100,000); when truncated=true, call again with offset=next_offset.",
            schema::<skills::SkillViewArgs>(),
        ),
        tool(
            "skills_list",
            "List available skills usable in this session (name, description, category), optionally filtered by category prefix (e.g. devops matches devops and devops/ci). Use skill_view(name) to load full content and linked files.",
            schema::<skills::SkillsListArgs>(),
        ),
        tool(
            "skill_manage",
            "Create, update, patch or delete one skill per call: procedural memory for recurring tasks, plus support files. Actions: create, edit, patch, write_file, remove_file, delete; the schema lists required fields and limits. SKILL.md frontmatter must set name equal to the skill name and a non-empty description (hard cap 1024 chars; keep <=60). file_path must stay under references/, templates/, scripts/ or assets/, with no absolute paths or '..'. Write rules, not logs: rule + why, one lesson per rule, references named by topic. Returns {success, action, name, path}.",
            schema::<skills_manage::SkillManageArgs>(),
        ),
        tool(
            "delegate_task",
            "Spawn background subagents with their own conversation and toolset; only final summaries return. Use for independent parallel or output-heavy work, not single calls or tasks needing user input. Actions: spawn (default; needs tasks or goal), list (live children of this session), result (exactly one of delegation_id or subagent_id), steer (subagent_id + message), stop (subagent_id). A subagent cannot delegate further, and ids must belong to this session. Each spawned subagent's result is delivered automatically as its own notice as soon as it finishes, with batch progress (finished/total and remaining subagent ids); do not poll in a loop. Truncated child summaries, errors and missed steers spill full text to *_full_path (readable with read_file/search_files/terminal). Pass every path and constraint; verify external side effects yourself.",
            schema::<delegation::DelegateTaskArgs>(),
        ),
        tool(
            "cronjob_manage",
            "Manage scheduled jobs for the current channel. Use for work that must run later, repeatedly, on a schedule, or only when a script/URL monitor changes; do not schedule work you can complete now in this turn. Actions: create, list, update, pause, resume, remove, run, cancel, status, runs, incidents, notepad, doctor, tick; the schema lists required fields and limits. deliver/failure_deliver must be webui or telegram and match the caller channel. update keeps omitted fields unchanged. monitor (script path or http/https URL) and no_agent (requires script) are mutually exclusive. Job final responses are delivered automatically to the configured target.",
            schema::<cron::CronJobArgs>(),
        ),
    ];
    tools
}

fn tool(name: &str, description: &str, parameters: Value) -> ChatCompletionTool {
    ChatCompletionTool {
        r#type: ChatCompletionToolType::Function,
        function: ChatCompletionFunction {
            name: name.to_string(),
            description: Some(description.to_string()),
            parameters,
        },
    }
}

fn schema<T: schemars::JsonSchema>() -> Value {
    let mut value = serde_json::to_value(schemars::schema_for!(T)).unwrap_or(Value::Null);
    normalize_schema(&mut value);
    value
}

/// OpenAI-compatible tool schemas do not accept a JSON-Schema union type such
/// as `["boolean", "null"]`. Schemars emits that for every `Option<T>`; keep
/// the non-null type (the property is already optional) and drop null defaults.
fn normalize_schema(value: &mut Value) {
    match value {
        Value::Object(object) => {
            // Wire-format noise: every tool pays for `$schema` and generated
            // `title` keys, but neither affects validation or the model's
            // understanding of the parameters.
            object.remove("$schema");
            object.remove("title");
            if let Some(Value::Array(types)) = object.get_mut("type") {
                types.retain(|kind| kind.as_str() != Some("null"));
                match types.len() {
                    0 => {
                        object.remove("type");
                    }
                    1 => {
                        let only = types[0].clone();
                        object.insert("type".to_string(), only);
                    }
                    _ => {}
                }
            }
            if object.get("default").is_some_and(Value::is_null) {
                object.remove("default");
            }
            for child in object.values_mut() {
                normalize_schema(child);
            }
        }
        Value::Array(values) => {
            for child in values {
                normalize_schema(child);
            }
        }
        _ => {}
    }
}

pub async fn execute(runtime: &ToolRuntime, name: &str, args: Value) -> String {
    match name {
        "read_file" => fs::read_file(runtime, args).await,
        "view_image" => image::view_image(runtime, args).await,
        "write_file" => fs::write_file(runtime, args).await,
        "patch" => fs::patch(runtime, args).await,
        "list_files" => search::list_files(runtime, args).await,
        "search_files" => search::search_files(runtime, args).await,
        "session_search" => session::session_search(runtime, args).await,
        "session_delete" => session::session_delete(runtime, args).await,
        "terminal" => terminal(runtime, args).await,
        "process" => process_tool(runtime, args).await,
        "send_file" => send_file(runtime, args).await,
        "todo_list" => todo::todo_list(runtime, args).await,
        "memory" => memory::memory_tool(runtime, args).await,
        "memory_search" => memory_bank::memory_search(runtime, args).await,
        "memory_view" => memory_bank::memory_view(runtime, args).await,
        "memory_list" => memory_bank::memory_list(runtime, args).await,
        "memory_manage" => memory_bank::memory_manage(runtime, args).await,
        "skill_view" => skills::skill_view(runtime, args).await,
        "skills_list" => skills::skills_list(runtime, args).await,
        "skill_manage" => skills_manage::skill_manage(runtime, args).await,
        "cronjob_manage" => cron::cronjob_manage(runtime, args).await,
        "delegate_task" => delegation::delegate_task(runtime, args).await,
        "clarify" => clarify::clarify(runtime, args).await,
        _ => tool_error(format!("未知工具: {name}")),
    }
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct TerminalArgs {
    /// Shell command to run.
    pub command: String,
    /// Run without waiting; returns a process id (manage with process).
    #[serde(default)]
    pub background: Option<bool>,
    /// Max seconds for this command (default 180, clamped 1-3600). A long command blocks the turn.
    #[serde(default)]
    pub timeout: Option<u64>,
    /// Absolute or workspace-relative working directory for this command only (must exist and be a directory); cwd/env changes are not persisted.
    #[serde(default)]
    pub workdir: Option<String>,
    /// Background only: send a completion notice when the process exits (default true; suppressed for subagent turns).
    #[serde(default)]
    pub notify: Option<bool>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ProcessArgs {
    /// One of: list, poll, log, wait, kill, write, submit, close.
    pub action: String,
    /// Process id; required for all actions except list.
    #[serde(default)]
    pub id: Option<String>,
    /// Stdin text for write (raw) or submit (raw + newline); required for write/submit.
    #[serde(default)]
    pub data: Option<String>,
    /// Max seconds for wait (default 30).
    #[serde(default)]
    pub timeout: Option<u64>,
    /// log: 0-based line offset to skip (default 0).
    #[serde(default)]
    pub offset: Option<usize>,
    /// log: max lines to return (default 200, max 5000).
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SendFileArgs {
    /// Path to the file, absolute or workspace-relative; must be an existing
    /// regular file (Telegram max 50 MiB).
    pub path: String,
}

/// Background completion notices only make sense for a session the user can
/// read: a subagent closes at its turn boundary and cannot consume one.
fn background_notify(is_subagent: bool, requested: bool) -> bool {
    requested && !is_subagent
}

async fn terminal(runtime: &ToolRuntime, args: Value) -> String {
    if runtime.cancel.is_cancelled() {
        return tool_error("命令已中断");
    }
    let args = match parse_args::<TerminalArgs>(args) {
        Ok(args) => args,
        Err(err) => return tool_error(err),
    };
    let command = match runtime.origin.as_ref().map(ChannelRoute::shell_origin) {
        Some(origin) => shell_origin_prefix(&origin) + &args.command,
        None => args.command,
    };
    let timeout = Duration::from_secs(args.timeout.unwrap_or(180).clamp(1, 3600));
    let workdir = args
        .workdir
        .as_deref()
        .map(|path| fs::resolve_path(&runtime.workspace, path));
    if let Some(dir) = &workdir
        && !dir.is_dir()
    {
        return tool_error(format!("workdir 不存在或不是目录: {}", dir.display()));
    }

    if args.background.unwrap_or(false) {
        let (cwd, env, script_dir) = {
            let shell = runtime.session.shell.lock().await;
            (shell.cwd(), shell.env_snapshot(), shell.state_dir())
        };
        if runtime.cancel.is_cancelled() {
            return tool_error("命令已中断");
        }
        let requested_notify = args.notify.unwrap_or(true);
        let notify = background_notify(runtime.session.is_subagent(), requested_notify);
        let info = match runtime
            .processes
            .start(
                ProcessRequest {
                    command,
                    cwd: workdir.unwrap_or(cwd),
                    env,
                    script_dir,
                    notify,
                },
                runtime.session.clone(),
                runtime.store.clone(),
                runtime.origin.clone(),
            )
            .await
        {
            Ok(info) => info,
            Err(err) => return tool_error(format!("{err:#}")),
        };
        let mut value = json!({"process": info});
        if runtime.session.is_subagent() && requested_notify {
            value["note"] = json!(
                "子代理的后台进程不会发送完成通知；请在结束前用 process 的 action=\"wait\" 收结果，或用 action=\"kill\" 停掉。只有 terminal background=true 启动的进程会被 daemon 在回合结束时清理。"
            );
        }
        return value.to_string();
    }

    let mut shell = runtime.session.shell.lock().await;
    match shell
        .run_in(
            &command,
            workdir.as_deref(),
            &runtime.cancel,
            timeout,
            workdir.is_none(),
        )
        .await
    {
        Ok(output) => json!({
            "exit_code": output.exit_code,
            "output": output.output,
            "truncated": output.truncated,
            "full_output_path": output.full_output_path,
            "total_chars": output.total_chars,
        })
        .to_string(),
        Err(err) => tool_error(format!("{err:#}")),
    }
}

async fn process_tool(runtime: &ToolRuntime, args: Value) -> String {
    let args = match parse_args::<ProcessArgs>(args) {
        Ok(args) => args,
        Err(err) => return tool_error(err),
    };
    let session_id = &runtime.session.id;
    match args.action.as_str() {
        "list" => {
            match serde_json::to_string(&runtime.processes.list_for_session(session_id).await) {
                Ok(text) => text,
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        "poll" => {
            let Some(id) = args.id else {
                return tool_error("poll 需要 id");
            };
            match runtime.processes.poll_for_session(session_id, &id).await {
                Ok(output) => serde_json::to_string(&output)
                    .unwrap_or_else(|err| tool_error(format!("{err:#}"))),
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        "log" => {
            let Some(id) = args.id else {
                return tool_error("log 需要 id");
            };
            match runtime
                .processes
                .log_for_session(session_id, &id, args.offset, args.limit)
                .await
            {
                Ok(output) => serde_json::to_string(&output)
                    .unwrap_or_else(|err| tool_error(format!("{err:#}"))),
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        "wait" => {
            let Some(id) = args.id else {
                return tool_error("wait 需要 id");
            };
            let timeout = Duration::from_secs(args.timeout.unwrap_or(30));
            match runtime
                .processes
                .wait_for_session(session_id, &id, timeout, &runtime.cancel)
                .await
            {
                Ok((output, timed_out)) => {
                    json!({"timed_out": timed_out, "process": output}).to_string()
                }
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        "kill" => {
            let Some(id) = args.id else {
                return tool_error("kill 需要 id");
            };
            match runtime.processes.kill_for_session(session_id, &id).await {
                Ok(info) => json!({"process": info}).to_string(),
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        "write" | "submit" => {
            let Some(id) = args.id else {
                return tool_error(format!("{} 需要 id", args.action));
            };
            let Some(data) = args.data else {
                return tool_error("write/submit 需要 data");
            };
            match runtime
                .processes
                .write_for_session(session_id, &id, &data, args.action == "submit")
                .await
            {
                Ok(()) => json!({"ok": true}).to_string(),
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        "close" => {
            let Some(id) = args.id else {
                return tool_error("close 需要 id");
            };
            match runtime.processes.close_for_session(session_id, &id).await {
                Ok(()) => json!({"ok": true}).to_string(),
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        other => tool_error(format!("未知 process action: {other}")),
    }
}

async fn send_file(runtime: &ToolRuntime, args: Value) -> String {
    let args = match parse_args::<SendFileArgs>(args) {
        Ok(args) => args,
        Err(err) => return tool_error(err),
    };
    let path = PathBuf::from(&args.path);
    let path = if path.is_absolute() {
        path
    } else {
        runtime.workspace.join(path)
    };
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    match runtime.origin.as_ref() {
        Some(ChannelRoute::WebUi { .. }) => {
            let paths = runtime.paths.clone();
            let session_id = runtime.session.id.clone();
            let file_path = path.clone();
            let stored = tokio::select! {
                _ = runtime.cancel.cancelled() => return tool_error("已中断"),
                result = tokio::task::spawn_blocking(move || {
                    crate::attachments::store_sent_file(&paths, &session_id, &file_path)
                }) => match result {
                    Ok(Ok(file)) => file,
                    Ok(Err(err)) => return tool_error(format!("{err:#}")),
                    Err(err) => return tool_error(format!("保存发送文件失败: {err}")),
                },
            };
            runtime.queue_sent_file(stored.clone());
            tool_ok(json!({
                "ok": true,
                "sent": true,
                "name": stored.name,
                "size": stored.size,
                "mime": stored.mime,
            }))
        }
        Some(ChannelRoute::Telegram { chat_id }) => {
            let Some(sender) = runtime.file_sender.as_ref() else {
                return tool_error("当前入口不支持发送文件");
            };
            let chat_id = *chat_id;
            tokio::select! {
                _ = runtime.cancel.cancelled() => tool_error("已中断"),
                result = sender(chat_id, path) => match result {
                    Ok(message) => message,
                    Err(err) => tool_error(format!("{err:#}")),
                },
            }
        }
        Some(ChannelRoute::Local) | None => tool_error("当前入口不支持发送文件"),
    }
}

pub fn tool_error(message: impl Into<String>) -> String {
    json!({ "error": message.into() }).to_string()
}

pub fn tool_ok(value: Value) -> String {
    value.to_string()
}

pub fn parse_args<T: serde::de::DeserializeOwned>(args: Value) -> std::result::Result<T, String> {
    serde_json::from_value(args).map_err(|err| format!("参数解析失败: {err}"))
}

pub fn result_json(result: Result<Value>) -> String {
    match result {
        Ok(value) => tool_ok(value),
        Err(err) => tool_error(format!("{err:#}")),
    }
}

fn shell_origin_prefix(origin: &str) -> String {
    if cfg!(windows) {
        format!("$env:PISH_ORIGIN = '{}';\n", origin.replace('\'', "''"))
    } else {
        format!("export PISH_ORIGIN='{}';\n", origin.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod schema_tests {
    use super::*;

    fn assert_no_null_union(value: &Value) {
        match value {
            Value::Object(object) => {
                if let Some(Value::Array(types)) = object.get("type") {
                    assert!(
                        !types.iter().any(|kind| kind.as_str() == Some("null")),
                        "null type union: {value}"
                    );
                }
                for child in object.values() {
                    assert_no_null_union(child);
                }
            }
            Value::Array(values) => {
                for child in values {
                    assert_no_null_union(child);
                }
            }
            _ => {}
        }
    }

    fn tool_names(tools: &[ChatCompletionTool]) -> Vec<String> {
        tools
            .iter()
            .map(|tool| tool.function.name.clone())
            .collect()
    }

    #[test]
    fn toolset_selection_filters_definitions() {
        let file = vec!["file".to_string()];
        let file_tools = definitions_for(Some(&file), &[]).unwrap();
        let names = tool_names(&file_tools);
        assert!(names.iter().any(|name| name == "read_file"), "{names:?}");
        assert!(!names.iter().any(|name| name == "terminal"), "{names:?}");
        assert!(
            !names.iter().any(|name| name == "cronjob_manage"),
            "{names:?}"
        );

        assert!(
            definitions_for(Some(&[]), &[]).unwrap().is_empty(),
            "explicit empty toolset list exposes no tools"
        );

        let all = definitions_for(None, &[]).unwrap();
        assert!(all.len() > file_tools.len());
        assert!(tool_names(&all).iter().any(|name| name == "cronjob_manage"));
        assert!(tool_names(&all).iter().any(|name| name == "delegate_task"));

        let excluded = definitions_for(None, &["terminal", "cronjob_manage"]).unwrap();
        let names = tool_names(&excluded);
        assert!(!names.iter().any(|name| name == "terminal"), "{names:?}");
        assert!(
            !names.iter().any(|name| name == "cronjob_manage"),
            "{names:?}"
        );
        assert!(names.iter().any(|name| name == "read_file"), "{names:?}");
    }

    #[test]
    fn tool_descriptions_match_pish_surface() {
        let all = definitions_for(None, &[]).unwrap();
        let description = |name: &str| {
            all.iter()
                .find(|tool| tool.function.name == name)
                .and_then(|tool| tool.function.description.as_deref())
                .unwrap_or_else(|| panic!("{name} missing"))
        };

        let skill_manage = description("skill_manage");
        for absent in ["operations apply atomically", "format conventions"] {
            assert!(
                !skill_manage.contains(absent),
                "{absent} claims a mechanism pish lacks: {skill_manage}"
            );
        }
        assert!(skill_manage.contains("1024"), "{skill_manage}");

        for name in ["list_files", "search_files"] {
            let listing = description(name);
            assert!(
                listing.contains("total_count_is_lower_bound"),
                "{name} must explain the lower-bound flag: {listing}"
            );
        }
        let memory_search = description("memory_search");
        assert!(memory_search.contains("keyword_rank"), "{memory_search}");
        assert!(memory_search.contains("rerank_score"), "{memory_search}");
        assert!(
            !memory_search.contains("semantic embedding + keyword hybrid"),
            "{memory_search}"
        );
        for absent in ["SQLite", "embedding"] {
            assert!(
                !memory_search.contains(absent),
                "{absent} in: {memory_search}"
            );
        }
        let memory_manage = description("memory_manage");
        assert!(
            !memory_manage.contains("by semantic search"),
            "{memory_manage}"
        );
        for absent in ["SQLite", "recalled automatically"] {
            assert!(
                !memory_manage.contains(absent),
                "{absent} in: {memory_manage}"
            );
        }

        let terminal = description("terminal");
        assert!(terminal.contains("workdir"), "{terminal}");
        assert!(
            terminal.contains("disables cwd/env persistence"),
            "{terminal}"
        );
        let view_image = description("view_image");
        assert!(!view_image.contains("vision_model"), "{view_image}");
        assert!(!view_image.contains("10 MiB"), "{view_image}");

        let clarify = description("clarify");
        assert!(
            !clarify.contains("appends an 'Other' free-text row"),
            "{clarify}"
        );
        assert!(clarify.contains("Telegram"), "{clarify}");
        assert!(clarify.contains("timed_out"), "{clarify}");

        let todo = description("todo_list");
        for absent in ["item1", "dangling parent"] {
            assert!(!todo.contains(absent), "{absent} in: {todo}");
        }
        assert!(todo.contains("needs its own id"), "{todo}");
        assert!(todo.contains("[Current task list]"), "{todo}");
        assert!(todo.contains("rejected"), "{todo}");

        let read_file = description("read_file");
        assert!(read_file.contains("next_offset"), "{read_file}");
        assert!(read_file.contains("terminal"), "{read_file}");
        let list_files = description("list_files");
        assert!(list_files.contains("offset"), "{list_files}");
        assert!(list_files.contains("next_offset"), "{list_files}");
        let search_files = description("search_files");
        assert!(search_files.contains("clipped_lines"), "{search_files}");
        assert!(search_files.contains("hint"), "{search_files}");
        let session_search = description("session_search");
        for field in [
            "message_id",
            "content_offset",
            "content_next_offset",
            "tool_calls_offset",
        ] {
            assert!(
                session_search.contains(field),
                "{field} missing: {session_search}"
            );
        }
        let process = description("process");
        assert!(process.contains("full_output_path"), "{process}");
        let skill_view = description("skill_view");
        assert!(
            skill_view.contains("linked_files_truncated"),
            "{skill_view}"
        );
    }

    #[test]
    fn tool_schemas_do_not_expose_null_union_types() {
        let terminal = schema::<TerminalArgs>();
        assert_eq!(terminal["properties"]["background"]["type"], "boolean");
        assert!(terminal.get("$schema").is_none(), "{terminal}");
        assert!(terminal.get("title").is_none(), "{terminal}");
        assert!(
            terminal["properties"]["background"]
                .get("default")
                .is_none()
        );
        assert_no_null_union(&terminal);

        let cron = schema::<cron::CronJobArgs>();
        assert_eq!(cron["properties"]["action"]["type"], "string");
        assert_no_null_union(&cron);
    }

    #[test]
    fn subagents_never_request_background_notices() {
        assert!(background_notify(false, true));
        assert!(!background_notify(true, true));
        assert!(!background_notify(true, false));
        assert!(!background_notify(false, false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_budget_covers_tool_owned_timeouts() {
        assert_eq!(
            timeout_budget(
                "terminal",
                &json!({"timeout": 3600}),
                Duration::from_secs(300)
            ),
            Duration::from_secs(3630)
        );
        assert_eq!(
            timeout_budget(
                "terminal",
                &json!({"command": "ls"}),
                Duration::from_secs(300)
            ),
            Duration::from_secs(210)
        );
        assert_eq!(
            timeout_budget(
                "process",
                &json!({"action": "wait", "timeout": 300}),
                Duration::from_secs(300)
            ),
            Duration::from_secs(315)
        );
        assert_eq!(
            timeout_budget(
                "process",
                &json!({"action": "wait"}),
                Duration::from_secs(300)
            ),
            Duration::from_secs(45)
        );
        assert_eq!(
            timeout_budget(
                "process",
                &json!({"action": "poll"}),
                Duration::from_secs(300)
            ),
            Duration::from_secs(120)
        );
        assert_eq!(
            timeout_budget(
                "send_file",
                &json!({"path": "a.bin"}),
                Duration::from_secs(300)
            ),
            Duration::from_secs(300)
        );
        assert_eq!(
            timeout_budget(
                "read_file",
                &json!({"path": "a.txt"}),
                Duration::from_secs(300)
            ),
            Duration::from_secs(120)
        );
        assert_eq!(
            timeout_budget("clarify", &json!({}), Duration::from_secs(300)),
            Duration::from_secs(330)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn send_file_routes_by_typed_origin() {
        use crate::channel::ChannelRoute;

        let server = crate::turn_loop::test_support::spawn(Vec::new()).await;
        let harness = crate::turn_loop::test_support::harness(server.port, |_| {}).await;
        let source = harness.dir.join("ws").join("report.txt");
        std::fs::write(&source, "测试文件报告内容").unwrap();

        let mut runtime = harness.runtime();
        runtime.origin = Some(ChannelRoute::WebUi {
            session_id: runtime.session.id.clone(),
        });
        let response = send_file(&runtime, json!({"path": "report.txt"})).await;
        let value: Value = serde_json::from_str(&response).unwrap();
        assert_eq!(value["ok"], true, "{response}");
        let pending = runtime.take_pending_files();
        assert_eq!(pending.len(), 1, "{pending:?}");
        assert_eq!(pending[0].name, "report.txt");
        let (stored, data) = crate::attachments::load_upload(
            &harness.state.paths,
            &runtime.session.id,
            &pending[0].id,
        )
        .unwrap();
        assert_eq!(stored.name, "report.txt");
        assert_eq!(data, "测试文件报告内容".as_bytes());

        let sent = Arc::new(Mutex::new(Vec::<(i64, PathBuf)>::new()));
        let sent_by_sender = sent.clone();
        runtime.origin = Some(ChannelRoute::Telegram { chat_id: 42 });
        runtime.file_sender = Some(Arc::new(move |chat_id, path| {
            sent_by_sender
                .lock()
                .expect("lock poisoned")
                .push((chat_id, path));
            Box::pin(async { Ok("已发送".to_string()) })
        }));
        let response = send_file(&runtime, json!({"path": "report.txt"})).await;
        assert_eq!(response, "已发送");
        let recorded = sent.lock().expect("lock poisoned").clone();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, 42);
        assert_eq!(recorded[0].1, std::fs::canonicalize(&source).unwrap());
        assert!(runtime.take_pending_files().is_empty());

        // Telegram without a sender and non-WebUI/Telegram routes fail explicitly.
        runtime.file_sender = None;
        let response = send_file(&runtime, json!({"path": "report.txt"})).await;
        assert!(response.contains("当前入口不支持发送文件"), "{response}");
        runtime.origin = Some(ChannelRoute::Local);
        let response = send_file(&runtime, json!({"path": "report.txt"})).await;
        assert!(response.contains("当前入口不支持发送文件"), "{response}");
        runtime.origin = None;
        let response = send_file(&runtime, json!({"path": "report.txt"})).await;
        assert!(response.contains("当前入口不支持发送文件"), "{response}");
        harness.cleanup();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn subagent_background_terminal_returns_the_suppression_note() {
        let server = crate::turn_loop::test_support::spawn(Vec::new()).await;
        let harness = crate::turn_loop::test_support::harness(server.port, |_| {}).await;
        let child = harness
            .state
            .sessions
            .create_kind("m", "system".to_string(), "subagent")
            .await
            .unwrap();
        let mut runtime = harness.runtime();
        runtime.session = child;
        let cmd = if cfg!(windows) {
            "Start-Sleep -Seconds 30"
        } else {
            "sleep 30"
        };
        let response = terminal(&runtime, json!({"command": cmd, "background": true})).await;
        let value: Value = serde_json::from_str(&response).unwrap();
        let note = value["note"].as_str().unwrap();
        assert!(note.contains("action=\"wait\""), "{note}");
        let id = value["process"]["id"].as_str().unwrap();
        runtime.processes.kill(id).await.unwrap();
        harness.cleanup();
    }
}
