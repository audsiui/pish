use std::time::{Duration, Instant};

use anyhow::Result;
use tokio_util::sync::CancellationToken;

use crate::store::MessageMeta;
use crate::tools::{self, ToolRuntime};
use crate::turn::{TurnEvent, TurnEvents, tool_output_preview};

use super::validation::ValidCall;

/// How often a running tool batch proves the turn is still alive.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
const PREVIEW_CHARS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolStatus {
    Ok,
    Error,
    Timeout,
    Skipped,
}

impl ToolStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Error => "error",
            Self::Timeout => "timeout",
            Self::Skipped => "skipped",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ToolResultRecord {
    pub id: String,
    pub name: String,
    pub content: String,
    pub status: ToolStatus,
    pub duration_ms: u64,
}

/// Keeps the turn's inactivity watchdog fed for as long as the batch runs.
/// Dropping the guard cancels the heartbeat on every return path, including
/// the early `?` returns from a failed canonical append.
struct Heartbeat(tokio::task::JoinHandle<()>);

impl Drop for Heartbeat {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Heartbeat {
    fn spawn(runtime: &ToolRuntime, cancel: &CancellationToken) -> Self {
        // A tool may legitimately block for minutes (builds, downloads); keep
        // the turn's inactivity watchdog fed for as long as the batch runs.
        let activity = runtime.activity.clone();
        let cancel = cancel.clone();
        Self(tokio::spawn(async move {
            let mut tick = tokio::time::interval(HEARTBEAT_INTERVAL);
            loop {
                tick.tick().await;
                if cancel.is_cancelled() {
                    break;
                }
                *activity.lock().expect("lock poisoned") = Instant::now();
            }
        }))
    }
}

/// Execute one validated batch. Read-only tools in a contiguous run execute
/// concurrently; everything else runs sequentially and persists as it finishes.
/// A failed canonical append aborts the batch: the model must never receive a
/// result that exists only in memory.
pub(crate) async fn execute(
    runtime: &ToolRuntime,
    mut calls: Vec<ValidCall>,
    cancel: &CancellationToken,
    events: &TurnEvents,
    turn_id: &str,
) -> Result<Vec<ToolResultRecord>> {
    let _heartbeat = Heartbeat::spawn(runtime, cancel);

    let total = calls.len();
    let mut results: Vec<ToolResultRecord> = Vec::with_capacity(total);
    let mut index = 0;
    while index < total {
        if cancel.is_cancelled() {
            for call in &calls[index..] {
                let record = ToolResultRecord {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    content: "[tool execution skipped: turn interrupted]".to_string(),
                    status: ToolStatus::Skipped,
                    duration_ms: 0,
                };
                persist(runtime, &record).await?;
                send_completed(events, turn_id, &record);
                results.push(record);
            }
            break;
        }

        if parallel_safe(&calls[index].name) {
            let mut end = index;
            while end < total && parallel_safe(&calls[end].name) {
                end += 1;
            }
            // Move each argument tree into its own future: a read-only batch
            // never needs the parsed arguments again after this point.
            let mut batch: Vec<(String, String, String, serde_json::Value)> =
                Vec::with_capacity(end - index);
            for call in &mut calls[index..end] {
                let arguments =
                    serde_json::to_string(&call.args).unwrap_or_else(|_| "{}".to_string());
                batch.push((
                    call.id.clone(),
                    call.name.clone(),
                    arguments,
                    std::mem::take(&mut call.args),
                ));
            }
            for (offset, (call_id, name, arguments, _)) in batch.iter().enumerate() {
                let _ = events.send(TurnEvent::ToolStarted {
                    turn_id: turn_id.to_string(),
                    call_id: call_id.clone(),
                    name: name.clone(),
                    arguments: arguments.clone(),
                    index: index + offset + 1,
                    total,
                });
            }
            let futures = batch.into_iter().map(|(_, name, _, args)| async move {
                let budget = tools::timeout_budget(&name, &args, runtime.clarify_timeout);
                let started = Instant::now();
                let args_preview = serde_json::to_string(&args)
                    .unwrap_or_else(|_| "{}".to_string())
                    .chars()
                    .take(200)
                    .collect::<String>()
                    .replace(['\n', '\r'], " ");
                let outcome =
                    tokio::time::timeout(budget, tools::execute(runtime, &name, args)).await;
                let duration_ms = started.elapsed().as_millis() as u64;
                match outcome {
                    Ok(content) => (content, duration_ms, false, args_preview),
                    Err(_) => (timed_out_payload(budget), duration_ms, true, args_preview),
                }
            });
            let executed = futures::future::join_all(futures).await;
            for (offset, (content, duration_ms, timed_out, args_preview)) in
                executed.into_iter().enumerate()
            {
                let call = &calls[index + offset];
                let status = tool_status(&call.name, &content, timed_out);
                if status == ToolStatus::Ok {
                    log::info!(
                        "工具成功: 会话={} 回合={turn_id} 名称={} 耗时毫秒={duration_ms} 参数={args_preview}",
                        runtime.session.id,
                        call.name,
                    );
                } else {
                    log::warn!(
                        "工具失败: 会话={} 回合={turn_id} 名称={} 状态={} 耗时毫秒={duration_ms} 参数={args_preview}",
                        runtime.session.id,
                        call.name,
                        status.as_str(),
                    );
                }
                let record = ToolResultRecord {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    content,
                    status,
                    duration_ms,
                };
                persist(runtime, &record).await?;
                send_completed(events, turn_id, &record);
                results.push(record);
            }
            index = end;
            continue;
        }

        let call = &mut calls[index];
        send_started(events, turn_id, call, index + 1, total);
        let id = call.id.clone();
        let name = call.name.clone();
        let budget = tools::timeout_budget(&name, &call.args, runtime.clarify_timeout);
        // Serial tools include the large `write_file` payloads: hand the parsed
        // arguments to the executor instead of deep-cloning the whole tree.
        let args_preview = serde_json::to_string(&call.args)
            .unwrap_or_else(|_| "{}".to_string())
            .chars()
            .take(200)
            .collect::<String>()
            .replace(['\n', '\r'], " ");
        let args = std::mem::take(&mut call.args);
        let started = Instant::now();
        let (content, timed_out) =
            match tokio::time::timeout(budget, tools::execute(runtime, &name, args)).await {
                Ok(content) => (content, false),
                Err(_) => (timed_out_payload(budget), true),
            };
        let duration_ms = started.elapsed().as_millis() as u64;
        let status = tool_status(&name, &content, timed_out);
        if status == ToolStatus::Ok {
            log::info!(
                "工具成功: 会话={} 回合={turn_id} 名称={name} 耗时毫秒={duration_ms} 参数={args_preview}",
                runtime.session.id,
            );
        } else {
            log::warn!(
                "工具失败: 会话={} 回合={turn_id} 名称={name} 状态={} 耗时毫秒={duration_ms} 参数={args_preview}",
                runtime.session.id,
                status.as_str(),
            );
        }
        let record = ToolResultRecord {
            id,
            name,
            content,
            status,
            duration_ms,
        };
        persist(runtime, &record).await?;
        send_completed(events, turn_id, &record);
        results.push(record);
        index += 1;
    }
    Ok(results)
}

fn timed_out_payload(budget: Duration) -> String {
    serde_json::json!({"error": format!("tool timed out after {}s", budget.as_secs())}).to_string()
}

fn tool_status(name: &str, content: &str, timed_out: bool) -> ToolStatus {
    if timed_out {
        return ToolStatus::Timeout;
    }
    if name == "terminal"
        && serde_json::from_str::<serde_json::Value>(content)
            .ok()
            .and_then(|value| value.get("exit_code").and_then(serde_json::Value::as_i64))
            == Some(124)
    {
        // The shell hit its own `timeout`; report it as a timeout, not an error.
        return ToolStatus::Timeout;
    }
    if content.trim_start().starts_with('{')
        && serde_json::from_str::<serde_json::Value>(content)
            .map(|value| value.get("error").is_some())
            .unwrap_or(false)
    {
        return ToolStatus::Error;
    }
    ToolStatus::Ok
}

fn parallel_safe(name: &str) -> bool {
    matches!(
        name,
        "read_file"
            | "list_files"
            | "search_files"
            | "session_search"
            | "skills_list"
            | "skill_view"
    )
}

async fn persist(runtime: &ToolRuntime, record: &ToolResultRecord) -> Result<()> {
    let meta = MessageMeta {
        finish_reason: None,
        tool_status: Some(record.status.as_str().to_string()),
        tool_duration_ms: Some(record.duration_ms as i64),
        attachments_json: None,
        ..Default::default()
    };
    runtime
        .session
        .push_message_meta(
            &runtime.store,
            "tool",
            &record.content,
            None,
            Some(&record.id),
            Some(&record.name),
            meta,
        )
        .await?;
    Ok(())
}

fn send_started(events: &TurnEvents, turn_id: &str, call: &ValidCall, index: usize, total: usize) {
    let arguments = serde_json::to_string(&call.args).unwrap_or_else(|_| "{}".to_string());
    let _ = events.send(TurnEvent::ToolStarted {
        turn_id: turn_id.to_string(),
        call_id: call.id.clone(),
        name: call.name.clone(),
        arguments,
        index,
        total,
    });
}

fn send_completed(events: &TurnEvents, turn_id: &str, record: &ToolResultRecord) {
    let image = if record.name == "view_image" {
        crate::tools::image::image_from_result(&record.content)
    } else {
        None
    };
    let _ = events.send(TurnEvent::ToolCompleted {
        turn_id: turn_id.to_string(),
        call_id: record.id.clone(),
        name: record.name.clone(),
        status: record.status.as_str().to_string(),
        duration_ms: record.duration_ms,
        preview: preview(&record.content),
        output: tool_output_preview(&record.content),
        image,
    });
}

fn preview(content: &str) -> String {
    content
        .chars()
        .map(|ch| {
            if ch.is_control() && ch != '\n' {
                ' '
            } else {
                ch
            }
        })
        .take(PREVIEW_CHARS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_read_only_tools_are_parallel_safe() {
        assert!(parallel_safe("read_file"));
        assert!(parallel_safe("skill_view"));
        assert!(!parallel_safe("terminal"));
        assert!(!parallel_safe("write_file"));
        assert!(!parallel_safe("view_image"));
    }

    #[test]
    fn shell_timeout_is_reported_as_timeout() {
        let content = serde_json::json!({"exit_code": 124, "output": ""}).to_string();
        assert_eq!(
            tool_status("terminal", &content, false),
            ToolStatus::Timeout
        );
        assert_eq!(
            tool_status("terminal", "{\"exit_code\":1}", false),
            ToolStatus::Ok
        );
        assert_eq!(
            tool_status("read_file", "{\"error\":\"boom\"}", false),
            ToolStatus::Error
        );
        assert_eq!(tool_status("read_file", "hello", false), ToolStatus::Ok);
    }

    #[test]
    fn preview_strips_control_characters() {
        let text = format!("a\u{0}b{}", "x".repeat(300));
        let preview = preview(&text);
        assert!(!preview.contains('\u{0}'));
        assert_eq!(preview.chars().count(), 200);
    }
}
