use std::sync::Arc;
use std::time::Instant;

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::prompt::build_subagent_system_prompt;
use crate::session::Session;
use crate::tools::{ToolRuntime, tool_error};
use crate::turn_loop::TurnOptions;

use super::registry::RunningSubagent;
use super::run::{RunSeed, supervise};
use super::{BLOCKED_TOOLS, DelegationArgs, DelegationTask};

const MAX_GOAL_CHARS: usize = 16_000;
const MAX_CONTEXT_CHARS: usize = 32_000;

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
            json!({"subagents": subagents, "count": subagents.len()}).to_string()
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
        other => tool_error(format!(
            "未知 action: {other}；可用 action: spawn, list, steer, stop"
        )),
    }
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
    // The semaphore is the real per-call ceiling: one batch holds every permit
    // it acquires until all of its children finish, so a call larger than the
    // slot count could never be admitted, however idle the daemon is.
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

    let permit = match state.subagents.try_acquire(tasks.len()) {
        Ok(permit) => permit,
        Err(err) => return tool_error(err),
    };
    let delegation_id = format!("deleg_{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let parent_origin = runtime.origin.clone();
    // Both the parent shell state and the workspace come from the live parent
    // session, so a child starts exactly where the parent is.
    let (shell_cwd, shell_env) = {
        let shell = parent.shell.lock().await;
        (shell.cwd(), shell.env_snapshot())
    };
    if let Err(err) = state
        .sessions
        .store()
        .create_subagent_delegation(&delegation_id, &parent.id, parent_origin.as_deref())
        .await
    {
        return tool_error(format!("创建子代理批次失败: {err:#}"));
    }
    let options = TurnOptions {
        max_iterations: state.config.delegation.max_iterations,
        excluded_tools: {
            let mut excluded = runtime.excluded_tools.clone();
            excluded.extend_from_slice(&BLOCKED_TOOLS);
            excluded.sort_unstable();
            excluded.dedup();
            excluded
        },
        inactivity_timeout_seconds: (state.config.delegation.child_timeout_seconds > 0)
            .then_some(state.config.delegation.child_timeout_seconds),
    };

    let mut seeds = Vec::with_capacity(tasks.len());
    let mut created: Vec<Arc<Session>> = Vec::with_capacity(tasks.len());
    for (task_index, task) in tasks.into_iter().enumerate() {
        let child = match create_child(&state, &parent, &task, shell_cwd.clone(), shell_env.clone())
            .await
        {
            Ok(child) => child,
            Err(err) => {
                rollback(&state, &created, &delegation_id).await;
                return tool_error(format!("创建子代理会话失败: {err:#}"));
            }
        };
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
            created.push(child);
            rollback(&state, &created, &delegation_id).await;
            return tool_error(format!("创建子代理运行记录失败: {err:#}"));
        }
        created.push(child.clone());
        seeds.push(RunSeed {
            subagent_id,
            child,
            task_index,
            goal: task.goal,
            context: task.context,
            origin: parent_origin.clone(),
            cancel: CancellationToken::new(),
        });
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
        });
    }
    let count = seeds.len();
    spawn_supervisor(
        state,
        delegation_id.clone(),
        parent,
        parent_origin,
        seeds,
        options,
        permit,
    );
    json!({
        "status": "dispatched",
        "delegation_id": delegation_id,
        "subagent_ids": subagent_ids,
        "count": count,
        "note": "后台子代理已启动；结果会在完成后作为新消息回到对话。先结束当前回合，不要轮询。",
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
    let child = state
        .sessions
        .create_with_kind(
            &parent.model(),
            system_prompt,
            parent.workspace(),
            parent.toolsets(),
            &title,
            "subagent",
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
#[allow(clippy::too_many_arguments)]
fn spawn_supervisor(
    state: Arc<crate::daemon::AppState>,
    delegation_id: String,
    parent: Arc<Session>,
    parent_origin: Option<String>,
    seeds: Vec<RunSeed>,
    options: TurnOptions,
    permit: tokio::sync::OwnedSemaphorePermit,
) {
    let future: futures::future::BoxFuture<'static, ()> = Box::pin(supervise(
        state,
        delegation_id,
        parent,
        parent_origin,
        seeds,
        options,
        permit,
    ));
    tokio::spawn(future);
}
