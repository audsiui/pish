use anyhow::{Context, Result};
use async_openai::types::chat::{
    ChatCompletionRequestMessage, ChatCompletionRequestToolMessageContent,
    ChatCompletionRequestUserMessageContent, ChatCompletionRequestUserMessageContentPart,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::attachments::ImageReplayPlan;
use crate::provider::{
    ToolCall, assistant_message, assistant_tool_calls_message, system_message, tool_message,
    user_message, user_message_with_image_refs,
};
use crate::store::MessageRow;
use crate::turn::ImageData;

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
///
/// Images follow `replay`: only the slots it selects are sent as pixels, and
/// each one must already be loaded into `images` (keyed by message id). Every
/// other image is a text marker, so a long session replays a bounded number of
/// pictures instead of re-uploading its whole past on every request.
pub(crate) fn build_api_messages(
    system_prompt: &str,
    history: &[MessageRow],
    request_hint: Option<&str>,
    images: &HashMap<String, Arc<Vec<ImageData>>>,
    replay: ImageReplayPlan,
) -> Result<Vec<ChatCompletionRequestMessage>> {
    let repaired = repair_sequence(history);

    let mut messages = Vec::with_capacity(repaired.len() + 1);
    messages.push(system_message(system_prompt));
    let mut last_visible_role: Option<&str> = None;
    let mut slot = 0usize;
    for row in &repaired {
        match row.role.as_str() {
            "user" => {
                let mut content = row.content.clone();
                let mut attached: Vec<&ImageData> = Vec::new();
                let stored =
                    crate::attachments::parse_stored_images(row.attachments_json.as_deref());
                for (index, item) in stored.iter().enumerate() {
                    let replayable = replay.should_replay(slot);
                    slot += 1;
                    if !replayable {
                        content.push_str("\n\n");
                        content.push_str(&item.marker());
                        continue;
                    }
                    match images.get(&row.id).and_then(|list| list.get(index)) {
                        Some(image) => attached.push(image),
                        None => {
                            // The plan asked for these pixels and they are not
                            // there: say so instead of silently dropping the
                            // image from the model's view of the history.
                            log::warn!("图片附件 {} 无法回放（缺失或损坏）", row.id);
                            content.push_str(&format!(
                                "\n\n[image attachment unavailable: {}]",
                                item.reference()
                            ));
                        }
                    }
                }
                if attached.is_empty() {
                    messages.push(user_message(&content));
                } else {
                    messages.push(user_message_with_image_refs(&content, &attached));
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
pub(crate) fn repair_sequence(history: &[MessageRow]) -> Vec<MessageRow> {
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
    // A provider can repeat one call id in a single assistant turn; the model
    // needs one notice for it, not one per repetition.
    let mut seen: HashSet<&str> = answered.iter().map(String::as_str).collect();
    for call in active {
        if !seen.insert(call.id.as_str()) {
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
            rough_text_tokens: Some(crate::compress::estimate_message_rough(
                "tool",
                MISSING_TOOL_RESULT_NOTICE,
                None,
            ) as i64),
            image_count: 0,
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
        ..MessageRow::default()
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
            ..MessageRow::default()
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

    fn no_images() -> HashMap<String, Arc<Vec<ImageData>>> {
        HashMap::new()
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
        let messages = build_api_messages(
            "sys",
            &history,
            None,
            &no_images(),
            ImageReplayPlan::new(0, 0),
        )
        .unwrap();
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
        let messages = build_api_messages(
            "sys",
            &history,
            None,
            &no_images(),
            ImageReplayPlan::new(0, 0),
        )
        .unwrap();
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
        let messages = build_api_messages(
            "sys",
            &history,
            None,
            &no_images(),
            ImageReplayPlan::new(0, 0),
        )
        .unwrap();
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
        let messages = build_api_messages(
            "sys",
            &history,
            None,
            &no_images(),
            ImageReplayPlan::new(0, 0),
        )
        .unwrap();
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
        let messages = build_api_messages(
            "sys",
            &history,
            None,
            &no_images(),
            ImageReplayPlan::new(0, 0),
        )
        .unwrap();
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
        let messages = build_api_messages(
            "sys",
            &history,
            None,
            &no_images(),
            ImageReplayPlan::new(0, 0),
        )
        .unwrap();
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
        let messages = build_api_messages(
            "sys",
            &history,
            None,
            &no_images(),
            ImageReplayPlan::new(0, 0),
        )
        .unwrap();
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

    fn image_row(seq: i64, count: usize) -> MessageRow {
        let mut row = message(seq, "user", "look");
        let stored = (0..count)
            .map(|index| {
                serde_json::json!({
                    "mime": "image/png",
                    "sha256": format!("{index:064x}"),
                    "bytes": 4,
                })
            })
            .collect::<Vec<_>>();
        row.attachments_json = Some(serde_json::to_string(&stored).unwrap());
        row
    }

    fn image_map(row: &MessageRow, count: usize) -> HashMap<String, Arc<Vec<ImageData>>> {
        let images = (0..count)
            .map(|index| ImageData {
                mime: "image/png".to_string(),
                data: vec![index as u8; 4],
            })
            .collect::<Vec<_>>();
        let mut map = HashMap::new();
        map.insert(row.id.clone(), Arc::new(images));
        map
    }

    fn image_parts(messages: &[ChatCompletionRequestMessage]) -> usize {
        messages
            .iter()
            .filter_map(|message| match message {
                ChatCompletionRequestMessage::User(user) => Some(&user.content),
                _ => None,
            })
            .map(|content| match content {
                ChatCompletionRequestUserMessageContent::Array(parts) => parts
                    .iter()
                    .filter(|part| {
                        matches!(
                            part,
                            ChatCompletionRequestUserMessageContentPart::ImageUrl(_)
                        )
                    })
                    .count(),
                _ => 0,
            })
            .sum()
    }

    #[test]
    fn images_replay_from_message_attachments() {
        let row = image_row(1, 1);
        let history = vec![row.clone(), message(2, "assistant", "ok")];
        let messages = build_api_messages(
            "sys",
            &history,
            None,
            &image_map(&row, 1),
            ImageReplayPlan::new(1, 3),
        )
        .unwrap();
        assert_eq!(image_parts(&messages), 1);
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
    }

    #[test]
    fn a_long_history_replays_only_the_newest_images() {
        let mut history = Vec::new();
        for index in 0..300 {
            history.push(image_row(index as i64 + 1, 1));
            history.push(message(index as i64 + 1, "assistant", "ok"));
        }
        let plan = ImageReplayPlan::new(300, 3);
        let mut images = HashMap::new();
        for row in &history[297..] {
            images.extend(image_map(row, 1));
        }
        let messages = build_api_messages("sys", &history, None, &images, plan).unwrap();
        assert_eq!(image_parts(&messages), 3);
        let markers = messages
            .iter()
            .filter_map(|message| match message {
                ChatCompletionRequestMessage::User(user) => Some(&user.content),
                _ => None,
            })
            .filter_map(|content| match content {
                ChatCompletionRequestUserMessageContent::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .filter(|text| text.contains("[image attached: sha256:"))
            .count();
        assert_eq!(markers, 297);
    }

    #[test]
    fn missing_attachments_degrade_to_text() {
        let row = image_row(1, 1);
        let messages = build_api_messages(
            "sys",
            std::slice::from_ref(&row),
            None,
            &HashMap::new(),
            ImageReplayPlan::new(1, 3),
        )
        .unwrap();
        let ChatCompletionRequestMessage::User(user) = &messages[1] else {
            panic!("expected user");
        };
        let ChatCompletionRequestUserMessageContent::Text(text) = &user.content else {
            panic!("expected text fallback");
        };
        assert!(text.contains("look"), "{text}");
        assert!(text.contains("image attachment unavailable"), "{text}");
    }

    #[test]
    fn markers_replace_images_outside_the_replay_window() {
        let row = image_row(1, 1);
        let messages = build_api_messages(
            "sys",
            std::slice::from_ref(&row),
            None,
            &image_map(&row, 1),
            ImageReplayPlan::new(0, 0),
        )
        .unwrap();
        assert_eq!(image_parts(&messages), 0);
        let ChatCompletionRequestMessage::User(user) = &messages[1] else {
            panic!("expected user");
        };
        let ChatCompletionRequestUserMessageContent::Text(text) = &user.content else {
            panic!("expected marker text");
        };
        assert!(text.contains("[image attached: sha256:"), "{text}");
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
            &no_images(),
            ImageReplayPlan::new(0, 0),
        )
        .unwrap();
        let second = build_api_messages(
            "sys",
            &history,
            Some("hint"),
            &no_images(),
            ImageReplayPlan::new(0, 0),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_string(&first).unwrap(),
            serde_json::to_string(&second).unwrap()
        );
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use proptest::prelude::*;

    #[derive(Debug, Clone)]
    struct Spec {
        role: usize,
        content: String,
        calls: Vec<String>,
        answer: Option<String>,
    }

    fn spec() -> impl Strategy<Value = Spec> {
        (
            0usize..4,
            "[a-z ]{0,12}",
            proptest::collection::vec("[a-z]{1,4}", 0..3),
            proptest::option::of("[a-z]{1,4}"),
        )
            .prop_map(|(role, content, calls, answer)| Spec {
                role,
                content,
                calls,
                answer,
            })
    }

    fn rows(specs: &[Spec]) -> Vec<MessageRow> {
        specs
            .iter()
            .enumerate()
            .map(|(index, spec)| {
                let role = ["user", "assistant", "tool", "summary"][spec.role % 4];
                let mut row = MessageRow {
                    id: format!("m{index}"),
                    session_id: "s".into(),
                    role: role.into(),
                    content: spec.content.clone(),
                    seq: index as i64,
                    ..MessageRow::default()
                };
                if role == "assistant" && !spec.calls.is_empty() {
                    let calls = spec
                        .calls
                        .iter()
                        .map(|id| {
                            serde_json::json!({"id": id, "name": "read_file", "arguments": "{}"})
                        })
                        .collect::<Vec<_>>();
                    row.tool_calls = Some(serde_json::to_string(&calls).unwrap());
                }
                if role == "tool" {
                    row.tool_call_id = spec.answer.clone();
                }
                row
            })
            .collect()
    }

    /// Every tool row in the repaired sequence answers a call of the assistant
    /// row directly above its group, exactly once.
    fn assert_paired(repaired: &[MessageRow]) {
        let mut active: Vec<String> = Vec::new();
        let mut answered: HashSet<String> = HashSet::new();
        for row in repaired {
            match row.role.as_str() {
                "assistant" => {
                    active = parse_stored_calls(row.tool_calls.as_deref())
                        .into_iter()
                        .map(|call| call.id)
                        .collect();
                    answered.clear();
                }
                "tool" => {
                    let id = row.tool_call_id.clone().unwrap_or_default();
                    assert!(active.contains(&id), "orphan tool row {id} in {repaired:?}");
                    assert!(answered.insert(id), "duplicate answer in {repaired:?}");
                }
                _ => {
                    for call in &active {
                        assert!(
                            answered.contains(call),
                            "call {call} has no result before the role switch"
                        );
                    }
                    active.clear();
                    answered.clear();
                }
            }
        }
    }

    fn assert_alternating(repaired: &[MessageRow]) {
        for pair in repaired.windows(2) {
            assert!(
                !(pair[0].role == "user" && pair[1].role == "user"),
                "consecutive user rows survived: {repaired:?}"
            );
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 96, ..ProptestConfig::default() })]

        /// INV-TRANSCRIPT-2 / B05: no orphan tool rows, every call answered.
        #[test]
        fn repair_pairs_every_tool_result(specs in proptest::collection::vec(spec(), 1..12)) {
            let history = rows(&specs);
            let repaired = repair_sequence(&history);
            assert_paired(&repaired);
            assert_alternating(&repaired);
        }

        /// INV-TRANSCRIPT-1: repairing an already repaired sequence changes nothing.
        #[test]
        fn repair_is_idempotent(specs in proptest::collection::vec(spec(), 1..12)) {
            let history = rows(&specs);
            let once = repair_sequence(&history);
            let twice = repair_sequence(&once);
            assert_eq!(
                serde_json::to_string(&once).unwrap(),
                serde_json::to_string(&twice).unwrap()
            );
        }

        /// INV-TRANSCRIPT-3: the same history always rebuilds the same bytes.
        #[test]
        fn rebuild_is_deterministic(specs in proptest::collection::vec(spec(), 1..12)) {
            let history = rows(&specs);
            let images = HashMap::new();
            let plan = ImageReplayPlan::new(0, 0);
            let first = build_api_messages("sys", &history, Some("hint"), &images, plan).unwrap();
            let second = build_api_messages("sys", &history, Some("hint"), &images, plan).unwrap();
            assert_eq!(
                serde_json::to_string(&first).unwrap(),
                serde_json::to_string(&second).unwrap()
            );
            // A summary never becomes a system row in the middle.
            let roles = first
                .iter()
                .skip(1)
                .map(|message| matches!(message, ChatCompletionRequestMessage::System(_)))
                .collect::<Vec<_>>();
            assert!(!roles.iter().any(|is_system| *is_system));
        }
    }
}
