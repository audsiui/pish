use std::time::Duration;
use tokio::time::Instant;

use anyhow::Result;
use tokio_util::sync::CancellationToken;

use crate::store::MessageMeta;
use crate::tools::{self, ToolRuntime};
use crate::turn::{TurnEvent, TurnEvents, tool_output_preview};

use super::validation::ValidCall;

/// How often a running tool batch proves the turn is still alive.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
const PREVIEW_CHARS: usize = 200;
const SKIPPED_TOOL_CONTENT: &str = "[tool execution skipped: turn interrupted]";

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
    catalog: &tools::ToolCatalog,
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
                    content: SKIPPED_TOOL_CONTENT.to_string(),
                    status: ToolStatus::Skipped,
                    duration_ms: 0,
                };
                persist(runtime, &record).await?;
                send_completed(events, turn_id, &record);
                results.push(record);
            }
            break;
        }

        if catalog.is_parallel_safe(&calls[index].name) {
            let mut end = index;
            while end < total && catalog.is_parallel_safe(&calls[end].name) {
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
            let futures = batch.into_iter().map(|(_, name, _, args)| {
                let cancel = cancel.clone();
                async move {
                    let budget = tools::timeout_budget(&name, &args, runtime.clarify_timeout);
                    let started = Instant::now();
                    let args_preview = serde_json::to_string(&args)
                        .unwrap_or_else(|_| "{}".to_string())
                        .chars()
                        .take(200)
                        .collect::<String>()
                        .replace(['\n', '\r'], " ");
                    // Dropping the tool future on cancel or the outer deadline
                    // keeps the batch prompt, so tool executors must release
                    // their resources when dropped (terminal's shell guard kills
                    // its process tree and aborts its output readers).
                    let outcome = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => None,
                        out = tokio::time::timeout(budget, tools::execute(runtime, &name, args)) => Some(out),
                    };
                    let duration_ms = started.elapsed().as_millis() as u64;
                    match outcome {
                        None => (
                            SKIPPED_TOOL_CONTENT.to_string(),
                            duration_ms,
                            false,
                            true,
                            args_preview,
                        ),
                        Some(Ok(content)) => (content, duration_ms, false, false, args_preview),
                        Some(Err(_)) => {
                            (timed_out_payload(budget), duration_ms, true, false, args_preview)
                        }
                    }
                }
            });
            let executed = futures::future::join_all(futures).await;
            for (offset, (content, duration_ms, timed_out, skipped, args_preview)) in
                executed.into_iter().enumerate()
            {
                let call = &calls[index + offset];
                let status = if skipped {
                    ToolStatus::Skipped
                } else {
                    tool_status(&call.name, &content, timed_out)
                };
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
        // See the parallel path: cancellation drops this future on purpose, so
        // the tool itself must clean up on drop.
        let outcome = tokio::select! {
            biased;
            _ = cancel.cancelled() => None,
            out = tokio::time::timeout(budget, tools::execute(runtime, &name, args)) => Some(out),
        };
        let (content, timed_out, skipped) = match outcome {
            None => (SKIPPED_TOOL_CONTENT.to_string(), false, true),
            Some(Ok(content)) => (content, false, false),
            Some(Err(_)) => (timed_out_payload(budget), true, false),
        };
        let duration_ms = started.elapsed().as_millis() as u64;
        let status = if skipped {
            ToolStatus::Skipped
        } else {
            tool_status(&name, &content, timed_out)
        };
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

/// Upper bound on one tool result persisted into `messages.content` and
/// replayed to the model. Larger results spill to disk and keep a head slice.
const TOOL_RESULT_MAX_CHARS: usize = 100_000;

/// Bound one tool result before it enters the transcript. Anything over the
/// cap is written to a spill file (same directory/7-day cleanup as shell
/// output) so the model gets a head preview and a path to the full text.
fn bound_tool_result(spill_dir: &std::path::Path, content: &str) -> String {
    let total = content.chars().count();
    if total <= TOOL_RESULT_MAX_CHARS {
        return content.to_string();
    }
    let full_path = match crate::spill::Spill::new(spill_dir) {
        Ok(mut spill) => {
            spill.write(content);
            Some(spill.finish())
        }
        Err(err) => {
            log::warn!("保存工具结果全文失败: {err:#}");
            None
        }
    };
    let note = match full_path {
        Some(path) if total > crate::spill::SPILL_CAP => format!(
            "[tool result truncated: {total} chars total; full output saved to {} (capped at {} chars)]",
            path.display(),
            crate::spill::SPILL_CAP
        ),
        Some(path) => format!(
            "[tool result truncated: {total} chars total; full output saved to {}]",
            path.display()
        ),
        None => format!("[tool result truncated: {total} chars total]"),
    };
    // Tool results are JSON documents whose small fields (exit_code,
    // next_offset, truncated, ...) carry the protocol. Shrink the large string
    // fields in place so the result stays valid JSON and those fields survive.
    if let Ok(mut value) = serde_json::from_str::<serde_json::Value>(content)
        && let Some(serialized) = truncate_json_result(&mut value, TOOL_RESULT_MAX_CHARS, &note)
    {
        return serialized;
    }
    let head: String = content.chars().take(TOOL_RESULT_MAX_CHARS).collect();
    format!("{head}\n\n{note}")
}

/// Truncate the largest string fields of a JSON object until the serialized
/// result fits `cap`. Returns None when the value is not an object or cannot
/// be shrunk this way.
fn truncate_json_result(value: &mut serde_json::Value, cap: usize, note: &str) -> Option<String> {
    let note_chars = note.chars().count();
    loop {
        let serialized = serde_json::to_string(value).ok()?;
        let serialized_chars = serialized.chars().count();
        if serialized_chars <= cap {
            return Some(serialized);
        }
        let map = value.as_object()?;
        let (key, current_chars) = map
            .iter()
            .filter_map(|(key, val)| val.as_str().map(|text| (key.clone(), text.chars().count())))
            .max_by_key(|(_, len)| *len)?;
        // Reserve room for the note (paths can be long and JSON-escaped) so
        // every pass actually shrinks the serialized document.
        let shrink = serialized_chars
            .saturating_sub(cap)
            .max(64)
            .saturating_add(note_chars.saturating_mul(2))
            .saturating_add(8);
        if current_chars <= shrink.saturating_add(16) {
            return None;
        }
        let keep = current_chars - shrink;
        let text = map.get(&key)?.as_str()?;
        let trimmed: String = text.chars().take(keep).collect();
        let note = note.trim_matches(|ch| ch == '[' || ch == ']');
        value.as_object_mut()?.insert(
            key,
            serde_json::Value::String(format!("{trimmed}...{note}")),
        );
    }
}

async fn persist(runtime: &ToolRuntime, record: &ToolResultRecord) -> Result<()> {
    let meta = MessageMeta {
        finish_reason: None,
        tool_status: Some(record.status.as_str().to_string()),
        tool_duration_ms: Some(record.duration_ms as i64),
        attachments_json: None,
        ..Default::default()
    };
    let spill_dir = runtime
        .paths
        .home
        .join("shell")
        .join(&runtime.session.id)
        .join("spill");
    let content = bound_tool_result(&spill_dir, &record.content);
    runtime
        .session
        .push_message_meta(
            &runtime.store,
            "tool",
            &content,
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
    fn tool_schedule_is_explicit_per_tool() {
        assert_eq!(
            tools::tool_schedule("read_file"),
            tools::ToolSchedule::Parallel
        );
        assert_eq!(
            tools::tool_schedule("skill_view"),
            tools::ToolSchedule::Serial
        );
        assert_eq!(
            tools::tool_schedule("terminal"),
            tools::ToolSchedule::Serial
        );
        assert_eq!(
            tools::tool_schedule("write_file"),
            tools::ToolSchedule::Serial
        );
        assert_eq!(
            tools::tool_schedule("view_image"),
            tools::ToolSchedule::Serial
        );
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
    fn oversized_tool_result_is_capped_and_spilled() {
        let dir = std::env::temp_dir().join(format!("pish-tool-result-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let content = "x".repeat(TOOL_RESULT_MAX_CHARS + 500);
        let bounded = bound_tool_result(&dir, &content);
        assert!(bounded.chars().count() < content.chars().count());
        assert!(bounded.contains("tool result truncated"));
        assert!(bounded.contains("full output saved to"));
        let entries: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(entries.len(), 1);
        let saved = std::fs::read_to_string(entries[0].path()).unwrap();
        assert_eq!(saved.len(), content.len());
        let small = bound_tool_result(&dir, "tiny");
        assert_eq!(small, "tiny");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_json_tool_result_keeps_valid_structure() {
        let dir =
            std::env::temp_dir().join(format!("pish-tool-result-json-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let original = serde_json::json!({
            "ok": true,
            "content": "a".repeat(TOOL_RESULT_MAX_CHARS + 500),
            "next_offset": 42,
            "truncated": false,
        })
        .to_string();
        let bounded = bound_tool_result(&dir, &original);
        assert!(bounded.chars().count() <= TOOL_RESULT_MAX_CHARS);
        let value: serde_json::Value =
            serde_json::from_str(&bounded).expect("bounded result must stay valid JSON");
        assert_eq!(value["ok"], true);
        assert_eq!(value["next_offset"], 42);
        assert_eq!(value["truncated"], false);
        assert!(
            value["content"]
                .as_str()
                .unwrap()
                .contains("tool result truncated")
        );
        let entries: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            std::fs::read_to_string(entries[0].path()).unwrap(),
            original
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_strips_control_characters() {
        let text = format!("a\u{0}b{}", "x".repeat(300));
        let preview = preview(&text);
        assert!(!preview.contains('\u{0}'));
        assert_eq!(preview.chars().count(), 200);
    }
}
