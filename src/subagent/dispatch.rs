use std::sync::Arc;
use std::time::Instant;

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::channel::ChannelRoute;
use crate::prompt::build_subagent_system_prompt;
use crate::session::Session;
use crate::tools::{ToolRuntime, tool_error};
use crate::turn_loop::TurnOptions;

use super::delivery::{UNTRUSTED_RESULT_NOTE, untrusted_block};
use super::registry::RunningSubagent;
use super::result::{apply_summary_budget, cap_text};
use super::run::{RunSeed, supervise};
use super::{BLOCKED_TOOLS, DelegationArgs, DelegationTask, SubagentResult};

const MAX_GOAL_CHARS: usize = 16_000;
const MAX_CONTEXT_CHARS: usize = 32_000;
const MAX_RESULT_GOAL_CHARS: usize = 512;

/// The `delegate_task` handler: dispatch, list, steer and stop.
pub(crate) async fn delegate(runtime: &ToolRuntime, args: Value) -> String {
    let args = match serde_json::from_value::<DelegationArgs>(args) {
        Ok(args) => args,
        Err(err) => return tool_error(format!("参数解析失败: {err}")),
    };
    let action = args
        .action
        .as_deref()
        .map(str::trim)
        .filter(|action| !action.is_empty())
        .unwrap_or("spawn")
        .to_ascii_lowercase();
    let state = runtime.state.clone();
    let parent = runtime.session.clone();
    match action.as_str() {
        "list" => {
            let subagents = state.subagents.list(&parent.id);
            json!({
                "subagents": subagents,
                "count": subagents.len(),
                "context_window": state.config.context_window,
            })
            .to_string()
        }
        "steer" => {
            let Some(subagent_id) = args.subagent_id.as_deref() else {
                return tool_error("steer 需要 subagent_id");
            };
            let Some(message) = args
                .message
                .as_deref()
                .filter(|text| !text.trim().is_empty())
            else {
                return tool_error("steer 需要 message");
            };
            match state
                .subagents
                .steer(&parent.id, subagent_id, message)
                .await
            {
                Ok(()) => json!({"status": "queued", "subagent_id": subagent_id}).to_string(),
                Err(err) => tool_error(err),
            }
        }
        "stop" => {
            let Some(subagent_id) = args.subagent_id.as_deref() else {
                return tool_error("stop 需要 subagent_id");
            };
            match state.subagents.stop(&parent.id, subagent_id).await {
                Ok(()) => {
                    json!({"status": "interrupt_requested", "subagent_id": subagent_id}).to_string()
                }
                Err(err) => tool_error(err),
            }
        }
        "spawn" => spawn(runtime, args).await,
        "result" => read_result(runtime, args).await,
        other => tool_error(format!(
            "未知 action: {other}；可用 action: spawn, list, result, steer, stop"
        )),
    }
}

/// `action=result`: read persisted results and live progress without touching
/// the ledger, so the completion notice still arrives exactly once.
async fn read_result(runtime: &ToolRuntime, args: DelegationArgs) -> String {
    let state = runtime.state.clone();
    let parent = runtime.session.clone();
    let delegation_id = args
        .delegation_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let subagent_id = args
        .subagent_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let store = state.sessions.store();
    let (delegation, runs) = match (delegation_id, subagent_id) {
        (Some(_), Some(_)) => {
            return tool_error("result 一次只能查 delegation_id 或 subagent_id 之一");
        }
        (None, None) => return tool_error("result 需要 delegation_id 或 subagent_id"),
        (Some(id), None) => {
            let delegation = match store.get_subagent_delegation(id).await {
                Ok(Some(delegation)) => delegation,
                Ok(None) => return tool_error(format!("没有找到子代理批次 '{id}'")),
                Err(err) => return tool_error(format!("读取子代理批次失败: {err:#}")),
            };
            if delegation.parent_session_id != parent.id {
                return tool_error(format!("子代理批次 '{id}' 不属于当前会话"));
            }
            let runs = match store.list_subagent_runs(id).await {
                Ok(runs) => runs,
                Err(err) => return tool_error(format!("读取子代理结果失败: {err:#}")),
            };
            (delegation, runs)
        }
        (None, Some(id)) => {
            let run = match store.get_subagent_run(id).await {
                Ok(Some(run)) => run,
                Ok(None) => return tool_error(format!("没有找到子代理 '{id}'")),
                Err(err) => return tool_error(format!("读取子代理失败: {err:#}")),
            };
            let delegation = match store.get_subagent_delegation(&run.delegation_id).await {
                Ok(Some(delegation)) => delegation,
                Ok(None) => return tool_error(format!("子代理 '{id}' 的记录缺少批次")),
                Err(err) => return tool_error(format!("读取子代理批次失败: {err:#}")),
            };
            if delegation.parent_session_id != parent.id {
                return tool_error(format!("子代理 '{id}' 不属于当前会话"));
            }
            (delegation, vec![run])
        }
    };
    let mut slots: Vec<Option<SubagentResult>> = Vec::with_capacity(runs.len());
    let mut parse_errors: Vec<Option<String>> = Vec::with_capacity(runs.len());
    for run in &runs {
        match run.result_json.as_deref() {
            None => {
                slots.push(None);
                parse_errors.push(None);
            }
            Some(json) => match serde_json::from_str::<SubagentResult>(json) {
                Ok(result) => {
                    slots.push(Some(result));
                    parse_errors.push(None);
                }
                Err(err) => {
                    // Never echo the raw payload: it is unvalidated text and
                    // could be arbitrarily large.
                    slots.push(None);
                    parse_errors.push(Some(format!("解析 result_json 失败: {err}")));
                }
            },
        }
    }
    // The same budget the completion notice applies keeps `result` from
    // flooding the parent's context window mid-turn.
    let mut parsed = slots.iter().flatten().cloned().collect::<Vec<_>>();
    apply_summary_budget(
        &mut parsed,
        &parent,
        &state.paths,
        state.config.context_window,
        state.config.max_output_tokens,
        state.config.delegation.max_summary_chars,
    );
    let mut parsed = parsed.into_iter();
    for slot in slots.iter_mut().filter(|slot| slot.is_some()) {
        *slot = parsed.next();
    }
    let live = state.subagents.list(&parent.id);
    let rows = runs
        .iter()
        .zip(slots)
        .zip(parse_errors)
        .map(|((run, result), parse_error)| {
            // The parent already knows the briefs it sent; repeating a 16k-char
            // goal (and again inside `live`) would crowd out the results the
            // caller actually asked for.
            let goal = cap_text(&run.goal, MAX_RESULT_GOAL_CHARS);
            let mut snapshot = if result.is_none() {
                live.iter()
                    .find(|snapshot| snapshot.subagent_id == run.subagent_id)
                    .cloned()
            } else {
                None
            };
            if let Some(live) = snapshot.as_mut() {
                live.goal.clone_from(&goal);
                if !live.last_text.trim().is_empty() {
                    live.last_text = untrusted_block(&live.last_text);
                }
                if !live.last_tool_preview.trim().is_empty() {
                    live.last_tool_preview = untrusted_block(&live.last_tool_preview);
                }
            }
            let result = result.map(|mut result| {
                if let Some(text) = result
                    .summary
                    .as_deref()
                    .filter(|text| !text.trim().is_empty())
                {
                    result.summary = Some(untrusted_block(text));
                }
                if let Some(text) = result
                    .error
                    .as_deref()
                    .filter(|text| !text.trim().is_empty())
                {
                    result.error = Some(untrusted_block(text));
                }
                if let Some(text) = result
                    .missed_steer
                    .as_deref()
                    .filter(|text| !text.trim().is_empty())
                {
                    result.missed_steer = Some(untrusted_block(text));
                }
                result
            });
            json!({
                "subagent_id": run.subagent_id,
                "task_index": run.task_index,
                "goal": goal,
                "status": run.status,
                "delivered_at": run.delivered_at,
                "live": snapshot,
                "result": result,
                "result_parse_error": parse_error,
            })
        })
        .collect::<Vec<_>>();
    json!({
        "data_note": UNTRUSTED_RESULT_NOTE,
        "delegation": {
            "delegation_id": delegation.delegation_id,
            "status": delegation.status,
            "delivered_at": delegation.delivered_at,
        },
        "runs": rows,
        "context_window": state.config.context_window,
    })
    .to_string()
}

async fn spawn(runtime: &ToolRuntime, args: DelegationArgs) -> String {
    let state = runtime.state.clone();
    let parent = runtime.session.clone();
    if parent.is_subagent() {
        return tool_error("子代理不能再派子代理");
    }
    if !state.config.delegation.enabled {
        return tool_error("delegation 已禁用");
    }
    let mut tasks = args.tasks;
    if tasks.is_empty()
        && let Some(goal) = args.goal.filter(|goal| !goal.trim().is_empty())
    {
        tasks.push(DelegationTask {
            goal,
            context: args.context,
        });
    }
    if tasks.is_empty() {
        return tool_error("delegate_task 需要 tasks 或 goal");
    }
    let max_tasks = state.config.delegation.max_tasks;
    if tasks.len() > max_tasks {
        return tool_error(format!("一次最多派发 {max_tasks} 个子代理"));
    }
    // The semaphore is the real per-call ceiling: a batch is admitted as one
    // unit of individual child permits, so a call larger than the slot count
    // could never be admitted, however idle the daemon is.
    let max_children = state.subagents.max_children();
    if tasks.len() > max_children {
        return tool_error(format!(
            "一次最多派发 {max_children} 个子代理（delegation.max_concurrent_children={max_children}）；\
             减少任务数，或调大该配置后重启 daemon"
        ));
    }
    for task in &tasks {
        if task.goal.trim().is_empty() || task.goal.chars().count() > MAX_GOAL_CHARS {
            return tool_error("task goal 不能为空且不能超过 16000 字符");
        }
        if task
            .context
            .as_ref()
            .is_some_and(|context| context.chars().count() > MAX_CONTEXT_CHARS)
        {
            return tool_error("task context 不能超过 32000 字符");
        }
    }

    let permits = match state.subagents.try_acquire_each(tasks.len()) {
        Ok(permits) => permits,
        Err(err) => return tool_error(err),
    };
    let delegation_id = format!("deleg_{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let request = DispatchRequest {
        state,
        parent,
        tasks,
        delegation_id,
        parent_origin: runtime.origin.clone(),
        excluded_tools: runtime.excluded_tools.clone(),
        permits,
        cancel: runtime.cancel.child_token(),
    };
    // Creating the batch writes several durable rows across awaits. The tool
    // batch cancels (and times out) by dropping this future, which used to drop
    // the preparation half-way and leave a running delegation, subagent runs
    // and child sessions behind. Run the writes in a managed task: dropping
    // this future only cancels its token, and the task rolls back before it
    // returns and never starts the supervisor once cancelled.
    let _cancel_on_drop = CancelOnDrop(request.cancel.clone());
    let task = tokio::spawn(dispatch_managed(request));
    match task.await {
        Ok(response) => response,
        Err(err) => {
            log::error!("子代理派发任务异常终止: {err}");
            tool_error("子代理派发任务异常终止")
        }
    }
}

/// Everything one dispatch needs to create its batch in a managed task.
struct DispatchRequest {
    state: Arc<crate::daemon::AppState>,
    parent: Arc<Session>,
    tasks: Vec<DelegationTask>,
    delegation_id: String,
    parent_origin: Option<ChannelRoute>,
    excluded_tools: Vec<&'static str>,
    permits: Vec<tokio::sync::OwnedSemaphorePermit>,
    cancel: CancellationToken,
}

/// Cancels the managed dispatch task when the tool future that started it is
/// dropped (turn cancellation or the batch's outer tool deadline).
struct CancelOnDrop(CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Tracks everything a dispatch created before it committed. The managed task
/// rolls back inline on cancellation; if that task itself is aborted (runtime
/// shutdown or panic) the drop guard still schedules the same deletion.
struct DispatchGuard {
    state: Arc<crate::daemon::AppState>,
    delegation_id: String,
    children: Vec<Arc<Session>>,
    created: bool,
    committed: bool,
}

impl DispatchGuard {
    fn new(state: Arc<crate::daemon::AppState>, delegation_id: String) -> Self {
        Self {
            state,
            delegation_id,
            children: Vec::new(),
            created: false,
            committed: false,
        }
    }

    /// The delegation row now exists, so from here on drop must clean up.
    fn mark_created(&mut self) {
        self.created = true;
    }

    fn record_child(&mut self, child: &Arc<Session>) {
        self.children.push(child.clone());
    }

    /// Delete every row and session created so far. Idempotent, so the drop
    /// guard can retry when an inline rollback was aborted half-way.
    async fn rollback(&mut self) {
        if self.created {
            rollback(&self.state, &self.children, &self.delegation_id).await;
        }
        self.committed = true;
    }

    fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for DispatchGuard {
    fn drop(&mut self) {
        if self.committed || !self.created {
            return;
        }
        let state = self.state.clone();
        let delegation_id = self.delegation_id.clone();
        let children = self.children.clone();
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(async move {
                    rollback(&state, &children, &delegation_id).await;
                });
            }
            Err(_) => {
                log::warn!("子代理派发回滚无法执行（缺少运行时）: 批次={delegation_id}")
            }
        }
    }
}

/// The durable part of `spawn`, run in its own task so it is never dropped at
/// an await point. Every write is followed by a cancellation check; a
/// cancelled dispatch rolls back before it returns, and there is no await
/// between the final check, registration and starting the supervisor.
async fn dispatch_managed(request: DispatchRequest) -> String {
    let DispatchRequest {
        state,
        parent,
        tasks,
        delegation_id,
        parent_origin,
        excluded_tools,
        permits,
        cancel,
    } = request;
    let mut guard = DispatchGuard::new(state.clone(), delegation_id.clone());
    let parent_origin_wire = parent_origin.as_ref().map(ChannelRoute::as_wire);
    #[cfg(test)]
    let gate_goal = tasks
        .first()
        .map(|task| task.goal.clone())
        .unwrap_or_default();

    // Both the parent shell state and the workspace come from the live parent
    // session, so a child starts exactly where the parent is. Waiting for the
    // lock is cancellable: a long-running terminal command must not pin this
    // batch's permits after the caller went away.
    let (shell_cwd, shell_env) = tokio::select! {
        biased;
        _ = cancel.cancelled() => return tool_error("子代理派发已取消"),
        shell = parent.shell.lock() => (shell.cwd(), shell.env_snapshot()),
    };
    if cancel.is_cancelled() {
        return tool_error("子代理派发已取消");
    }
    if let Err(err) = state
        .sessions
        .store()
        .create_subagent_delegation(&delegation_id, &parent.id, parent_origin_wire.as_deref())
        .await
    {
        return tool_error(format!("创建子代理批次失败: {err:#}"));
    }
    guard.mark_created();
    #[cfg(test)]
    super::tests::dispatch_test_gate(&gate_goal, "delegation_created", &delegation_id).await;
    if cancel.is_cancelled() {
        guard.rollback().await;
        return tool_error("子代理派发已取消");
    }

    let options = TurnOptions {
        max_iterations: state.config.delegation.max_iterations,
        excluded_tools: {
            let mut excluded = excluded_tools;
            excluded.extend_from_slice(&BLOCKED_TOOLS);
            excluded.sort_unstable();
            excluded.dedup();
            excluded
        },
        inactivity_timeout_seconds: (state.config.delegation.child_timeout_seconds > 0)
            .then_some(state.config.delegation.child_timeout_seconds),
    };

    let mut seeds = Vec::with_capacity(tasks.len());
    for (task_index, task) in tasks.into_iter().enumerate() {
        let child = match create_child(&state, &parent, &task, shell_cwd.clone(), shell_env.clone())
            .await
        {
            Ok(child) => child,
            Err(err) => {
                guard.rollback().await;
                return tool_error(format!("创建子代理会话失败: {err:#}"));
            }
        };
        // Record immediately: from here on the session exists and must be
        // removed if the dispatch is cancelled before it commits.
        guard.record_child(&child);
        #[cfg(test)]
        super::tests::dispatch_test_gate(&task.goal, "child_created", &child.id).await;
        if cancel.is_cancelled() {
            guard.rollback().await;
            return tool_error("子代理派发已取消");
        }
        let subagent_id = format!(
            "sa-{task_index}-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        );
        if let Err(err) = state
            .sessions
            .store()
            .create_subagent_run(
                &subagent_id,
                &delegation_id,
                &child.id,
                task_index as i64,
                &task.goal,
            )
            .await
        {
            guard.rollback().await;
            return tool_error(format!("创建子代理运行记录失败: {err:#}"));
        }
        #[cfg(test)]
        super::tests::dispatch_test_gate(&task.goal, "run_created", &subagent_id).await;
        if cancel.is_cancelled() {
            guard.rollback().await;
            return tool_error("子代理派发已取消");
        }
        seeds.push(RunSeed {
            delegation_id: delegation_id.clone(),
            subagent_id,
            child,
            task_index,
            goal: task.goal,
            context: task.context,
            origin: parent_origin.clone(),
            cancel: CancellationToken::new(),
        });
    }
    // No awaits between this last check, registration and starting the
    // supervisor, so a cancelled dispatch can never register or start it.
    if cancel.is_cancelled() {
        guard.rollback().await;
        return tool_error("子代理派发已取消");
    }

    let mut subagent_ids = Vec::with_capacity(seeds.len());
    for seed in &seeds {
        subagent_ids.push(seed.subagent_id.clone());
        state.subagents.register(RunningSubagent {
            subagent_id: seed.subagent_id.clone(),
            delegation_id: delegation_id.clone(),
            parent_session_id: parent.id.clone(),
            child_session_id: seed.child.id.clone(),
            goal: seed.goal.clone(),
            started_at: Instant::now(),
            status: "running".to_string(),
            session: seed.child.clone(),
            cancel: seed.cancel.clone(),
            tool_count: std::sync::atomic::AtomicU32::new(0),
            last_tool: std::sync::Mutex::new(String::new()),
            requests: std::sync::atomic::AtomicU32::new(0),
            iteration: std::sync::atomic::AtomicU32::new(0),
            max_iterations: std::sync::atomic::AtomicU32::new(0),
            last_text: std::sync::Mutex::new(String::new()),
            last_tool_preview: std::sync::Mutex::new(String::new()),
            retry: std::sync::Mutex::new(None),
        });
    }
    let count = seeds.len();
    log::info!(
        "子代理批次已派发: 批次={} 父会话={} 子代理数={count} 子代理={}",
        delegation_id,
        parent.id,
        subagent_ids.join(","),
    );
    // `permits` moves with the seeds into the supervisor; a cancelled dispatch
    // returns before this point and releases them only after rollback.
    spawn_supervisor(
        state,
        delegation_id.clone(),
        parent,
        parent_origin,
        seeds,
        permits,
        options,
    );
    guard.commit();
    json!({
        "status": "dispatched",
        "delegation_id": delegation_id,
        "subagent_ids": subagent_ids,
        "count": count,
        "note": "后台子代理已启动；每个子代理完成后，其结果会作为一条新消息逐条回到对话（含批次进度）。先结束当前回合，不要轮询。",
    })
    .to_string()
}

async fn create_child(
    state: &Arc<crate::daemon::AppState>,
    parent: &Arc<Session>,
    task: &DelegationTask,
    shell_cwd: std::path::PathBuf,
    shell_env: Option<std::collections::HashMap<String, String>>,
) -> anyhow::Result<Arc<Session>> {
    let system_prompt = build_subagent_system_prompt(
        &state.paths,
        &parent.workspace(),
        &parent.model(),
        parent.toolsets().as_deref(),
    );
    let title = format!(
        "subagent: {}",
        task.goal.chars().take(40).collect::<String>()
    );
    // Inherit the parent's channel so session-scoped tools (for example
    // session_search) see exactly the same scope as the parent has.
    let channel = parent.info().channel;
    let child = state
        .sessions
        .create_with_kind_channel(
            &parent.model(),
            system_prompt,
            parent.workspace(),
            parent.toolsets(),
            &title,
            "subagent",
            &channel,
        )
        .await?;
    child.seed_shell(shell_cwd, shell_env).await;
    // Children have no viewer that could answer a question.
    child.set_clarify_available(false);
    Ok(child)
}

/// A partially-created batch must leave nothing behind: no child sessions, no
/// delegation row, and the semaphore permit drops on return.
async fn rollback(
    state: &Arc<crate::daemon::AppState>,
    created: &[Arc<Session>],
    delegation_id: &str,
) {
    for child in created {
        if let Err(err) = state.sessions.delete(&child.id).await {
            log::warn!("回滚子代理会话 {} 失败: {err:#}", child.id);
        }
    }
    if let Err(err) = state
        .sessions
        .store()
        .delete_subagent_delegation(delegation_id)
        .await
    {
        log::warn!("回滚子代理批次 {delegation_id} 失败: {err:#}");
    }
}

/// Type-erased spawn for `supervise`.
///
/// `delegate -> supervise -> run_child -> tool execute -> delegate` is a real
/// cycle. Erasing the future at a plain function boundary keeps the
/// auto-trait/opaque-type computation finite without changing behavior.
fn spawn_supervisor(
    state: Arc<crate::daemon::AppState>,
    delegation_id: String,
    parent: Arc<Session>,
    parent_origin: Option<ChannelRoute>,
    seeds: Vec<RunSeed>,
    permits: Vec<tokio::sync::OwnedSemaphorePermit>,
    options: TurnOptions,
) {
    let future: futures::future::BoxFuture<'static, ()> = Box::pin(supervise(
        state,
        delegation_id,
        parent,
        parent_origin,
        seeds,
        permits,
        options,
    ));
    tokio::spawn(future);
}
