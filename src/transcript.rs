use anyhow::{Context, Result};
use async_openai::types::chat::{
    ChatCompletionRequestMessage, ChatCompletionRequestToolMessageContent,
    ChatCompletionRequestUserMessageContent, ChatCompletionRequestUserMessageContentPart,
};
use std::collections::HashSet;
use std::path::Path;

use crate::provider::{
    ToolCall, assistant_message, assistant_tool_calls_message, system_message, tool_message,
    user_message, user_message_with_images,
};
use crate::store::MessageRow;

pub(crate) const MISSING_TOOL_RESULT_NOTICE: &str =
    "[pish 通知] 该工具调用在回合中断时没有返回结果；副作用未知，请先检查当前状态再重试。";

const ASSISTANT_SEPARATOR: &str = "[pish: previous assistant message]";
const SUMMARY_PREFIX: &str = "[Earlier conversation summary]\n";

#[derive(serde::Deserialize)]
struct StoredToolCall {
    id: String,
    #[serde(default)]
    name: String,
}

/// Rebuild the API message list from stored rows.
///
/// The stored history is the source of truth and is never mutated here. This
/// function only repairs the replay shape (orphan tool rows, missing tool
/// results, empty messages, role alternation) so every request with the same
/// input produces the same bytes — prompt prefixes stay stable.
pub(crate) fn build_api_messages(
    system_prompt: &str,
    history: &[MessageRow],
    request_hint: Option<&str>,
    attachments_dir: &Path,
) -> Result<Vec<ChatCompletionRequestMessage>> {
    let repaired = repair_sequence(history);

    let mut messages = Vec::with_capacity(repaired.len() + 1);
    messages.push(system_message(system_prompt));
    let mut last_visible_role: Option<&str> = None;
    for row in &repaired {
        match row.role.as_str() {
            "user" => {
                let mut content = row.content.clone();
                let images = match crate::attachments::load_images(
                    attachments_dir,
                    &row.session_id,
                    row.attachments_json.as_deref(),
                ) {
                    Ok(images) => images,
                    Err(err) => {
                        // A missing attachment must not break replay: tell the
                        // model the image existed and could not be loaded.
                        log::warn!("加载图片附件失败: {err:#}");
                        content.push_str(&format!("\n\n[image attachment unavailable: {err:#}]"));
                        Vec::new()
                    }
                };
                if images.is_empty() {
                    messages.push(user_message(&content));
                } else {
                    messages.push(user_message_with_images(&content, &images));
                }
                last_visible_role = Some("user");
            }
            "assistant" => {
                if let Some(raw) = &row.tool_calls {
                    let calls: Vec<ToolCall> =
                        serde_json::from_str(raw).context("解析历史 tool_calls 失败")?;
                    messages.push(assistant_tool_calls_message(&row.content, &calls));
                } else {
                    messages.push(assistant_message(&row.content));
                }
                last_visible_role = Some("assistant");
            }
            "tool" => {
                let id = row.tool_call_id.as_deref().unwrap_or("");
                messages.push(tool_message(id, &row.content));
                last_visible_role = Some("tool");
            }
            "summary" => {
                // Strict ChatML routes reject a system message in the middle of
                // the transcript. Use a normal role that alternates with the row
                // before the handoff.
                let role = if last_visible_role == Some("user") {
                    "assistant"
                } else {
                    "user"
                };
                let content = format!("{SUMMARY_PREFIX}{}", row.content);
                if role == "assistant" {
                    messages.push(assistant_message(&content));
                } else {
                    messages.push(user_message(&content));
                }
                last_visible_role = Some(role);
            }
            _ => {}
        }
    }

    if let Some(hint) = request_hint {
        append_request_hint(&mut messages, hint);
    }
    Ok(messages)
}

fn append_request_hint(messages: &mut [ChatCompletionRequestMessage], hint: &str) {
    let Some(last) = messages.last_mut() else {
        return;
    };
    match last {
        ChatCompletionRequestMessage::User(user) => match &mut user.content {
            ChatCompletionRequestUserMessageContent::Text(text) => {
                text.push_str("\n\n");
                text.push_str(hint);
            }
            ChatCompletionRequestUserMessageContent::Array(parts) => {
                if let Some(ChatCompletionRequestUserMessageContentPart::Text(part)) =
                    parts.iter_mut().find(|part| {
                        matches!(part, ChatCompletionRequestUserMessageContentPart::Text(_))
                    })
                {
                    part.text.push_str("\n\n");
                    part.text.push_str(hint);
                }
            }
        },
        ChatCompletionRequestMessage::Tool(tool) => {
            if let ChatCompletionRequestToolMessageContent::Text(text) = &mut tool.content {
                text.push_str("\n\n");
                text.push_str(hint);
            }
        }
        _ => {}
    }
}

/// Steps 1-4 of the rebuild: answers for every assistant tool call, no orphan
/// tool rows, no empty assistant rows, and legal role alternation.
fn repair_sequence(history: &[MessageRow]) -> Vec<MessageRow> {
    let mut sequenced: Vec<MessageRow> = Vec::with_capacity(history.len());
    let mut active: Vec<StoredToolCall> = Vec::new();
    let mut answered: HashSet<String> = HashSet::new();
    let session_id = history
        .first()
        .map(|row| row.session_id.clone())
        .unwrap_or_default();

    for row in history {
        match row.role.as_str() {
            "assistant" => {
                flush_missing_tool_results(&mut sequenced, &session_id, &active, &answered);
                active = parse_stored_calls(row.tool_calls.as_deref());
                answered.clear();
                sequenced.push(row.clone());
            }
            "tool" => {
                let id = row.tool_call_id.as_deref().unwrap_or("");
                let belongs = active.iter().any(|call| call.id == id);
                if belongs && answered.insert(id.to_string()) {
                    sequenced.push(row.clone());
                }
                // Orphan or duplicate tool rows are dropped from the API copy.
            }
            _ => {
                flush_missing_tool_results(&mut sequenced, &session_id, &active, &answered);
                active.clear();
                answered.clear();
                sequenced.push(row.clone());
            }
        }
    }
    flush_missing_tool_results(&mut sequenced, &session_id, &active, &answered);

    // Drop empty assistant rows: they carry no signal and break alternation.
    let sequenced: Vec<MessageRow> = sequenced
        .into_iter()
        .filter(|row| {
            !(row.role == "assistant" && row.content.trim().is_empty() && row.tool_calls.is_none())
        })
        .collect();

    merge_alternating_roles(sequenced, &session_id)
}

fn parse_stored_calls(raw: Option<&str>) -> Vec<StoredToolCall> {
    raw.and_then(|raw| serde_json::from_str::<Vec<StoredToolCall>>(raw).ok())
        .unwrap_or_default()
}

/// Whether a result of `tool` is already in the history in answered form, so the
/// model can still read it. Mirrors `repair_sequence`: a tool row only counts when
/// its call is active and this is its first answer.
pub(crate) fn answered_tool_result_visible(history: &[MessageRow], tool: &str) -> bool {
    let mut active: Vec<StoredToolCall> = Vec::new();
    let mut answered: HashSet<String> = HashSet::new();
    for row in history {
        match row.role.as_str() {
            "assistant" => {
                active = parse_stored_calls(row.tool_calls.as_deref());
                answered.clear();
            }
            "tool" => {
                let id = row.tool_call_id.as_deref().unwrap_or("");
                if active.iter().any(|call| call.id == id)
                    && answered.insert(id.to_string())
                    && row.name.as_deref() == Some(tool)
                {
                    return true;
                }
            }
            _ => {
                active.clear();
                answered.clear();
            }
        }
    }
    false
}

fn flush_missing_tool_results(
    out: &mut Vec<MessageRow>,
    session_id: &str,
    active: &[StoredToolCall],
    answered: &HashSet<String>,
) {
    for call in active {
        if answered.contains(&call.id) {
            continue;
        }
        out.push(MessageRow {
            id: format!("missing-{}", call.id),
            session_id: session_id.to_string(),
            role: "tool".to_string(),
            content: MISSING_TOOL_RESULT_NOTICE.to_string(),
            tool_calls: None,
            tool_call_id: Some(call.id.clone()),
            name: (!call.name.is_empty()).then(|| call.name.clone()),
            seq: 0,
            created_at: String::new(),
            finish_reason: None,
            tool_status: Some("unknown".to_string()),
            tool_duration_ms: None,
            attachments_json: None,
        });
    }
}

fn merge_alternating_roles(rows: Vec<MessageRow>, session_id: &str) -> Vec<MessageRow> {
    let mut out: Vec<MessageRow> = Vec::with_capacity(rows.len());
    for row in rows {
        if let Some(last) = out.last_mut() {
            if last.role == "user" && row.role == "user" {
                last.content = format!("{}\n\n{}", last.content, row.content);
                continue;
            }
            if last.role == "assistant" && row.role == "assistant" {
                if last.tool_calls.is_none() && row.tool_calls.is_none() {
                    last.content = format!("{}\n\n{}", last.content, row.content);
                    continue;
                }
                out.push(separator_row(session_id));
            }
        }
        out.push(row);
    }
    out
}

fn separator_row(session_id: &str) -> MessageRow {
    MessageRow {
        id: "assistant-separator".to_string(),
        session_id: session_id.to_string(),
        role: "user".to_string(),
        content: ASSISTANT_SEPARATOR.to_string(),
        tool_calls: None,
        tool_call_id: None,
        name: None,
        seq: 0,
        created_at: String::new(),
        finish_reason: None,
        tool_status: None,
        tool_duration_ms: None,
        attachments_json: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(seq: i64, role: &str, content: &str) -> MessageRow {
        MessageRow {
            id: format!("m{seq}"),
            session_id: "s".to_string(),
            role: role.to_string(),
            content: content.to_string(),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            seq,
            created_at: String::new(),
            finish_reason: None,
            tool_status: None,
            tool_duration_ms: None,
            attachments_json: None,
        }
    }

    fn assistant_calls(seq: i64, content: &str, calls: &[(&str, &str)]) -> MessageRow {
        let mut row = message(seq, "assistant", content);
        let calls = calls
            .iter()
            .map(|(id, name)| serde_json::json!({"id": id, "name": name, "arguments": "{}"}))
            .collect::<Vec<_>>();
        row.tool_calls = Some(serde_json::to_string(&calls).unwrap());
        row
    }

    fn tool(seq: i64, id: &str, content: &str) -> MessageRow {
        let mut row = message(seq, "tool", content);
        row.tool_call_id = Some(id.to_string());
        row
    }

    fn roles(messages: &[ChatCompletionRequestMessage]) -> Vec<&'static str> {
        messages
            .iter()
            .map(|message| match message {
                ChatCompletionRequestMessage::System(_) => "system",
                ChatCompletionRequestMessage::User(_) => "user",
                ChatCompletionRequestMessage::Assistant(_) => "assistant",
                ChatCompletionRequestMessage::Tool(_) => "tool",
                _ => "other",
            })
            .collect()
    }

    #[test]
    fn consecutive_users_merge() {
        let history = vec![
            message(1, "user", "first"),
            message(2, "user", "second"),
            message(3, "assistant", "ok"),
        ];
        let messages =
            build_api_messages("sys", &history, None, std::path::Path::new("unused")).unwrap();
        assert_eq!(roles(&messages), vec!["system", "user", "assistant"]);
        let ChatCompletionRequestMessage::User(user) = &messages[1] else {
            panic!("expected user");
        };
        let ChatCompletionRequestUserMessageContent::Text(text) = &user.content else {
            panic!("expected text");
        };
        assert_eq!(text, "first\n\nsecond");
    }

    #[test]
    fn missing_tool_results_are_synthesized() {
        let history = vec![
            message(1, "user", "read it"),
            assistant_calls(2, "", &[("call-1", "read_file"), ("call-2", "read_file")]),
            tool(3, "call-1", "content"),
            message(4, "assistant", "done"),
        ];
        let messages =
            build_api_messages("sys", &history, None, std::path::Path::new("unused")).unwrap();
        assert_eq!(
            roles(&messages),
            vec!["system", "user", "assistant", "tool", "tool", "assistant"]
        );
        let ChatCompletionRequestMessage::Tool(tool) = &messages[4] else {
            panic!("expected tool");
        };
        assert_eq!(tool.tool_call_id, "call-2");
        let ChatCompletionRequestToolMessageContent::Text(text) = &tool.content else {
            panic!("expected text");
        };
        assert_eq!(text, MISSING_TOOL_RESULT_NOTICE);
    }

    #[test]
    fn orphan_tool_rows_are_dropped() {
        let history = vec![
            message(1, "user", "hi"),
            tool(2, "call-ghost", "stale"),
            message(3, "assistant", "hello"),
        ];
        let messages =
            build_api_messages("sys", &history, None, std::path::Path::new("unused")).unwrap();
        assert_eq!(roles(&messages), vec!["system", "user", "assistant"]);
    }

    #[test]
    fn assistant_adjacency_gets_a_user_separator() {
        let history = vec![
            message(1, "user", "go"),
            assistant_calls(2, "calling", &[("call-1", "read_file")]),
            tool(3, "call-1", "content"),
            message(4, "assistant", "unsolicited"),
        ];
        let messages =
            build_api_messages("sys", &history, None, std::path::Path::new("unused")).unwrap();
        assert_eq!(
            roles(&messages),
            vec!["system", "user", "assistant", "tool", "assistant"],
            "the tool row already separates assistant messages"
        );

        // Two adjacent tool-call assistants are separated by their synthetic
        // tool results, which is the canonical ChatML order.
        let history = vec![
            message(1, "user", "go"),
            assistant_calls(2, "", &[("call-1", "read_file")]),
            assistant_calls(3, "", &[("call-2", "read_file")]),
        ];
        let messages =
            build_api_messages("sys", &history, None, std::path::Path::new("unused")).unwrap();
        assert_eq!(
            roles(&messages),
            vec!["system", "user", "assistant", "tool", "assistant", "tool"]
        );

        // A plain assistant followed by a tool-call assistant needs the fixed
        // user separator, because no tool row can sit there.
        let history = vec![
            message(1, "user", "go"),
            message(2, "assistant", "plain"),
            assistant_calls(3, "", &[("call-1", "read_file")]),
        ];
        let messages =
            build_api_messages("sys", &history, None, std::path::Path::new("unused")).unwrap();
        assert_eq!(
            roles(&messages),
            vec!["system", "user", "assistant", "user", "assistant", "tool"]
        );
        let ChatCompletionRequestMessage::User(user) = &messages[3] else {
            panic!("expected separator user");
        };
        let ChatCompletionRequestUserMessageContent::Text(text) = &user.content else {
            panic!("expected text");
        };
        assert_eq!(text, ASSISTANT_SEPARATOR);
    }

    #[test]
    fn summary_alternates_with_the_visible_role() {
        let history = vec![
            message(1, "user", "hi"),
            message(2, "assistant", "hello"),
            message(3, "summary", "we talked"),
            message(4, "assistant", "next"),
        ];
        let messages =
            build_api_messages("sys", &history, None, std::path::Path::new("unused")).unwrap();
        assert_eq!(
            roles(&messages),
            vec!["system", "user", "assistant", "user", "assistant"]
        );
        let ChatCompletionRequestMessage::User(user) = &messages[3] else {
            panic!("expected summary as user");
        };
        let ChatCompletionRequestUserMessageContent::Text(text) = &user.content else {
            panic!("expected text");
        };
        assert!(text.starts_with(SUMMARY_PREFIX));
    }

    fn attachments_dir_with_png(name: &str) -> (std::path::PathBuf, String) {
        let dir = std::env::temp_dir().join(format!("pish-transcript-{}", uuid::Uuid::new_v4()));
        let images = dir.join("s").join("images");
        std::fs::create_dir_all(&images).unwrap();
        let path = images.join(name);
        std::fs::write(&path, b"\x89PNG\r\n\x1a\nfake").unwrap();
        let json = serde_json::json!([{
            "mime": "image/png",
            "path": path.display().to_string(),
        }])
        .to_string();
        (dir, json)
    }

    #[test]
    fn images_replay_from_message_attachments() {
        let (dir, json) = attachments_dir_with_png("a.png");
        let mut row = message(1, "user", "look");
        row.attachments_json = Some(json);
        let history = vec![row, message(2, "assistant", "ok")];
        let messages = build_api_messages("sys", &history, None, &dir).unwrap();
        let ChatCompletionRequestMessage::User(user) = &messages[1] else {
            panic!("expected user");
        };
        let ChatCompletionRequestUserMessageContent::Array(parts) = &user.content else {
            panic!("expected multimodal content: {:?}", user.content);
        };
        assert!(
            parts.iter().any(|part| matches!(
                part,
                ChatCompletionRequestUserMessageContentPart::ImageUrl(_)
            )),
            "expected an image part"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_attachments_degrade_to_text() {
        let (dir, json) = attachments_dir_with_png("gone.png");
        std::fs::remove_file(
            serde_json::from_str::<serde_json::Value>(&json).unwrap()[0]["path"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        let mut row = message(1, "user", "look");
        row.attachments_json = Some(json);
        let messages = build_api_messages("sys", &[row], None, &dir).unwrap();
        let ChatCompletionRequestMessage::User(user) = &messages[1] else {
            panic!("expected user");
        };
        let ChatCompletionRequestUserMessageContent::Text(text) = &user.content else {
            panic!("expected text fallback");
        };
        assert!(text.contains("look"), "{text}");
        assert!(text.contains("image attachment unavailable"), "{text}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rebuild_is_byte_stable() {
        let history = vec![
            message(1, "user", "a"),
            message(2, "user", "b"),
            assistant_calls(
                3,
                "call",
                &[("call-1", "read_file"), ("call-2", "read_file")],
            ),
            tool(4, "call-1", "x"),
            tool(5, "orphan", "y"),
            message(6, "summary", "s"),
            message(7, "assistant", "done"),
        ];
        let first = build_api_messages(
            "sys",
            &history,
            Some("hint"),
            std::path::Path::new("unused"),
        )
        .unwrap();
        let second = build_api_messages(
            "sys",
            &history,
            Some("hint"),
            std::path::Path::new("unused"),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_string(&first).unwrap(),
            serde_json::to_string(&second).unwrap()
        );
    }
}
