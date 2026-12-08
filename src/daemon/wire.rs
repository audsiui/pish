use super::*;

/// Which clarify events this stream carries. A delivery-only consumer keeps
/// `Unavailable`: the question never reaches it, and the turn is told up front
/// that nobody will answer.
#[derive(Clone, Copy)]
pub(crate) enum WireClarify {
    Unavailable,
    Interactive,
}

impl WireClarify {
    pub(super) fn for_client(interactive: bool) -> Self {
        match interactive {
            true => Self::Interactive,
            false => Self::Unavailable,
        }
    }
}

pub(crate) async fn wire_forward(
    session_id: String,
    rx: tokio::sync::broadcast::Receiver<TurnEvent>,
    tx: UnboundedSender<WireMsg>,
    clarify: WireClarify,
) {
    wire_forward_with(session_id, rx, tx, clarify, false).await
}

/// Forwards the session's notice-turn stream, tagging every event so the CLI
/// can render it as a background subagent result instead of the user's turn.
pub(crate) async fn wire_forward_notice(
    session_id: String,
    rx: tokio::sync::broadcast::Receiver<TurnEvent>,
    tx: UnboundedSender<WireMsg>,
) {
    wire_forward_with(session_id, rx, tx, WireClarify::Unavailable, true).await
}

async fn wire_forward_with(
    session_id: String,
    mut rx: tokio::sync::broadcast::Receiver<TurnEvent>,
    tx: UnboundedSender<WireMsg>,
    clarify: WireClarify,
    notice: bool,
) {
    loop {
        let event = match rx.recv().await {
            Ok(event) => event,
            Err(RecvError::Lagged(missed)) => {
                log::warn!("事件流落后，丢弃 {missed} 条增量（会话 {session_id}）");
                let message =
                    wire_event_with(&session_id, "stream.lagged", json!({"missed": missed}));
                if tx.send(message).is_err() {
                    break;
                }
                continue;
            }
            Err(RecvError::Closed) => break,
        };
        let mut message = match event {
            TurnEvent::Started {
                turn_id,
                admission_id,
            } => wire_event_with(
                &session_id,
                "turn.started",
                json!({"turn_id": turn_id, "admission_id": admission_id}),
            ),
            TurnEvent::Step {
                turn_id,
                iteration,
                max_iterations,
            } => wire_event_with(
                &session_id,
                "turn.step",
                json!({
                    "turn_id": turn_id,
                    "iteration": iteration,
                    "max_iterations": max_iterations,
                }),
            ),
            TurnEvent::Text { turn_id, text } => wire_event_with(
                &session_id,
                "text.delta",
                json!({"turn_id": turn_id, "text": text}),
            ),
            TurnEvent::Reasoning { turn_id, text } => wire_event_with(
                &session_id,
                "reasoning.delta",
                json!({"turn_id": turn_id, "text": text}),
            ),
            TurnEvent::ToolStarted {
                turn_id,
                call_id,
                name,
                index,
                total,
            } => wire_event_with(
                &session_id,
                "tool.started",
                json!({
                    "turn_id": turn_id,
                    "call_id": call_id,
                    "name": name,
                    "index": index,
                    "total": total,
                }),
            ),
            TurnEvent::ToolCompleted {
                turn_id,
                call_id,
                name,
                status,
                duration_ms,
                preview,
            } => wire_event_with(
                &session_id,
                "tool.completed",
                json!({
                    "turn_id": turn_id,
                    "call_id": call_id,
                    "name": name,
                    "status": status,
                    "duration_ms": duration_ms,
                    "preview": preview,
                }),
            ),
            TurnEvent::ClarifyRequested { .. } if matches!(clarify, WireClarify::Unavailable) => {
                continue;
            }
            TurnEvent::ClarifySettled { .. } if matches!(clarify, WireClarify::Unavailable) => {
                continue;
            }
            TurnEvent::ClarifyRequested {
                session_id: clarify_session_id,
                clarify_id,
                question,
                choices,
                multi_select,
                index,
                total,
                chat_id,
            } => wire_event_with(
                &session_id,
                "clarify.requested",
                json!({
                    "clarify_id": clarify_id,
                    "session_id": clarify_session_id,
                    "question": question,
                    "choices": choices,
                    "multi_select": multi_select,
                    "index": index,
                    "total": total,
                    "chat_id": chat_id,
                }),
            ),
            TurnEvent::ClarifySettled {
                clarify_id,
                reason,
                detail,
            } => wire_event_with(
                &session_id,
                "clarify.settled",
                json!({"clarify_id": clarify_id, "reason": reason, "detail": detail}),
            ),
            TurnEvent::Retrying {
                turn_id,
                attempt,
                max_attempts,
                delay_ms,
                reason,
            } => wire_event_with(
                &session_id,
                "retrying",
                json!({
                    "turn_id": turn_id,
                    "attempt": attempt,
                    "max_attempts": max_attempts,
                    "delay_ms": delay_ms,
                    "reason": reason,
                }),
            ),
            TurnEvent::Compaction {
                turn_id,
                phase,
                status,
                before_tokens,
                after_tokens,
                attempt,
                max_attempts,
                error,
            } => wire_event_with(
                &session_id,
                "compaction",
                json!({
                    "turn_id": turn_id,
                    "phase": phase,
                    "status": status,
                    "before_tokens": before_tokens,
                    "after_tokens": after_tokens,
                    "attempt": attempt,
                    "max_attempts": max_attempts,
                    "error": error,
                }),
            ),
            TurnEvent::Usage {
                turn_id,
                usage,
                estimated_cost_usd,
            } => wire_event_with(
                &session_id,
                "usage",
                json!({
                    "turn_id": turn_id,
                    "usage": usage,
                    "estimated_cost_usd": estimated_cost_usd,
                }),
            ),
            TurnEvent::Completed {
                turn_id,
                message_id,
                exit_reason,
                usage,
                estimated_cost_usd,
            } => wire_event_with(
                &session_id,
                "turn.completed",
                json!({
                    "turn_id": turn_id,
                    "message_id": message_id,
                    "exit_reason": exit_reason,
                    "usage": usage,
                    "estimated_cost_usd": estimated_cost_usd,
                }),
            ),
            TurnEvent::Interrupted { turn_id, reason } => wire_event_with(
                &session_id,
                "turn.interrupted",
                json!({"turn_id": turn_id, "reason": reason}),
            ),
            TurnEvent::Failed {
                turn_id,
                error,
                exit_reason,
            } => wire_event_with(
                &session_id,
                "turn.failed",
                json!({"turn_id": turn_id, "error": error, "exit_reason": exit_reason}),
            ),
        };
        if notice
            && let WireMsg::Event {
                data: Value::Object(map),
                ..
            } = &mut message
        {
            map.insert("notice".to_string(), Value::Bool(true));
        }
        if tx.send(message).is_err() {
            break;
        }
    }
}

pub(crate) fn wire_event_with(session_id: &str, event: &str, data: Value) -> WireMsg {
    wire_event(event, session_id, data)
}

pub(crate) fn wire_event(event: &str, session_id: &str, data: Value) -> WireMsg {
    let mut data = data;
    if let Value::Object(map) = &mut data {
        map.insert(
            "session_id".to_string(),
            Value::String(session_id.to_string()),
        );
    }
    WireMsg::Event {
        event: event.to_string(),
        data,
    }
}

pub(crate) fn send_result(tx: &UnboundedSender<WireMsg>, id: u64, result: Value) {
    let _ = tx.send(WireMsg::Response { id, result });
}

pub(crate) fn required_str<'a>(params: &'a Value, key: &str) -> Result<&'a str> {
    params
        .get(key)
        .and_then(Value::as_str)
        .with_context(|| format!("缺少参数 {key}"))
}

pub(crate) const MAX_MESSAGE_CHARS: usize = 4000;

pub(crate) fn message_payload(message: &MessageRow) -> Value {
    let (content, content_truncated) = truncate_chars(&message.content, MAX_MESSAGE_CHARS);
    let (tool_calls, tool_calls_truncated) = message
        .tool_calls
        .as_deref()
        .map(|calls| truncate_chars(calls, MAX_MESSAGE_CHARS))
        .map(|(calls, truncated)| (Some(calls), truncated))
        .unwrap_or((None, false));
    json!({
        "id": message.id,
        "role": message.role,
        "content": content,
        "tool_calls": tool_calls,
        "tool_call_id": message.tool_call_id,
        "name": message.name,
        "seq": message.seq,
        "created_at": message.created_at,
        "finish_reason": message.finish_reason,
        "tool_status": message.tool_status,
        "tool_duration_ms": message.tool_duration_ms,
        "has_attachments": message.attachments_json.is_some(),
        "truncated": content_truncated || tool_calls_truncated,
    })
}

pub(crate) fn truncate_chars(text: &str, max: usize) -> (String, bool) {
    if text.chars().count() <= max {
        return (text.to_string(), false);
    }
    (
        format!(
            "{}\n[truncated]",
            text.chars().take(max).collect::<String>()
        ),
        true,
    )
}
