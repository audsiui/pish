use std::collections::HashSet;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use futures::FutureExt;
use serde_json::{Value, json};

use crate::provider;
use crate::tools::{self, ToolRuntime};
use crate::transcript;
use crate::usage::{self, TokenUsage};

use super::prompts::{ReviewKind, prompt_for};
use super::spawn::ReviewInput;
use super::summary::{format_review_summary, summarize_action};

/// Tool rounds one review may take before it is cut off.
const MAX_REVIEW_ITERATIONS: usize = 8;
/// A review tool call that hangs must not hold the session forever.
const REVIEW_TOOL_TIMEOUT: Duration = Duration::from_secs(120);
/// The only tools a review may call: it can read the library and write to it,
/// nothing else.
const REVIEW_TOOLS: [&str; 8] = [
    "memory",
    "memory_search",
    "memory_view",
    "memory_list",
    "memory_manage",
    "skill_view",
    "skills_list",
    "skill_manage",
];

/// The wire carries the session's full toolset so the provider can reuse the
/// parent turn's warm prefix; `review_call` still denies anything outside
/// `REVIEW_TOOLS`, so this note names the exact allow-list and keeps the model
/// from spending a round on a call that will be rejected.
pub(super) static REVIEW_TOOLS_NOTE: LazyLock<String> = LazyLock::new(|| {
    format!(
        "[Review note: only these tools are usable in this review: {}. Any other tool call is denied.]",
        REVIEW_TOOLS.join(", ")
    )
});

/// The exact payload a normal user turn would send for this session: the same
/// `(toolsets, excluded)` key, so the provider sees the parent's tool array.
pub(super) fn review_tool_payload(
    state: &crate::daemon::AppState,
    session: &crate::session::Session,
) -> Arc<crate::daemon::ToolPayload> {
    crate::daemon::tool_payload_for(state, session.toolsets().as_deref(), &[])
}

pub(super) async fn run_review_task(input: ReviewInput) {
    let started_at = Instant::now();
    log::info!(
        "后台自审开始: 会话={} 类型={:?} 模型={}",
        input.session.id,
        input.kind,
        input.model,
    );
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
                    log::warn!("后台自审超过 {max_seconds} 秒，正在停止");
                    Ok(())
                }
            }
        }
    };
    match AssertUnwindSafe(work).catch_unwind().await {
        Ok(Ok(())) => {}
        Ok(Err(err)) if input.cancel.is_cancelled() => {
            log::info!("后台自审已取消: 会话={} 错误={err:#}", input.session.id);
        }
        Ok(Err(err)) => log::warn!("后台自审失败: 会话={} 错误={err:#}", input.session.id),
        Err(payload) => log::error!(
            "后台自审 panic: 会话={} panic={}",
            input.session.id,
            crate::daemon::panic_message(payload.as_ref()),
        ),
    }
    log::info!(
        "后台自审结束: 会话={} 类型={:?} 操作数={} 耗时毫秒={}",
        input.session.id,
        input.kind,
        actions.len(),
        started_at.elapsed().as_millis(),
    );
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
        if let Err(err) = input
            .state
            .sessions
            .store()
            .set_review_summary(&input.session.id, &summary)
            .await
        {
            log::warn!("保存自审摘要失败: {err:#}");
        }
        publish_review_summary(&input.state, &input.session, &summary).await;
        let state = input.state.clone();
        let origin = input.origin.clone();
        // Display-only: never hold the review slot (or `/delete`) on a network
        // send. Only Telegram has a push channel; other origins are logged.
        tokio::spawn(async move {
            crate::daemon::deliver_review_summary(&state, origin.as_ref(), &summary).await;
        });
    }
}

/// Push a display-only system message into an open WebUI conversation after a
/// review wrote something. Other origins have no per-conversation stream;
/// Telegram receives the summary through `deliver_review_summary`.
async fn publish_review_summary(
    state: &crate::daemon::AppState,
    session: &crate::session::Session,
    summary: &str,
) {
    let info = session.info();
    if !crate::channel::is_webui_conversation(&info.channel, &info.kind) || session.is_deleted() {
        return;
    }
    let message = crate::webui::view::system_message(
        format!("后台自审\n\n{summary}"),
        crate::webui::protocol::NoticeTone::Info,
    );
    state
        .webui
        .publish_event(
            &session.id,
            crate::webui::protocol::ConversationEvent::SystemMessage { message },
        )
        .await;
}

async fn run_review(input: &ReviewInput, actions: &mut Vec<String>) -> anyhow::Result<()> {
    if input.cancel.is_cancelled() {
        return Ok(());
    }
    let runtime = review_runtime(input);
    let prepared = {
        let calls = input.session.tool_call_cache();
        transcript::repair_sequence(&input.history, &calls)
    };
    let replay = crate::attachments::ImageReplayPlan::new(
        crate::attachments::count_history_images(prepared.as_ref()),
        input.state.config.vision.replay_recent_images,
    );
    let images = input
        .session
        .load_replay_images(&input.state.paths, prepared.as_ref(), replay)
        .await;
    // Rebuilt from disk, not from the session snapshot: the point of a review
    // is what memory holds now, so it must see writes made after the turn.
    let system_prompt = crate::prompt::request_system_prompt(
        Arc::from(crate::prompt::build_system_prompt(
            &input.state.paths,
            &input.state.config,
            &input.session.workspace(),
            &input.session.model(),
            input.session.toolsets().as_deref(),
            Some(input.session.info().created_at.as_str()),
        )),
        input.origin.as_ref(),
        input.session.cron(),
    );
    let mut messages = {
        let calls = input.session.tool_call_cache();
        transcript::build_repaired_api_messages(
            &system_prompt,
            prepared.as_ref(),
            None,
            &images,
            replay,
            &calls,
        )?
    };
    messages.push(provider::user_message(format!(
        "{}\n\n{}",
        prompt_for(input.kind),
        REVIEW_TOOLS_NOTE.as_str()
    )));
    let payload = review_tool_payload(&input.state, &input.session);
    if payload.definitions.is_empty() {
        return Ok(());
    }
    let tools = Arc::clone(&payload.definitions);
    let provider = crate::daemon::provider_for(&input.state, &input.model);
    let mut viewed: HashSet<(String, String)> = HashSet::new();
    let mut viewed_entries: HashSet<String> = HashSet::new();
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
            let content = review_call(
                &runtime,
                &call.name,
                &args,
                &mut viewed,
                &mut viewed_entries,
            )
            .await;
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
            "后台自审用量: 提示={} 补全={} 成本美元=${:.6}",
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
    let priced = input.state.config.pricing.contains_key(&input.model);
    let cost = call_usage.estimated_cost_usd(&price);
    total.add(call_usage);
    *total_cost += cost;
    // Review calls have no admission row; the session total is the billing
    // surface that `/usage` and the global totals read. Record the model the
    // review actually called, which may differ from the session's model.
    if let Err(err) = input
        .session
        .add_usage_attributed(
            input.state.sessions.store(),
            &call_usage,
            cost,
            &input.model,
            priced,
        )
        .await
    {
        log::warn!("后台自审用量记账失败: {err:#}");
    }
}

fn review_runtime(input: &ReviewInput) -> ToolRuntime {
    ToolRuntime {
        paths: input.state.paths.clone(),
        workspace: input.session.workspace(),
        store: input.state.sessions.store().clone(),
        session: input.session.clone(),
        state: input.state.clone(),
        excluded_tools: Vec::new(),
        origin: input.origin.clone(),
        cancel: input.cancel.clone(),
        processes: input.state.processes.clone(),
        file_sender: None,
        cron: input.state.cron.clone(),
        vision: None,
        pending_images: Mutex::new(Vec::new()),
        pending_files: Mutex::new(Vec::new()),
        memory_failures: Mutex::new(0),
        activity: Arc::new(Mutex::new(tokio::time::Instant::now())),
        events: crate::turn::turn_events().0,
        clarify_timeout: std::time::Duration::from_secs(
            input.state.config.clarify_timeout_seconds.clamp(30, 1800),
        ),
        clarify_available: false,
    }
}

/// One review tool call: allow-list, read-before-write guard, timeout.
pub(super) async fn review_call(
    runtime: &ToolRuntime,
    name: &str,
    args: &Value,
    viewed: &mut HashSet<(String, String)>,
    viewed_entries: &mut HashSet<String>,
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
        let skill = args
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let file_path = args
            .get("file_path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let target = match action.as_str() {
            "edit" | "delete" => Some("SKILL.md"),
            "patch" => Some(file_path.unwrap_or("SKILL.md")),
            "write_file" | "remove_file" => file_path,
            _ => None,
        };
        if let Some(target) = target
            && let Some(dir) = resolve_skill_dir(runtime, skill)
            && dir.join(target).is_file()
        {
            let key = dir.to_string_lossy().into_owned();
            if !viewed.contains(&(key, target.to_string())) {
                return json!({
                    "error": format!(
                        "Refusing background review {action} for skill '{skill}': the current {target} content has not been loaded in this review turn. Read it completely with skill_view(name) for SKILL.md, or skill_view(name, file_path=...) for a supporting file; if the result has truncated=true, keep calling with offset=next_offset until truncated=false, then retry."
                    )
                })
                .to_string();
            }
        }
    }
    if name == "memory_manage" {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if matches!(action.as_str(), "edit" | "patch" | "append" | "delete") {
            let entry = args
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if runtime.state.memory_bank.exists(entry).await && !viewed_entries.contains(entry) {
                return json!({
                    "error": format!(
                        "Refusing background review {action} for memory-bank entry '{entry}': the current entry content has not been loaded in this review turn. Call memory_view(name), then retry."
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
        let parsed = serde_json::from_str::<Value>(&content).ok();
        let succeeded = parsed
            .as_ref()
            .is_some_and(|value| value.get("error").is_none());
        let complete = parsed.as_ref().is_some_and(|value| {
            value.get("error").is_none()
                && value.get("truncated").and_then(Value::as_bool) != Some(true)
        });
        if complete {
            let skill = args
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let file = args
                .get("file_path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("SKILL.md");
            if let Some(dir) = resolve_skill_dir(runtime, skill) {
                let key = dir.to_string_lossy().into_owned();
                viewed.insert((key, file.to_string()));
            }
        } else if succeeded {
            log::debug!("自审中的 skill_view 返回了分页结果，等待最终页");
        }
    }
    if name == "memory_view" {
        let succeeded = serde_json::from_str::<Value>(&content)
            .map(|value| value.get("error").is_none())
            .unwrap_or(false);
        if succeeded {
            let entry = args.get("name").and_then(Value::as_str).unwrap_or("");
            viewed_entries.insert(entry.trim().to_string());
        }
    }
    if name == "memory" || name == "skill_manage" || name == "memory_manage" {
        let failed = serde_json::from_str::<Value>(&content)
            .map(|value| value.get("error").is_some())
            .unwrap_or(true);
        if !failed {
            log::info!("后台自审写入 {name} 成功");
        }
    }
    content
}

fn resolve_skill_dir(runtime: &ToolRuntime, skill: &str) -> Option<std::path::PathBuf> {
    tools::skills::resolve_skill(&runtime.paths, skill.trim())
        .ok()
        .map(|meta| meta.dir)
}
