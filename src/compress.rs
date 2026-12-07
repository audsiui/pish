use async_openai::types::chat::ChatCompletionTools;
use tiktoken_rs::cl100k_base_singleton;

use crate::store::MessageRow;

/// Hard ceiling for the transcript handed to the summary model.
pub const SUMMARY_INPUT_MAX_CHARS: usize = 160_000;
/// Tool results below this size are cheaper to keep than to archive.
pub const PRUNE_MIN_RESULT_CHARS: usize = 8_000;
/// A prune pass must reclaim at least this much to be worth the writes.
pub const PRUNE_MIN_RECLAIM_TOKENS: usize = 4_096;
/// Conservative per-image token estimate; attachments carry no text length.
pub const IMAGE_TOKEN_ESTIMATE: usize = 1_024;

const TAIL_TOKEN_FLOOR: usize = 10_000;
const TAIL_TOKEN_CAP: usize = 25_000;
const TAIL_CONTEXT_FRACTION: f64 = 0.025;
const TAIL_CONTEXT_CAP_FRACTION: f64 = 0.20;

pub fn estimate_tokens(system_prompt: &str, messages: &[MessageRow]) -> usize {
    let mut text = String::new();
    text.push_str(system_prompt);
    for message in messages {
        text.push_str(&message.role);
        text.push('\n');
        text.push_str(&message.content);
        text.push('\n');
        if let Some(tool_calls) = &message.tool_calls {
            text.push_str(tool_calls);
            text.push('\n');
        }
    }
    cl100k_base_singleton()
        .encode_with_special_tokens(&text)
        .len()
}

pub fn estimate_text_tokens(text: &str) -> usize {
    cl100k_base_singleton()
        .encode_with_special_tokens(text)
        .len()
}

pub fn estimate_tool_tokens(tools: &[ChatCompletionTools]) -> usize {
    let Ok(json) = serde_json::to_string(tools) else {
        return 0;
    };
    estimate_text_tokens(&json)
}

/// Prompt estimate covering every request component, so a compression verdict
/// is comparable to the provider's reported `prompt_tokens`.
pub fn estimate_request_tokens(
    system_prompt: &str,
    messages: &[MessageRow],
    tool_tokens: usize,
) -> usize {
    estimate_tokens(system_prompt, messages).saturating_add(tool_tokens)
}

pub fn message_tokens(message: &MessageRow) -> usize {
    let mut text = String::new();
    text.push_str(&message.role);
    text.push('\n');
    text.push_str(&message.content);
    text.push('\n');
    if let Some(tool_calls) = &message.tool_calls {
        text.push_str(tool_calls);
        text.push('\n');
    }
    estimate_text_tokens(&text).saturating_add(image_tokens(message.attachments_json.as_deref()))
}

fn image_tokens(attachments_json: Option<&str>) -> usize {
    let Some(raw) = attachments_json else {
        return 0;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "[]" {
        return 0;
    }
    match serde_json::from_str::<serde_json::Value>(trimmed) {
        Ok(serde_json::Value::Array(items)) => items.len().saturating_mul(IMAGE_TOKEN_ESTIMATE),
        Ok(_) => IMAGE_TOKEN_ESTIMATE,
        Err(_) => IMAGE_TOKEN_ESTIMATE,
    }
}

/// Trigger point: the window minus the reserved output budget, scaled by the
/// configured fraction. Never zero (an empty threshold would compress forever).
pub fn compression_threshold(
    context_window: u64,
    fraction: f64,
    max_output_tokens: Option<u32>,
) -> usize {
    let reserved = max_output_tokens.unwrap_or(0) as u64;
    let effective = context_window.saturating_sub(reserved);
    ((effective as f64 * fraction) as usize).max(1)
}

/// Hermes-style lean tail budget: 2.5% of the window, clamped to 10K/25K,
/// never more than half the threshold and never more than 20% of the window.
pub fn tail_token_budget(context_window: u64, threshold_tokens: usize) -> usize {
    let half_threshold = (threshold_tokens / 2).max(1);
    let floor = TAIL_TOKEN_FLOOR.min(half_threshold);
    let window_term = ((context_window as f64 * TAIL_CONTEXT_FRACTION) as usize)
        .min(TAIL_TOKEN_CAP)
        .min(half_threshold);
    let cap = ((context_window as f64 * TAIL_CONTEXT_CAP_FRACTION) as usize).max(1);
    floor.max(window_term).min(cap).max(1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompressionPlan {
    pub head_end: usize,
    pub tail_start: usize,
    /// The current user row is summarized; append a verbatim copy after commit.
    pub restate_user: Option<usize>,
}

/// Split the history into `[head | summary range | tail]`.
///
/// The head protects the first user request. The tail is a token-budgeted
/// window that always keeps the newest message and never starts with an orphan
/// tool result.
pub fn plan_window(
    messages: &[MessageRow],
    context_window: u64,
    threshold_tokens: usize,
    keep_last: usize,
) -> Option<CompressionPlan> {
    let n = messages.len();
    if n < 2 {
        return None;
    }
    let current_user = messages.iter().rposition(|message| message.role == "user");
    let head_end = if messages[0].role == "user" && current_user != Some(0) {
        1
    } else {
        0
    };

    let budget = tail_token_budget(context_window, threshold_tokens);
    let mut tail_start = (head_end + 1).max(n.saturating_sub(keep_last.max(1)));
    let mut tail_tokens = messages[tail_start..]
        .iter()
        .map(message_tokens)
        .sum::<usize>();

    // Shrink from the oldest edge of the tail until it fits the budget, always
    // dropping a whole assistant/tool group so no orphan tool result remains.
    while tail_tokens > budget && tail_start < n - 1 {
        let row = &messages[tail_start];
        let drop_to = if (row.role == "assistant" && row.tool_calls.is_some()) || row.role == "tool"
        {
            let mut end = tail_start + 1;
            while end < n && messages[end].role == "tool" {
                end += 1;
            }
            end
        } else {
            tail_start + 1
        };
        let drop_to = drop_to.min(n - 1);
        for message in &messages[tail_start..drop_to] {
            tail_tokens = tail_tokens.saturating_sub(message_tokens(message));
        }
        tail_start = drop_to;
    }

    // Spend leftover budget on older messages.
    while tail_start > head_end + 1 {
        let candidate = tail_start - 1;
        let added = message_tokens(&messages[candidate]);
        if tail_tokens.saturating_add(added) > budget {
            break;
        }
        tail_start = candidate;
        tail_tokens = tail_tokens.saturating_add(added);
    }

    // Never let the tail begin with a tool result whose call was summarized.
    if tail_start < n && messages[tail_start].role == "tool" {
        let mut check = tail_start;
        while check > 0 && messages[check].role == "tool" {
            check -= 1;
        }
        if check > head_end
            && messages[check].role == "assistant"
            && messages[check].tool_calls.is_some()
        {
            tail_start = check;
        } else {
            let mut end = tail_start + 1;
            while end < n && messages[end].role == "tool" {
                end += 1;
            }
            tail_start = end;
            if tail_start >= n {
                return None;
            }
        }
    }

    if tail_start <= head_end || tail_start >= n {
        return None;
    }
    Some(CompressionPlan {
        head_end,
        tail_start,
        restate_user: current_user.filter(|index| *index < tail_start),
    })
}

/// Sequence range `[start, end)` to replace with a summary.
pub fn summary_seq_range(messages: &[MessageRow], plan: CompressionPlan) -> Option<(i64, i64)> {
    if plan.head_end >= plan.tail_start || plan.tail_start >= messages.len() {
        return None;
    }
    Some((messages[plan.head_end].seq, messages[plan.tail_start].seq))
}

/// Build the summary transcript; the result is bounded to `SUMMARY_INPUT_MAX_CHARS`
/// without ever splitting a UTF-8 sequence.
pub fn transcript(messages: &[MessageRow]) -> String {
    let mut out = String::new();
    for message in messages {
        out.push('[');
        out.push_str(&message.role);
        out.push_str("]\n");
        out.push_str(&message.content);
        if let Some(calls) = &message.tool_calls {
            out.push_str("\n[tool_calls] ");
            out.push_str(calls);
        }
        out.push('\n');
    }
    bound_summary_input(&out)
}

/// Keep the head and tail of an oversized summary input; the omitted middle is
/// reported in a marker so the model knows the transcript is partial.
pub fn bound_summary_input(content: &str) -> String {
    let total = content.chars().count();
    if total <= SUMMARY_INPUT_MAX_CHARS {
        return content.to_string();
    }
    let head_chars = SUMMARY_INPUT_MAX_CHARS * 45 / 100;
    let tail_chars = SUMMARY_INPUT_MAX_CHARS - head_chars;
    let head_end = content
        .char_indices()
        .nth(head_chars)
        .map(|(index, _)| index)
        .unwrap_or(content.len());
    let tail_start_chars = total.saturating_sub(tail_chars);
    let tail_start = content
        .char_indices()
        .nth(tail_start_chars)
        .map(|(index, _)| index)
        .unwrap_or(content.len());
    let omitted = total.saturating_sub(head_chars + tail_chars);
    format!(
        "{}\n\n...[summary input truncated: omitted {omitted} chars from the middle to keep compression prompt bounded]...\n\n{}",
        &content[..head_end],
        &content[tail_start..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(seq: i64, role: &str, tool_calls: Option<&str>) -> MessageRow {
        MessageRow {
            id: format!("m{seq}"),
            session_id: "s".to_string(),
            role: role.to_string(),
            content: format!("{role}-{seq}"),
            tool_calls: tool_calls.map(str::to_string),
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

    #[test]
    fn tail_budget_never_exceeds_half_threshold() {
        for window in [1_000u64, 10_000, 128_000, 1_000_000] {
            let threshold = compression_threshold(window, 0.5, None);
            let budget = tail_token_budget(window, threshold);
            assert!(budget >= 1, "{window}");
            assert!(
                budget <= threshold / 2,
                "{window}: {budget} > {threshold}/2"
            );
            assert!(
                budget <= ((window as f64 * 0.20) as usize).max(1),
                "{window}: {budget} exceeds 20% window"
            );
        }
    }

    #[test]
    fn message_tokens_counts_images() {
        let mut base = message(0, "user", None);
        let text_only = message_tokens(&base);
        base.attachments_json = Some("[]".to_string());
        assert_eq!(message_tokens(&base), text_only);
        base.attachments_json = Some(format!(
            "[{}]",
            (0..3).map(|_| "{}").collect::<Vec<_>>().join(",")
        ));
        assert_eq!(message_tokens(&base), text_only + 3 * IMAGE_TOKEN_ESTIMATE);
        base.attachments_json = Some("not-json".to_string());
        assert_eq!(message_tokens(&base), text_only + IMAGE_TOKEN_ESTIMATE);
    }

    #[test]
    fn bound_summary_input_keeps_head_and_tail() {
        let content = format!("START{}END", "x".repeat(200_000));
        let bounded = bound_summary_input(&content);
        assert!(bounded.starts_with("START"), "head is preserved");
        assert!(bounded.ends_with("END"), "tail is preserved");
        assert!(bounded.contains("summary input truncated"), "{bounded}");
        assert!(bounded.chars().count() < content.chars().count());

        // A CJK payload must not split a multi-byte character.
        let cjk = "中".repeat(200_000);
        let bounded = bound_summary_input(&cjk);
        assert!(bounded.chars().count() < cjk.chars().count());
        assert!(bounded.contains('中'));
    }

    #[test]
    fn plan_window_protects_first_user_and_current_turn() {
        let mut messages = Vec::new();
        messages.push(message(0, "user", None));
        messages.push(message(1, "assistant", None));
        messages.push(message(2, "user", None));
        for seq in 3..12 {
            let role = if seq % 2 == 0 { "assistant" } else { "tool" };
            let mut row = message(seq, role, None);
            row.content = "x".repeat(6_000);
            messages.push(row);
        }
        for seq in 12..30 {
            let mut row = message(seq, if seq % 2 == 0 { "assistant" } else { "tool" }, None);
            row.content = "y".repeat(20);
            messages.push(row);
        }
        let plan = plan_window(&messages, 1_000, 500, 20).expect("plan");
        assert_eq!(plan.head_end, 1, "first user request stays verbatim");
        assert!(
            plan.tail_start > 2,
            "current user is inside the summary range"
        );
        assert_eq!(plan.restate_user, Some(2));
        assert!(summary_seq_range(&messages, plan).is_some());
    }

    #[test]
    fn plan_window_restates_oversized_first_turn() {
        let messages = vec![
            message(0, "user", None),
            message(1, "assistant", None),
            message(2, "tool", None),
            message(3, "assistant", None),
            message(4, "assistant", None),
        ];
        let plan = plan_window(&messages, 1_000, 500, 1).expect("plan");
        assert_eq!(plan.head_end, 0, "the only user turn may be summarized");
        assert_eq!(plan.restate_user, Some(0));
        assert!(plan.tail_start < messages.len());
    }

    #[test]
    fn tail_never_starts_with_orphan_tool_call() {
        let mut messages = vec![
            message(0, "user", None),
            message(1, "assistant", Some("[{\"id\":\"call-1\"}]")),
            message(2, "tool", None),
            message(3, "tool", None),
            message(4, "assistant", None),
            message(5, "user", None),
        ];
        for row in &mut messages[2..4] {
            row.content = "z".repeat(6_000);
        }
        let plan = plan_window(&messages, 1_000, 500, 1).expect("plan");
        assert_ne!(messages[plan.tail_start].role, "tool");
    }
}
