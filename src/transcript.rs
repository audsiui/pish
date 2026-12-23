use anyhow::Result;
use openai_dive::v1::resources::chat::{
    ChatMessage, ChatMessageContent, ChatMessageContentPart, ChatMessageTextContentPart,
};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::attachments::{ImageReplayPlan, ReplayImage};
use crate::provider::{
    ToolCall, assistant_message, assistant_tool_calls_message, system_message, tool_message,
    user_message, user_message_with_image_urls,
};
use crate::reasoning::ReasoningCarrier;
use crate::store::MessageRow;
#[cfg(test)]
use crate::turn::ImageData;

pub(crate) const MISSING_TOOL_RESULT_NOTICE: &str =
    "[pish 通知] 该工具调用在回合中断时没有返回结果；副作用未知，请先检查当前状态再重试。";

const ASSISTANT_SEPARATOR: &str = "[pish: previous assistant message]";
const SUMMARY_PREFIX: &str = "[Earlier conversation summary]\n";

/// Parsed `tool_calls` per message id. Every row is parsed once when it enters
/// the session (load or write), so a turn's request rebuild never re-parses the
/// whole transcript. The `Err` case preserves `build_api_messages`' hard error
/// on malformed stored JSON.
pub(crate) type ToolCallCache = HashMap<String, Arc<ParseCalls>>;

pub(crate) type ParseCalls = std::result::Result<Vec<ToolCall>, String>;

/// Parse one stored `tool_calls` value. `None` means the row never had calls.
pub(crate) fn parse_tool_calls(raw: Option<&str>) -> ParseCalls {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    #[cfg(test)]
    crate::perf::bump_tool_call_parse();
    serde_json::from_str::<Vec<ToolCall>>(raw).map_err(|err| err.to_string())
}

/// Cache hit borrows; a miss parses for compatibility with callers that build
/// rows by hand (tests, Kani proofs).
pub(crate) fn calls_for<'a>(cache: &'a ToolCallCache, row: &'a MessageRow) -> Cow<'a, ParseCalls> {
    match cache.get(&row.id) {
        Some(calls) => Cow::Borrowed(calls.as_ref()),
        None => Cow::Owned(parse_tool_calls(row.tool_calls.as_deref())),
    }
}

fn reasoning_carrier(row: &MessageRow) -> Option<ReasoningCarrier> {
    row.reasoning_carrier
        .as_deref()
        .and_then(ReasoningCarrier::parse)
}

fn fill_call_ids(cache: &ToolCallCache, row: &MessageRow, out: &mut Vec<String>) {
    out.clear();
    if let Ok(calls) = calls_for(cache, row).as_ref() {
        out.extend(calls.iter().map(|call| call.id.clone()));
    }
}

fn call_ids(cache: &ToolCallCache, row: &MessageRow) -> Vec<String> {
    let mut out = Vec::new();
    fill_call_ids(cache, row, &mut out);
    out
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
#[cfg(test)]
pub(crate) fn build_api_messages(
    system_prompt: &str,
    history: &[Arc<MessageRow>],
    request_hint: Option<&str>,
    images: &HashMap<String, Arc<Vec<ReplayImage>>>,
    replay: ImageReplayPlan,
    calls: &ToolCallCache,
) -> Result<Vec<ChatMessage>> {
    let repaired = repair_sequence(history, calls);
    build_repaired_api_messages(
        system_prompt,
        repaired.as_ref(),
        request_hint,
        images,
        replay,
        calls,
    )
}

/// Rebuild the API message list for a history already passed through
/// [`repair_sequence`], avoiding a second dry-run scan of the transcript.
pub(crate) fn build_repaired_api_messages(
    system_prompt: &str,
    repaired: &[Arc<MessageRow>],
    request_hint: Option<&str>,
    images: &HashMap<String, Arc<Vec<ReplayImage>>>,
    replay: ImageReplayPlan,
    calls: &ToolCallCache,
) -> Result<Vec<ChatMessage>> {
    let mut messages = Vec::with_capacity(repaired.len() + 1 + usize::from(request_hint.is_some()));
    messages.push(system_message(system_prompt));
    let mut last_visible_role: Option<&str> = None;
    let mut pending_summary: Option<String> = None;
    let mut slot = 0usize;
    for (index, row) in repaired.iter().enumerate() {
        #[cfg(test)]
        crate::perf::bump_api_message_build();
        match row.role.as_str() {
            "user" => {
                let mut content = row.content.clone();
                let files = crate::attachments::parse_stored_files(row.files_json.as_deref());
                let stored =
                    crate::attachments::parse_stored_images(row.attachments_json.as_deref());
                if content.trim().is_empty() && (!files.is_empty() || !stored.is_empty()) {
                    content.push_str(crate::attachments::ATTACHMENT_ONLY_TEXT);
                }
                for file in &files {
                    if file.is_image() {
                        continue;
                    }
                    let path = file.path.as_deref().unwrap_or(&file.id);
                    content.push_str(&format!(
                        "\n\n[Attached file: {} (path: {})]",
                        file.name, path
                    ));
                }
                let mut attached: Vec<&str> = Vec::new();
                for (index, item) in stored.iter().enumerate() {
                    let replayable = replay.should_replay(slot);
                    slot += 1;
                    if !replayable {
                        content.push_str("\n\n");
                        content.push_str(&item.marker());
                        continue;
                    }
                    match images.get(&row.id).and_then(|list| list.get(index)) {
                        Some(image) => attached.push(image.data_url.as_str()),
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
                    messages.push(user_message_with_image_urls(&content, &attached));
                }
                last_visible_role = Some("user");
            }
            "assistant" => {
                let mut content = row.content.clone();
                if let Some(summary) = pending_summary.take() {
                    content = if content.trim().is_empty() {
                        summary
                    } else {
                        format!("{summary}\n\n{content}")
                    };
                }
                if row.tool_calls.is_some() {
                    let parsed = calls_for(calls, row);
                    let parsed = parsed
                        .as_ref()
                        .as_ref()
                        .map_err(|err| anyhow::anyhow!("解析历史 tool_calls 失败: {err}"))?;
                    messages.push(assistant_tool_calls_message(
                        &content,
                        parsed,
                        row.reasoning_content.as_deref(),
                        reasoning_carrier(row),
                    ));
                } else {
                    messages.push(assistant_message(
                        &content,
                        row.reasoning_content.as_deref(),
                        reasoning_carrier(row),
                    ));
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
                let summary = format!("{SUMMARY_PREFIX}{}", row.content);
                if last_visible_role == Some("user")
                    && repaired
                        .get(index + 1)
                        .is_some_and(|next| next.role == "assistant")
                {
                    // A summary written between a user turn and the answer to
                    // it would become a second assistant row. The answer
                    // absorbs it instead, keeping the alternation intact.
                    pending_summary = Some(summary);
                    continue;
                }
                let role = if last_visible_role == Some("user") {
                    "assistant"
                } else {
                    "user"
                };
                if role == "assistant" {
                    messages.push(assistant_message(&summary, None, None));
                } else {
                    messages.push(user_message(&summary));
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

fn append_request_hint(messages: &mut Vec<ChatMessage>, hint: &str) {
    if hint.is_empty() {
        return;
    }
    // Merge only into a trailing user turn. Anything else — a tool result or an
    // assistant answer — is stored history the next request must replay
    // byte-identically, so the hint goes after it as its own user message
    // instead of rewriting the last real row.
    let merged = match messages.last_mut() {
        Some(ChatMessage::User { content, .. }) => match content {
            ChatMessageContent::Text(text) => {
                text.push_str("\n\n");
                text.push_str(hint);
                true
            }
            ChatMessageContent::ContentPart(parts) => {
                match parts
                    .iter_mut()
                    .find(|part| matches!(part, ChatMessageContentPart::Text(_)))
                {
                    Some(ChatMessageContentPart::Text(part)) => {
                        part.text.push_str("\n\n");
                        part.text.push_str(hint);
                    }
                    _ => parts.push(ChatMessageContentPart::Text(ChatMessageTextContentPart {
                        r#type: "text".to_string(),
                        text: hint.to_string(),
                    })),
                }
                true
            }
            ChatMessageContent::None => {
                *content = ChatMessageContent::Text(hint.to_string());
                true
            }
        },
        _ => false,
    };
    if !merged {
        messages.push(user_message(hint));
    }
}

/// Steps 1-4 of the rebuild: answers for every assistant tool call, no orphan
/// tool rows, no empty assistant rows, and legal role alternation.
///
/// The common case returns the input borrowed: `needs_repair` is a dry run of
/// the same state machine, so a healthy transcript costs no row clone and no
/// content copy. A proptest asserts both paths agree.
pub(crate) fn repair_sequence<'a>(
    history: &'a [Arc<MessageRow>],
    cache: &ToolCallCache,
) -> Cow<'a, [Arc<MessageRow>]> {
    if !needs_repair(history, cache) {
        return Cow::Borrowed(history);
    }
    Cow::Owned(repair_owned(history, cache))
}

/// Dry-run equivalent of `repair_owned`: true when the repaired sequence would
/// differ from the input (any row added, dropped, merged or separated).
pub(crate) fn needs_repair(history: &[Arc<MessageRow>], cache: &ToolCallCache) -> bool {
    fn unanswered(active: &[String], answered: &HashSet<String>) -> bool {
        active.iter().any(|id| !answered.contains(id))
    }

    let mut active: Vec<String> = Vec::new();
    let mut answered: HashSet<String> = HashSet::new();
    let mut previous_role: Option<&str> = None;

    for row in history {
        if previous_role == Some(row.role.as_str())
            && matches!(row.role.as_str(), "user" | "assistant")
        {
            return true;
        }
        previous_role = Some(row.role.as_str());
        match row.role.as_str() {
            "assistant" => {
                if unanswered(&active, &answered) {
                    return true;
                }
                if row.content.trim().is_empty() && row.tool_calls.is_none() {
                    return true;
                }
                fill_call_ids(cache, row, &mut active);
                answered.clear();
            }
            "tool" => {
                let id = row.tool_call_id.as_deref().unwrap_or("");
                if !active.iter().any(|candidate| candidate == id)
                    || !answered.insert(id.to_string())
                {
                    return true;
                }
            }
            _ => {
                if unanswered(&active, &answered) {
                    return true;
                }
                active.clear();
                answered.clear();
            }
        }
    }
    unanswered(&active, &answered)
}

fn repair_owned(history: &[Arc<MessageRow>], cache: &ToolCallCache) -> Vec<Arc<MessageRow>> {
    let mut sequenced: Vec<Arc<MessageRow>> = Vec::with_capacity(history.len());
    let mut active: Vec<String> = Vec::new();
    let mut answered: HashSet<String> = HashSet::new();
    let session_id = history
        .first()
        .map(|row| row.session_id.clone())
        .unwrap_or_default();

    for row in history {
        match row.role.as_str() {
            "assistant" => {
                flush_missing_tool_results(&mut sequenced, &session_id, &active, &answered);
                active = call_ids(cache, row);
                answered.clear();
                sequenced.push(row.clone());
            }
            "tool" => {
                let id = row.tool_call_id.as_deref().unwrap_or("");
                let belongs = active.iter().any(|candidate| candidate == id);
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
    let sequenced: Vec<Arc<MessageRow>> = sequenced
        .into_iter()
        .filter(|row| {
            !(row.role == "assistant" && row.content.trim().is_empty() && row.tool_calls.is_none())
        })
        .collect();

    merge_alternating_roles(sequenced, &session_id)
}

/// Whether a result of `tool` is already in the history in answered form, so the
/// model can still read it. Mirrors `repair_sequence`: a tool row only counts when
/// its call is active and this is its first answer.
pub(crate) fn answered_tool_result_visible(
    history: &[Arc<MessageRow>],
    tool: &str,
    cache: &ToolCallCache,
) -> bool {
    let mut active: Vec<String> = Vec::new();
    let mut answered: HashSet<String> = HashSet::new();
    for row in history {
        match row.role.as_str() {
            "assistant" => {
                active = call_ids(cache, row);
                answered.clear();
            }
            "tool" => {
                let id = row.tool_call_id.as_deref().unwrap_or("");
                if active.iter().any(|candidate| candidate == id)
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
    out: &mut Vec<Arc<MessageRow>>,
    session_id: &str,
    active: &[String],
    answered: &HashSet<String>,
) {
    // A provider can repeat one call id in a single assistant turn; the model
    // needs one notice for it, not one per repetition.
    let mut seen: HashSet<&str> = answered.iter().map(String::as_str).collect();
    for id in active {
        if !seen.insert(id.as_str()) {
            continue;
        }
        out.push(Arc::new(MessageRow {
            id: format!("missing-{id}"),
            session_id: session_id.to_string(),
            role: "tool".to_string(),
            content: MISSING_TOOL_RESULT_NOTICE.to_string(),
            tool_calls: None,
            tool_call_id: Some(id.clone()),
            name: None,
            seq: 0,
            created_at: String::new(),
            finish_reason: None,
            tool_status: Some("unknown".to_string()),
            tool_duration_ms: None,
            attachments_json: None,
            reasoning_content: None,
            reasoning_carrier: None,
            rough_text_tokens: Some(crate::compress::estimate_message_rough(
                "tool",
                MISSING_TOOL_RESULT_NOTICE,
                None,
            ) as i64),
            image_count: 0,
            is_preset: false,
            files_json: None,
        }));
    }
}

fn merge_alternating_roles(rows: Vec<Arc<MessageRow>>, session_id: &str) -> Vec<Arc<MessageRow>> {
    let mut out: Vec<Arc<MessageRow>> = Vec::with_capacity(rows.len());
    for row in rows {
        if let Some(last) = out.last_mut() {
            if last.role == "user" && row.role == "user" {
                #[cfg(test)]
                crate::perf::bump_history_content_copy();
                let merged = Arc::make_mut(last);
                merged.content = format!("{}\n\n{}", merged.content, row.content);
                merged.attachments_json = crate::attachments::merge_stored_images(
                    merged.attachments_json.as_deref(),
                    row.attachments_json.as_deref(),
                );
                merged.image_count =
                    crate::attachments::count_images(merged.attachments_json.as_deref()) as i64;
                merged.files_json = crate::attachments::merge_stored_files(
                    merged.files_json.as_deref(),
                    row.files_json.as_deref(),
                );
                merged.rough_text_tokens = Some(crate::compress::estimate_message_rough(
                    "user",
                    &merged.content,
                    None,
                ) as i64);
                continue;
            }
            if last.role == "assistant" && row.role == "assistant" {
                if last.tool_calls.is_none() && row.tool_calls.is_none() {
                    #[cfg(test)]
                    crate::perf::bump_history_content_copy();
                    let merged = Arc::make_mut(last);
                    merged.content = format!("{}\n\n{}", merged.content, row.content);
                    merged.files_json = crate::attachments::merge_stored_files(
                        merged.files_json.as_deref(),
                        row.files_json.as_deref(),
                    );
                    merged.rough_text_tokens = Some(crate::compress::estimate_message_rough(
                        "assistant",
                        &merged.content,
                        None,
                    ) as i64);
                    continue;
                }
                out.push(separator_row(session_id));
            }
        }
        out.push(row);
    }
    out
}

fn separator_row(session_id: &str) -> Arc<MessageRow> {
    Arc::new(MessageRow {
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
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache() -> ToolCallCache {
        ToolCallCache::new()
    }

    fn raw_message(seq: i64, role: &str, content: &str) -> MessageRow {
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

    fn message(seq: i64, role: &str, content: &str) -> Arc<MessageRow> {
        Arc::new(raw_message(seq, role, content))
    }

    fn assistant_calls(seq: i64, content: &str, calls: &[(&str, &str)]) -> Arc<MessageRow> {
        let mut row = raw_message(seq, "assistant", content);
        let calls = calls
            .iter()
            .map(|(id, name)| serde_json::json!({"id": id, "name": name, "arguments": "{}"}))
            .collect::<Vec<_>>();
        row.tool_calls = Some(serde_json::to_string(&calls).unwrap());
        Arc::new(row)
    }

    fn tool(seq: i64, id: &str, content: &str) -> Arc<MessageRow> {
        let mut row = raw_message(seq, "tool", content);
        row.tool_call_id = Some(id.to_string());
        Arc::new(row)
    }

    fn no_images() -> HashMap<String, Arc<Vec<ReplayImage>>> {
        HashMap::new()
    }

    fn roles(messages: &[ChatMessage]) -> Vec<&'static str> {
        messages
            .iter()
            .map(|message| match message {
                ChatMessage::System { .. } => "system",
                ChatMessage::User { .. } => "user",
                ChatMessage::Assistant { .. } => "assistant",
                ChatMessage::Tool { .. } => "tool",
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
            &cache(),
        )
        .unwrap();
        assert_eq!(roles(&messages), vec!["system", "user", "assistant"]);
        let ChatMessage::User { content, .. } = &messages[1] else {
            panic!("expected user");
        };
        let ChatMessageContent::Text(text) = content else {
            panic!("expected text");
        };
        assert_eq!(text, "first\n\nsecond");
    }

    #[test]
    fn hint_after_a_tool_is_a_separate_user_message() {
        let history = vec![
            message(1, "user", "ask"),
            assistant_calls(2, "", &[("call-1", "read_file")]),
            tool(3, "call-1", "big result"),
        ];
        let messages = build_api_messages(
            "sys",
            &history,
            Some("hint"),
            &no_images(),
            ImageReplayPlan::new(0, 0),
            &cache(),
        )
        .unwrap();
        assert_eq!(
            roles(&messages),
            vec!["system", "user", "assistant", "tool", "user"]
        );
        let value = serde_json::to_value(&messages).unwrap();
        assert_eq!(
            value[3]["content"],
            serde_json::json!("big result"),
            "the stored tool result must stay unchanged"
        );
        assert_eq!(value[4]["role"], serde_json::json!("user"));
        assert_eq!(value[4]["content"], serde_json::json!("hint"));
    }

    #[test]
    fn hint_after_a_user_stays_on_that_user_message() {
        let history = vec![message(1, "user", "ask")];
        let messages = build_api_messages(
            "sys",
            &history,
            Some("hint"),
            &no_images(),
            ImageReplayPlan::new(0, 0),
            &cache(),
        )
        .unwrap();
        assert_eq!(roles(&messages), vec!["system", "user"]);
        let value = serde_json::to_value(&messages).unwrap();
        assert_eq!(value[1]["content"], serde_json::json!("ask\n\nhint"));
    }

    #[test]
    fn hint_after_an_assistant_is_a_separate_user_message() {
        let history = vec![message(1, "user", "ask"), message(2, "assistant", "done")];
        let messages = build_api_messages(
            "sys",
            &history,
            Some("hint"),
            &no_images(),
            ImageReplayPlan::new(0, 0),
            &cache(),
        )
        .unwrap();
        assert_eq!(
            roles(&messages),
            vec!["system", "user", "assistant", "user"]
        );
        let value = serde_json::to_value(&messages).unwrap();
        assert_eq!(value[3]["role"], serde_json::json!("user"));
        assert_eq!(value[3]["content"], serde_json::json!("hint"));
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
            &cache(),
        )
        .unwrap();
        assert_eq!(
            roles(&messages),
            vec!["system", "user", "assistant", "tool", "tool", "assistant"]
        );
        let ChatMessage::Tool {
            content,
            tool_call_id,
            ..
        } = &messages[4]
        else {
            panic!("expected tool");
        };
        assert_eq!(tool_call_id, "call-2");
        let ChatMessageContent::Text(text) = content else {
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
            &cache(),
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
            &cache(),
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
            &cache(),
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
            &cache(),
        )
        .unwrap();
        assert_eq!(
            roles(&messages),
            vec!["system", "user", "assistant", "user", "assistant", "tool"]
        );
        let ChatMessage::User { content, .. } = &messages[3] else {
            panic!("expected separator user");
        };
        let ChatMessageContent::Text(text) = content else {
            panic!("expected text");
        };
        assert_eq!(text, ASSISTANT_SEPARATOR);
    }

    #[test]
    fn summary_between_user_and_assistant_merges_forward() {
        let history = vec![
            message(1, "user", "hi"),
            message(2, "summary", "we talked"),
            message(3, "assistant", "next"),
        ];
        let messages = build_api_messages(
            "sys",
            &history,
            None,
            &no_images(),
            ImageReplayPlan::new(0, 0),
            &cache(),
        )
        .unwrap();
        assert_eq!(roles(&messages), vec!["system", "user", "assistant"]);
        let ChatMessage::Assistant { content, .. } = &messages[2] else {
            panic!("expected assistant");
        };
        let Some(ChatMessageContent::Text(text)) = content else {
            panic!("expected text");
        };
        assert!(
            text.starts_with(SUMMARY_PREFIX),
            "the summary leads the assistant answer: {text}"
        );
        assert!(text.contains("next"), "{text}");
        let ChatMessage::User { content, .. } = &messages[1] else {
            panic!("expected the original user row");
        };
        let ChatMessageContent::Text(text) = content else {
            panic!("expected text");
        };
        assert_eq!(text, "hi", "the only user row is the original prompt");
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
            &cache(),
        )
        .unwrap();
        assert_eq!(
            roles(&messages),
            vec!["system", "user", "assistant", "user", "assistant"]
        );
        let ChatMessage::User { content, .. } = &messages[3] else {
            panic!("expected summary as user");
        };
        let ChatMessageContent::Text(text) = content else {
            panic!("expected text");
        };
        assert!(text.starts_with(SUMMARY_PREFIX));
    }

    fn image_row(seq: i64, count: usize) -> Arc<MessageRow> {
        let mut row = raw_message(seq, "user", "look");
        row.image_count = count as i64;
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
        Arc::new(row)
    }

    fn image_map(row: &MessageRow, count: usize) -> HashMap<String, Arc<Vec<ReplayImage>>> {
        let images = (0..count)
            .map(|index| {
                ReplayImage::new(ImageData {
                    mime: "image/png".to_string(),
                    data: vec![index as u8; 4],
                })
            })
            .collect::<Vec<_>>();
        let mut map = HashMap::new();
        map.insert(row.id.clone(), Arc::new(images));
        map
    }

    fn image_parts(messages: &[ChatMessage]) -> usize {
        messages
            .iter()
            .filter_map(|message| match message {
                ChatMessage::User { content, .. } => Some(content),
                _ => None,
            })
            .map(|content| match content {
                ChatMessageContent::ContentPart(parts) => parts
                    .iter()
                    .filter(|part| matches!(part, ChatMessageContentPart::Image(_)))
                    .count(),
                _ => 0,
            })
            .sum()
    }

    #[test]
    fn merged_user_rows_recompute_legacy_image_counts() {
        let mut first = image_row(1, 1);
        Arc::make_mut(&mut first).image_count = 0; // rows migrated before 0015 have a zero count
        let second = image_row(2, 1);
        let history = vec![first, second, message(3, "assistant", "ok")];
        let prepared = repair_sequence(&history, &cache());
        assert_eq!(prepared.len(), 2, "two adjacent user rows merge");
        assert_eq!(
            prepared[0].image_count, 2,
            "the merged row recounts its attachments instead of trusting legacy zeros"
        );
    }

    #[test]
    fn merged_user_rows_keep_both_image_sets() {
        let first = image_row(1, 1);
        let second = image_row(2, 1);
        let history = vec![first.clone(), second, message(3, "assistant", "ok")];
        let calls = cache();
        let prepared = repair_sequence(&history, &calls);
        assert_eq!(prepared.len(), 2, "two adjacent user rows merge into one");
        let merged = &prepared[0];
        assert_eq!(merged.id, first.id, "the first row keeps its identity");
        assert_eq!(
            crate::attachments::count_images(merged.attachments_json.as_deref()),
            2,
            "both attachment lists survive the merge: {:?}",
            merged.attachments_json
        );
        assert_eq!(merged.image_count, 2);

        let images = image_map(&first, 2);
        let messages = build_api_messages(
            "sys",
            prepared.as_ref(),
            None,
            &images,
            ImageReplayPlan::new(2, 3),
            &calls,
        )
        .unwrap();
        assert_eq!(image_parts(&messages), 2);
        let value = serde_json::to_string(&messages).unwrap();
        assert!(
            !value.contains("image attachment unavailable"),
            "both images are present: {value}"
        );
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
            &cache(),
        )
        .unwrap();
        assert_eq!(image_parts(&messages), 1);
        let ChatMessage::User { content, .. } = &messages[1] else {
            panic!("expected user");
        };
        let ChatMessageContent::ContentPart(parts) = content else {
            panic!("expected multimodal content: {content:?}");
        };
        assert!(
            parts
                .iter()
                .any(|part| matches!(part, ChatMessageContentPart::Image(_))),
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
        let messages = build_api_messages("sys", &history, None, &images, plan, &cache()).unwrap();
        assert_eq!(image_parts(&messages), 3);
        let markers = messages
            .iter()
            .filter_map(|message| match message {
                ChatMessage::User { content, .. } => Some(content),
                _ => None,
            })
            .filter_map(|content| match content {
                ChatMessageContent::Text(text) => Some(text.as_str()),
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
            &cache(),
        )
        .unwrap();
        let ChatMessage::User { content, .. } = &messages[1] else {
            panic!("expected user");
        };
        let ChatMessageContent::Text(text) = content else {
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
            &cache(),
        )
        .unwrap();
        assert_eq!(image_parts(&messages), 0);
        let ChatMessage::User { content, .. } = &messages[1] else {
            panic!("expected user");
        };
        let ChatMessageContent::Text(text) = content else {
            panic!("expected marker text");
        };
        assert!(text.contains("[image attached: sha256:"), "{text}");
    }

    #[test]
    fn assistant_reasoning_replays_verbatim() {
        let mut row = (*message(1, "assistant", "done")).clone();
        row.reasoning_content = Some("because".to_string());
        let row = Arc::new(row);
        let messages = build_api_messages(
            "sys",
            &[row],
            None,
            &no_images(),
            ImageReplayPlan::new(0, 0),
            &cache(),
        )
        .unwrap();
        let ChatMessage::Assistant {
            reasoning_content, ..
        } = &messages[1]
        else {
            panic!("expected assistant");
        };
        assert_eq!(reasoning_content.as_deref(), Some("because"));
    }

    #[test]
    fn assistant_reasoning_replays_on_its_source_field() {
        let mut row = (*message(1, "assistant", "done")).clone();
        row.reasoning_content = Some("because".to_string());
        row.reasoning_carrier = Some("reasoning".to_string());
        let row = Arc::new(row);
        let messages = build_api_messages(
            "sys",
            &[row],
            None,
            &no_images(),
            ImageReplayPlan::new(0, 0),
            &cache(),
        )
        .unwrap();
        let ChatMessage::Assistant {
            reasoning,
            reasoning_content,
            ..
        } = &messages[1]
        else {
            panic!("expected assistant");
        };
        assert_eq!(reasoning.as_deref(), Some("because"));
        assert!(reasoning_content.is_none());
    }

    #[test]
    fn assistant_reasoning_replays_on_both_fields_when_carrier_is_all() {
        let mut row = (*message(1, "assistant", "done")).clone();
        row.reasoning_content = Some("because".to_string());
        row.reasoning_carrier = Some("all".to_string());
        let row = Arc::new(row);
        let messages = build_api_messages(
            "sys",
            &[row],
            None,
            &no_images(),
            ImageReplayPlan::new(0, 0),
            &cache(),
        )
        .unwrap();
        let ChatMessage::Assistant {
            reasoning,
            reasoning_content,
            ..
        } = &messages[1]
        else {
            panic!("expected assistant");
        };
        assert_eq!(reasoning.as_deref(), Some("because"));
        assert_eq!(reasoning_content.as_deref(), Some("because"));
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
            &cache(),
        )
        .unwrap();
        let second = build_api_messages(
            "sys",
            &history,
            Some("hint"),
            &no_images(),
            ImageReplayPlan::new(0, 0),
            &cache(),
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

    fn cache() -> ToolCallCache {
        ToolCallCache::new()
    }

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

    fn rows(specs: &[Spec]) -> Vec<Arc<MessageRow>> {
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
                Arc::new(row)
            })
            .collect()
    }

    /// Every tool row in the repaired sequence answers a call of the assistant
    /// row directly above its group, exactly once.
    fn assert_paired(repaired: &[Arc<MessageRow>]) {
        let mut active: Vec<String> = Vec::new();
        let mut answered: HashSet<String> = HashSet::new();
        for row in repaired {
            match row.role.as_str() {
                "assistant" => {
                    active = parse_tool_calls(row.tool_calls.as_deref())
                        .unwrap_or_default()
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

    fn assert_alternating(repaired: &[Arc<MessageRow>]) {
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
            let repaired = repair_sequence(&history, &cache());
            assert_paired(&repaired);
            assert_alternating(&repaired);
        }

        /// The borrowed fast path is byte-identical to the owned repair: on a
        /// healthy history `needs_repair` is false and nothing is copied.
        #[test]
        fn fast_path_matches_the_owned_repair(specs in proptest::collection::vec(spec(), 1..12)) {
            let history = rows(&specs);
            let cache = cache();
            let repaired = repair_sequence(&history, &cache);
            if needs_repair(&history, &cache) {
                assert!(matches!(repaired, Cow::Owned(_)));
            } else {
                assert!(matches!(repaired, Cow::Borrowed(_)));
                assert_eq!(
                    serde_json::to_string(&history).unwrap(),
                    serde_json::to_string(&repaired).unwrap(),
                    "the borrowed path must equal a no-op repair"
                );
            }
        }

        /// INV-TRANSCRIPT-1: repairing an already repaired sequence changes nothing.
        #[test]
        fn repair_is_idempotent(specs in proptest::collection::vec(spec(), 1..12)) {
            let history = rows(&specs);
            let once = repair_sequence(&history, &cache());
            let twice = repair_sequence(once.as_ref(), &cache());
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
            let first = build_api_messages("sys", &history, Some("hint"), &images, plan, &cache()).unwrap();
            let second = build_api_messages("sys", &history, Some("hint"), &images, plan, &cache()).unwrap();
            assert_eq!(
                serde_json::to_string(&first).unwrap(),
                serde_json::to_string(&second).unwrap()
            );
            // A summary never becomes a system row in the middle.
            let roles = first
                .iter()
                .skip(1)
                .map(|message| matches!(message, ChatMessage::System { .. }))
                .collect::<Vec<_>>();
            assert!(!roles.iter().any(|is_system| *is_system));
        }
    }
}
