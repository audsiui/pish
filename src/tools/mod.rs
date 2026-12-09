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
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

use crate::attachments::StoredImage;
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
pub mod search;
pub mod session;
pub mod skills;
pub mod skills_manage;
pub mod todo;
pub mod toolsets;

pub type FileFuture = Pin<Box<dyn Future<Output = Result<String>> + Send>>;
pub type FileSender = Arc<dyn Fn(String, PathBuf) -> FileFuture + Send + Sync>;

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
    pub origin: Option<String>,
    pub cancel: CancellationToken,
    pub processes: ProcessRegistry,
    pub file_sender: Option<FileSender>,
    pub cron: Arc<CronService>,
    /// Vision model for `view_image`; `None` attaches the image to the main
    /// conversation instead.
    pub vision: Option<Arc<Provider>>,
    pub pending_images: Mutex<Vec<StoredImage>>,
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

/// The tool surface for one request: names for validation plus each tool's
/// parameter schema for argument coercion. Built once per distinct tool
/// surface alongside its `ToolPayload`.
#[derive(Debug, Default)]
pub(crate) struct ToolCatalog {
    names: HashSet<String>,
    schemas: HashMap<String, Value>,
}

impl ToolCatalog {
    pub(crate) fn from_definitions(definitions: &[ChatCompletionTool]) -> Self {
        let mut names = HashSet::with_capacity(definitions.len());
        let mut schemas = HashMap::with_capacity(definitions.len());
        for tool in definitions {
            let name = tool.function.name.clone();
            names.insert(name.clone());
            schemas.insert(name, tool.function.parameters.clone());
        }
        Self { names, schemas }
    }

    pub(crate) fn contains(&self, name: &str) -> bool {
        self.names.contains(name)
    }

    pub(crate) fn schema(&self, name: &str) -> Option<&Value> {
        self.schemas.get(name)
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
        }
    }

    #[cfg(test)]
    pub(crate) fn with_schema(mut self, name: &str, schema: Value) -> Self {
        self.schemas.insert(name.to_string(), schema);
        self
    }
}

fn all_definitions() -> Vec<ChatCompletionTool> {
    let tools = vec![
        tool(
            "read_file",
            "Read a text file. Returns line-numbered content and full_read (true when you saw the whole file). Use offset/limit for large files; output is capped at 100,000 characters. Only a full read lets write_file overwrite the file later.",
            schema::<fs::ReadFileArgs>(),
        ),
        tool(
            "view_image",
            "Load a local image (png/jpg/webp/gif). With vision_model configured the image is described out-of-band; otherwise it is attached to the conversation so the current model can see it. Use on a local image path, for example a screenshot you produced with terminal.",
            schema::<image::ViewImageArgs>(),
        ),
        tool(
            "write_file",
            "Write a text file, creating parent directories as needed. For an existing file, fully read it first (read_file with offset=1 through the end); the write is refused if the file was never fully read, was only partially read or patched, or changed on disk since. JSON/YAML syntax errors are reported after writing; the write is not reverted.",
            schema::<fs::WriteFileArgs>(),
        ),
        tool(
            "patch",
            "Replace an exact string in a file. Fails if the old string is missing or ambiguous unless replace_all is true.",
            schema::<fs::PatchArgs>(),
        ),
        tool(
            "list_files",
            "List files under a directory, respecting .gitignore and hidden-file rules. Optional glob filters paths; order=modified sorts newest-first (full scan). Returns files plus total_count/truncated coverage.",
            schema::<search::ListFilesArgs>(),
        ),
        tool(
            "search_files",
            "Search file contents with a regular expression, respecting .gitignore and hidden-file rules. output_mode=content returns path:line:match rows plus path-line-text context rows when context>0; output_mode=count returns per-file hit counts. Use list_files to find files by name. Returns total_count/truncated coverage.",
            schema::<search::SearchFilesArgs>(),
        ),
        tool(
            "session_search",
            "Search or read past pish conversations (FTS5). Queries are keywords, \"quoted phrases\", uppercase AND/OR/NOT and prefix*; when two or more plain terms miss, hits widen to any term. Modes: query to search (each hit carries its before/after neighbour); session_id + around_message_id to read the conversation around a hit; session_id + before_seq to page further back; session_id alone for the latest messages; no arguments for recent sessions. Use for questions about past conversations; results are DB messages, no LLM.",
            schema::<session::SessionSearchArgs>(),
        ),
        tool(
            "session_delete",
            "Delete a past pish conversation by exact session id. Removes its transcript, attachments and chat routes; this cannot be undone. Find the id with session_search. Refuses a session with a running turn or live subagents.",
            schema::<session::SessionDeleteArgs>(),
        ),
        tool(
            "terminal",
            "Run a shell command. Windows uses PowerShell (pwsh 7 preferred, Windows PowerShell 5.1 fallback); Linux uses bash. cwd and env persist between calls. timeout bounds this command in seconds; workdir runs in that directory for this call only without changing session state; background=true starts a managed process and notify controls its completion notice.",
            schema::<TerminalArgs>(),
        ),
        tool(
            "process",
            "Manage background processes started with terminal background=true. Actions: list, poll (status + new output), log (paged output), wait (block until exit/timeout), kill, write (raw stdin), submit (stdin + newline), close (EOF stdin).",
            schema::<ProcessArgs>(),
        ),
        tool(
            "send_file",
            "Send a file to the current Telegram chat. Only available when the turn came from Telegram.",
            schema::<SendFileArgs>(),
        ),
        tool(
            "clarify",
            "Ask the user 1-5 structured questions when a decision is needed and tools cannot resolve it. Per question: structured choices or open-ended text; set multi_select for multiple picks, and do not ask what a tool can find. Telegram adds an 'Other' free-text button; the CLI accepts a numbered choice, an exact option, or skip. Result: {responses: [{question, choices_offered, status: answered|skipped|unanswered, user_response}], outcome: submitted|timed_out|cancelled|unavailable}. Requires a live chat/CLI; do not use it for background or cron work.",
            schema::<clarify::ClarifyArgs>(),
        ),
        tool(
            "todo_list",
            "Track a task list for multi-step work (3+ steps), or when the user provides multiple tasks. For 'all N items' tasks, enumerate every instance as its own item. Call with no parameters to read the current list. Pass 'todos' with merge=false (default) to replace the whole list, or merge=true to update the items you pass by id and append new ones (each appended item needs its own id). List order is priority; keep only one item in_progress. Mark an item completed only after the work is verified done, never based on intent; if something fails, cancel it and add a revised item. When the list is no longer in the conversation (for example after compaction) it is re-injected under a '[Current task list]' line. Always returns the full list with a per-status summary. Content is capped at 4000 characters and the list at 256 items.",
            schema::<todo::TodoArgs>(),
        ),
        tool(
            "memory",
            "Save durable facts to persistent memory that survive across sessions. Make ALL changes to one target in ONE call via an 'operations' array (each item: {action, content?, old_text?}). The batch applies atomically and the char limit is checked only on the FINAL result. TARGETS: 'user' = who the user is; 'memory' = your notes. SKIP trivial/obvious info, task progress, completed-work logs, temporary TODO state.",
            schema::<memory::MemoryArgs>(),
        ),
        tool(
            "skill_view",
            "Load a skill's SKILL.md, or one of its linked references, templates or scripts. The first call returns SKILL.md plus a linked_files dict; call again with file_path to read one.",
            schema::<skills::SkillViewArgs>(),
        ),
        tool(
            "skills_list",
            "List available skills (name + description, optionally filtered by category). Use skill_view(name) to load full content.",
            schema::<skills::SkillsListArgs>(),
        ),
        tool(
            "skill_manage",
            "Create, update or delete one skill per call: your procedural memory for recurring tasks. Ops: create (full SKILL.md), patch (targeted old_string/new_string fix - preferred), edit (full SKILL.md rewrite), write_file/remove_file (supporting files under references/, templates/, scripts/, assets/), delete. Description: one sentence under 60 characters - that is what the skills index shows by default; the hard cap is 1024. Write lessons, not logs: imperative rule + why, no PR numbers/dates/incident narration, one rule per lesson, references/ named by topic (extend before adding).",
            schema::<skills_manage::SkillManageArgs>(),
        ),
        tool(
            "delegate_task",
            "Spawn background subagents. Each gets its own conversation, terminal session, and toolset; only its final summary returns. Use for independent parallel work or work that would flood this conversation with intermediate output. Do NOT use for a single tool call, mechanical multi-step work, or tasks needing user interaction: children cannot ask questions. Results arrive as a new message after you end your turn; do not poll. Pass every needed file path, error, and constraint in context. Child summaries are self-reports; verify external side effects yourself.",
            schema::<delegation::DelegateTaskArgs>(),
        ),
        tool(
            "cronjob_manage",
            "Manage scheduled cron jobs. Actions: create, list, update, pause, resume, remove, run, cancel, status (scheduler health), runs (run history), incidents (list or ack via incident_id), notepad (per-job persistent notes), doctor (job config sanity check), tick (run the scheduler once now). Jobs run in this same daemon on their own schedule and their final response is delivered automatically; never use this to schedule one-off work you could do now.",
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
    /// Run without waiting; returns a process id.
    #[serde(default)]
    pub background: Option<bool>,
    /// Max seconds for this command (default 180, max 3600). A long command blocks the turn.
    #[serde(default)]
    pub timeout: Option<u64>,
    /// Absolute or workspace-relative working directory for this command only; cwd/env changes are not persisted.
    #[serde(default)]
    pub workdir: Option<String>,
    /// Background only: send a completion notice (default true).
    #[serde(default)]
    pub notify: Option<bool>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ProcessArgs {
    /// One of: list, poll, log, wait, kill, write, submit, close.
    pub action: String,
    /// Process id for all actions except list.
    #[serde(default)]
    pub id: Option<String>,
    /// Stdin text for write/submit.
    #[serde(default)]
    pub data: Option<String>,
    /// Max seconds for wait (default 30).
    #[serde(default)]
    pub timeout: Option<u64>,
    /// Log line offset (default 0).
    #[serde(default)]
    pub offset: Option<usize>,
    /// Max log lines (default 200).
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SendFileArgs {
    /// Path to the file, absolute or relative to the workspace.
    pub path: String,
}

async fn terminal(runtime: &ToolRuntime, args: Value) -> String {
    if runtime.cancel.is_cancelled() {
        return tool_error("命令已中断");
    }
    let args = match parse_args::<TerminalArgs>(args) {
        Ok(args) => args,
        Err(err) => return tool_error(err),
    };
    let command = match runtime.origin.as_deref() {
        Some(origin) if !origin.is_empty() => shell_origin_prefix(origin) + &args.command,
        _ => args.command,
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
        return match runtime
            .processes
            .start(
                ProcessRequest {
                    command,
                    cwd: workdir.unwrap_or(cwd),
                    env,
                    script_dir,
                    notify: args.notify.unwrap_or(true),
                },
                runtime.session.clone(),
                runtime.store.clone(),
                runtime.origin.clone(),
            )
            .await
        {
            Ok(info) => json!({"process": info}).to_string(),
            Err(err) => tool_error(format!("{err:#}")),
        };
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
    match args.action.as_str() {
        "list" => match serde_json::to_string(&runtime.processes.list().await) {
            Ok(text) => text,
            Err(err) => tool_error(format!("{err:#}")),
        },
        "poll" => {
            let Some(id) = args.id else {
                return tool_error("poll 需要 id");
            };
            match runtime.processes.poll(&id).await {
                Ok(output) => serde_json::to_string(&output)
                    .unwrap_or_else(|err| tool_error(format!("{err:#}"))),
                Err(err) => tool_error(format!("{err:#}")),
            }
        }
        "log" => {
            let Some(id) = args.id else {
                return tool_error("log 需要 id");
            };
            match runtime.processes.log(&id, args.offset, args.limit).await {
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
            match runtime.processes.wait(&id, timeout, &runtime.cancel).await {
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
            match runtime.processes.kill(&id).await {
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
                .write(&id, &data, args.action == "submit")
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
            match runtime.processes.close(&id).await {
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
    let Some(sender) = runtime.file_sender.as_ref() else {
        return tool_error("当前入口不支持发送文件（仅 Telegram）");
    };
    let Some(origin) = runtime.origin.clone() else {
        return tool_error("当前入口不支持发送文件（仅 Telegram）");
    };
    let path = PathBuf::from(&args.path);
    let path = if path.is_absolute() {
        path
    } else {
        runtime.workspace.join(path)
    };
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    tokio::select! {
        _ = runtime.cancel.cancelled() => tool_error("已中断"),
        result = sender(origin, path) => match result {
            Ok(message) => message,
            Err(err) => tool_error(format!("{err:#}")),
        },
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
        assert!(names.contains(&"read_file".to_string()), "{names:?}");
        assert!(!names.contains(&"terminal".to_string()), "{names:?}");
        assert!(!names.contains(&"cronjob_manage".to_string()), "{names:?}");

        assert!(
            definitions_for(Some(&[]), &[]).unwrap().is_empty(),
            "explicit empty toolset list exposes no tools"
        );

        let all = definitions_for(None, &[]).unwrap();
        assert!(all.len() > file_tools.len());
        assert!(tool_names(&all).contains(&"cronjob_manage".to_string()));
        assert!(tool_names(&all).contains(&"delegate_task".to_string()));

        let excluded = definitions_for(None, &["terminal", "cronjob_manage"]).unwrap();
        let names = tool_names(&excluded);
        assert!(!names.contains(&"terminal".to_string()), "{names:?}");
        assert!(!names.contains(&"cronjob_manage".to_string()), "{names:?}");
        assert!(names.contains(&"read_file".to_string()), "{names:?}");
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

        let clarify = description("clarify");
        assert!(
            !clarify.contains("appends an 'Other' free-text row"),
            "{clarify}"
        );
        assert!(clarify.contains("Telegram"), "{clarify}");

        let todo = description("todo_list");
        for absent in ["item1", "dangling parent"] {
            assert!(!todo.contains(absent), "{absent} in: {todo}");
        }
        assert!(todo.contains("needs its own id"), "{todo}");
    }

    #[test]
    fn tool_schemas_do_not_expose_null_union_types() {
        let terminal = schema::<TerminalArgs>();
        assert_eq!(terminal["properties"]["background"]["type"], "boolean");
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
}
