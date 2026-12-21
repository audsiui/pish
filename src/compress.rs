use crate::store::{MessageRef, MessageRow};

/// Hard ceiling for the transcript handed to the summary model.
pub const SUMMARY_INPUT_MAX_CHARS: usize = 160_000;
/// Tool results below this size are cheaper to keep than to archive.
pub const PRUNE_MIN_RESULT_CHARS: usize = 8_000;
/// A prune pass must reclaim at least this much to be worth the writes.
pub const PRUNE_MIN_RECLAIM_TOKENS: usize = 4_096;
/// Older eligible tool output above this cumulative size is archived even when
/// the prompt is still below the compaction threshold.
pub const PRUNE_TOOL_OUTPUT_WATERMARK_CHARS: usize = 64 * 1024;
/// The newest complete tool rounds always stay verbatim.
pub const PRUNE_KEEP_RECENT_ROUNDS: usize = 5;
/// Legacy histories without tool-call markers still protect this message tail.
pub const PRUNE_PROTECTED_TAIL_MESSAGES: usize = 8;
/// Conservative per-image token estimate; attachments carry no text length.
pub const IMAGE_TOKEN_ESTIMATE: usize = 1_024;

const TAIL_TOKEN_FLOOR: usize = 10_000;
const TAIL_TOKEN_CAP: usize = 25_000;
const TAIL_CONTEXT_FRACTION: f64 = 0.025;
const TAIL_CONTEXT_CAP_FRACTION: f64 = 0.20;

/// Characters that cost roughly one token each: CJK, Hangul, Kana and the other
/// East Asian wide blocks. Everything else averages a quarter token per byte.
fn is_wide_char(ch: char) -> bool {
    matches!(ch as u32,
        0x1100..=0x11ff // Hangul Jamo
        | 0x2e80..=0x303f // CJK radicals, punctuation
        | 0x3040..=0x30ff // Kana
        | 0x3400..=0x4dbf // CJK ext A
        | 0x4e00..=0x9fff // CJK unified
        | 0xa960..=0xa97f // Hangul Jamo ext A
        | 0xac00..=0xd7af // Hangul syllables
        | 0xd7b0..=0xd7ff // Hangul Jamo ext B
        | 0xf900..=0xfaff // CJK compatibility
        | 0xfe30..=0xfe4f // CJK compatibility forms
        | 0xff00..=0xffef // Half/full width forms
        | 0x20000..=0x3ffff // CJK ext B and beyond
    )
}

/// O(n) token estimate with no allocation and no BPE table.
///
/// Within ~±25% of the provider's count for mixed prose, which is all a budget
/// needs: the compression verdict is a threshold, and the authoritative prompt
/// size comes from the provider's usage on the next response.
pub fn estimate_tokens_rough(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let bytes = text.as_bytes();
    let mut narrow = 0usize;
    let mut wide = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] < 0x80 {
            let start = i;
            while i < bytes.len() && bytes[i] < 0x80 {
                i += 1;
            }
            narrow += i - start;
            continue;
        }
        let ch = text[i..].chars().next().expect("char boundary");
        if is_wide_char(ch) {
            wide += 1;
        } else {
            narrow += ch.len_utf8();
        }
        i += ch.len_utf8();
    }
    wide + narrow.div_ceil(4)
}

/// Rough count of one stored message exactly as it is rebuilt for the API.
pub fn estimate_message_rough(role: &str, content: &str, tool_calls: Option<&str>) -> usize {
    let mut total = estimate_tokens_rough(role);
    total = total.saturating_add(estimate_tokens_rough(content));
    total = total.saturating_add(2); // the newlines between the parts
    if let Some(tool_calls) = tool_calls {
        total = total.saturating_add(estimate_tokens_rough(tool_calls));
    }
    total
}

/// Whole-request estimate: system prompt plus every replayed message.
pub fn estimate_tokens<M: MessageRef>(system_prompt: &str, messages: &[M]) -> usize {
    messages
        .iter()
        .map(|message| message_tokens(message.message()))
        .fold(estimate_tokens_rough(system_prompt), |total, tokens| {
            total.saturating_add(tokens)
        })
}

/// Prompt estimate covering every request component, so a compression verdict
/// is comparable to the provider's reported `prompt_tokens`.
pub fn estimate_request_tokens<M: MessageRef>(
    system_prompt: &str,
    messages: &[M],
    tool_tokens: usize,
) -> usize {
    estimate_tokens(system_prompt, messages).saturating_add(tool_tokens)
}

/// Tokens one stored row contributes to a request, from the cached metadata.
/// A row written before the cache existed is counted on the spot — still without
/// BPE, so the hot path never regresses to a full encode.
pub fn message_tokens(message: &MessageRow) -> usize {
    let text = match message.rough_text_tokens {
        Some(value) => value.max(0) as usize,
        None => estimate_message_rough(
            &message.role,
            &message.content,
            message.tool_calls.as_deref(),
        ),
    };
    text.saturating_add(message_image_tokens(message))
}

/// Attachment part of [`message_tokens`], without cloning the row.
pub fn message_image_tokens(message: &MessageRow) -> usize {
    let images = if message.image_count > 0 {
        message.image_count as usize
    } else {
        crate::attachments::count_images(message.attachments_json.as_deref())
    };
    images.saturating_mul(IMAGE_TOKEN_ESTIMATE)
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
pub fn plan_window<M: MessageRef>(
    messages: &[M],
    context_window: u64,
    threshold_tokens: usize,
    keep_last: usize,
) -> Option<CompressionPlan> {
    let n = messages.len();
    if n < 2 {
        return None;
    }
    let current_user = messages
        .iter()
        .rposition(|message| message.message().role == "user");
    let head_end = if messages[0].message().role == "user" && current_user != Some(0) {
        1
    } else {
        0
    };

    let budget = tail_token_budget(context_window, threshold_tokens);
    let mut tail_start = (head_end + 1).max(n.saturating_sub(keep_last.max(1)));
    let mut tail_tokens = messages[tail_start..]
        .iter()
        .map(|message| message_tokens(message.message()))
        .sum::<usize>();

    // Shrink from the oldest edge of the tail until it fits the budget, always
    // dropping a whole assistant/tool group so no orphan tool result remains.
    while tail_tokens > budget && tail_start < n - 1 {
        let row = messages[tail_start].message();
        let drop_to = if (row.role == "assistant" && row.tool_calls.is_some()) || row.role == "tool"
        {
            let mut end = tail_start + 1;
            while end < n && messages[end].message().role == "tool" {
                end += 1;
            }
            end
        } else {
            tail_start + 1
        };
        let drop_to = drop_to.min(n - 1);
        for message in &messages[tail_start..drop_to] {
            tail_tokens = tail_tokens.saturating_sub(message_tokens(message.message()));
        }
        tail_start = drop_to;
    }

    while tail_start > head_end + 1 {
        let candidate = tail_start - 1;
        let added = message_tokens(messages[candidate].message());
        if tail_tokens.saturating_add(added) > budget {
            break;
        }
        tail_start = candidate;
        tail_tokens = tail_tokens.saturating_add(added);
    }

    // Never let the tail begin with a tool result whose call was summarized.
    if tail_start < n && messages[tail_start].message().role == "tool" {
        let mut check = tail_start;
        while check > 0 && messages[check].message().role == "tool" {
            check -= 1;
        }
        if check > head_end
            && messages[check].message().role == "assistant"
            && messages[check].message().tool_calls.is_some()
        {
            tail_start = check;
        } else {
            let mut end = tail_start + 1;
            while end < n && messages[end].message().role == "tool" {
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
pub fn summary_seq_range<M: MessageRef>(
    messages: &[M],
    plan: CompressionPlan,
) -> Option<(i64, i64)> {
    if plan.head_end >= plan.tail_start || plan.tail_start >= messages.len() {
        return None;
    }
    Some((
        messages[plan.head_end].message().seq,
        messages[plan.tail_start].message().seq,
    ))
}

fn char_prefix_len(text: &str, chars: usize) -> usize {
    if text.is_ascii() {
        return chars.min(text.len());
    }
    text.char_indices()
        .nth(chars)
        .map(|(index, _)| index)
        .unwrap_or(text.len())
}

/// Incrementally keeps the first 45% and last 55% of the summary input so the
/// transcript never has to materialize an unbounded string first.
struct BoundedTranscript {
    head: String,
    head_chars: usize,
    head_limit: usize,
    tail: String,
    tail_start: usize,
    tail_chars: usize,
    tail_limit: usize,
    total: usize,
}

impl BoundedTranscript {
    fn new(max_chars: usize) -> Self {
        let head_limit = max_chars * 45 / 100;
        let tail_limit = max_chars - head_limit;
        Self {
            head: String::with_capacity(head_limit.min(8192)),
            head_chars: 0,
            head_limit,
            tail: String::with_capacity(tail_limit.min(8192)),
            tail_start: 0,
            tail_chars: 0,
            tail_limit,
            total: 0,
        }
    }

    fn push_str(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let mut remaining = text;
        let mut remaining_chars = if remaining.is_ascii() {
            remaining.len()
        } else {
            remaining.chars().count()
        };
        self.total = self.total.saturating_add(remaining_chars);
        if self.head_chars < self.head_limit {
            let take = remaining_chars.min(self.head_limit - self.head_chars);
            let cut = char_prefix_len(remaining, take);
            self.head.push_str(&remaining[..cut]);
            self.head_chars += take;
            remaining = &remaining[cut..];
            remaining_chars -= take;
        }
        if remaining_chars == 0 {
            return;
        }
        if remaining_chars >= self.tail_limit {
            let skip = remaining_chars - self.tail_limit;
            let cut = char_prefix_len(remaining, skip);
            self.tail.clear();
            self.tail_start = 0;
            self.tail.push_str(&remaining[cut..]);
            self.tail_chars = self.tail_limit;
            return;
        }
        self.tail.push_str(remaining);
        self.tail_chars += remaining_chars;
        if self.tail_chars > self.tail_limit {
            let drop = self.tail_chars - self.tail_limit;
            let cut = char_prefix_len(&self.tail[self.tail_start..], drop);
            self.tail_start += cut;
            self.tail_chars -= drop;
            if self.tail_start > 64 * 1024 || self.tail_start * 2 > self.tail.len() {
                self.tail.drain(..self.tail_start);
                self.tail_start = 0;
            }
        }
    }

    fn finish(self) -> String {
        let max_chars = self.head_limit + self.tail_limit;
        let tail = &self.tail[self.tail_start..];
        if self.total <= max_chars {
            let mut out = self.head;
            out.push_str(tail);
            return out;
        }
        let omitted = self.total.saturating_sub(max_chars);
        let mut out = self.head;
        out.push_str("\n\n...[summary input truncated: omitted ");
        out.push_str(&omitted.to_string());
        out.push_str(" chars from the middle to keep compression prompt bounded]...\n\n");
        out.push_str(tail);
        out
    }
}

/// Build the summary transcript; the result is bounded to `SUMMARY_INPUT_MAX_CHARS`
/// without ever splitting a UTF-8 sequence.
pub fn transcript<M: MessageRef>(messages: &[M]) -> String {
    let mut out = BoundedTranscript::new(SUMMARY_INPUT_MAX_CHARS);
    for message in messages {
        let message = message.message();
        out.push_str("[");
        out.push_str(&message.role);
        out.push_str("]\n");
        out.push_str(&message.content);
        if let Some(calls) = &message.tool_calls {
            out.push_str("\n[tool_calls] ");
            out.push_str(calls);
        }
        out.push_str("\n");
    }
    out.finish()
}

/// Keep the head and tail of an oversized summary input; the omitted middle is
/// reported in a marker so the model knows the transcript is partial.
pub fn bound_summary_input(content: &str) -> String {
    if content.len() <= SUMMARY_INPUT_MAX_CHARS {
        return content.to_string();
    }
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
        let content = format!("{role}-{seq}");
        let row = MessageRow {
            id: format!("m{seq}"),
            session_id: "s".to_string(),
            role: role.to_string(),
            content,
            tool_calls: tool_calls.map(str::to_string),
            seq,
            rough_text_tokens: None,
            ..MessageRow::default()
        };
        MessageRow {
            rough_text_tokens: Some(estimate_message_rough(
                &row.role,
                &row.content,
                row.tool_calls.as_deref(),
            ) as i64),
            ..row
        }
    }

    /// Rewrite a row's body and keep its cached token count honest.
    fn set_content(row: &mut MessageRow, content: String) {
        row.rough_text_tokens =
            Some(estimate_message_rough(&row.role, &content, row.tool_calls.as_deref()) as i64);
        row.content = content;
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

    fn legacy_estimate_tokens_rough(text: &str) -> usize {
        if text.is_empty() {
            return 0;
        }
        let mut narrow = 0usize;
        let mut wide = 0usize;
        for ch in text.chars() {
            if is_wide_char(ch) {
                wide += 1;
            } else {
                narrow += ch.len_utf8();
            }
        }
        wide + narrow.div_ceil(4)
    }

    #[test]
    fn estimate_tokens_rough_matches_character_reference() {
        let repeated_ascii = "x".repeat(10_000);
        let repeated_mixed = "中文abcéñ😀".repeat(3_000);
        for sample in [
            "",
            "plain ascii text 12345",
            "中文字符 mixed with ascii and é ñ 😀",
            repeated_ascii.as_str(),
            repeated_mixed.as_str(),
        ] {
            assert_eq!(
                estimate_tokens_rough(sample),
                legacy_estimate_tokens_rough(sample)
            );
        }
    }

    fn legacy_transcript<M: MessageRef>(messages: &[M]) -> String {
        let mut out = String::new();
        for message in messages {
            let message = message.message();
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

    #[test]
    fn transcript_matches_legacy_bounded_output() {
        let mut messages = Vec::new();
        for index in 0..40 {
            let role = if index % 2 == 0 { "user" } else { "tool" };
            let mut row = message(index as i64, role, None);
            let content = if index == 39 {
                format!("TAIL{}中", "x".repeat(100_000))
            } else {
                format!("body-{index} {}", "y中".repeat(2_500))
            };
            set_content(&mut row, content);
            if index % 5 == 0 {
                row.tool_calls = Some("[{\"id\":\"c\"}]".to_string());
            }
            messages.push(row);
        }
        let expected = legacy_transcript(&messages);
        let actual = transcript(&messages);
        assert_eq!(actual, expected);
        assert!(actual.contains("summary input truncated"));
        assert!(actual.chars().count() <= SUMMARY_INPUT_MAX_CHARS + 200);
        assert!(actual.starts_with("TAIL") || actual.starts_with("[user]"));

        let small = vec![
            message(0, "user", None),
            message(1, "assistant", Some("tc")),
        ];
        assert_eq!(transcript(&small), legacy_transcript(&small));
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
            set_content(&mut row, "x".repeat(6_000));
            messages.push(row);
        }
        for seq in 12..30 {
            let mut row = message(seq, if seq % 2 == 0 { "assistant" } else { "tool" }, None);
            set_content(&mut row, "y".repeat(20));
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
        for row in messages.iter_mut().take(4).skip(2) {
            set_content(row, "z".repeat(6_000));
        }
        let plan = plan_window(&messages, 1_000, 500, 1).expect("plan");
        assert_ne!(messages[plan.tail_start].role, "tool");
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use crate::compression::{ANCHOR_REVISION, UsageAnchor, budget_tokens, system_prompt_hash};
    use proptest::prelude::*;

    fn spec() -> impl Strategy<Value = (usize, usize, bool)> {
        (0usize..4, 0usize..3, any::<bool>())
    }

    fn mk(
        index: usize,
        role: &str,
        content: &str,
        tool_calls: Option<String>,
        tool_call_id: Option<String>,
    ) -> MessageRow {
        MessageRow {
            id: format!("m{index}"),
            session_id: "s".into(),
            role: role.into(),
            content: content.to_string(),
            tool_calls,
            tool_call_id,
            seq: index as i64,
            rough_text_tokens: Some(estimate_message_rough(role, content, None) as i64),
            ..MessageRow::default()
        }
    }

    /// Build a *well formed* history: a tool result only ever appears directly
    /// after the assistant turn that requested it. A history with a tool row out
    /// of place is malformed input, not a planning question.
    fn build(specs: &[(usize, usize, bool)]) -> Vec<MessageRow> {
        let mut rows: Vec<MessageRow> = Vec::with_capacity(specs.len() * 2);
        for (role, size, calls) in specs {
            let role = ["user", "assistant", "tool", "summary"][role % 4];
            let content = "x".repeat(match size {
                0 => 0,
                1 => 40,
                _ => 4_000,
            });
            let index = rows.len();
            if role == "assistant" && *calls {
                let call = format!("c{index}");
                rows.push(mk(
                    index,
                    "assistant",
                    &content,
                    Some(
                        serde_json::json!([{ "id": call, "name": "read_file", "arguments": "{}" }])
                            .to_string(),
                    ),
                    None,
                ));
                let tool_index = rows.len();
                rows.push(mk(tool_index, "tool", &content, None, Some(call)));
            } else if role == "tool" {
                // A lone tool row would be malformed; every other role is fine.
                rows.push(mk(index, "user", &content, None, None));
            } else {
                rows.push(mk(index, role, &content, None, None));
            }
        }
        rows
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 128, ..ProptestConfig::default() })]

        /// INV-COMP-1: the window is legal and never starts inside a tool group.
        #[test]
        fn plan_window_bounds_are_legal(specs in proptest::collection::vec(spec(), 2..14), keep in 1usize..5) {
            let rows = build(&specs);
            if let Some(plan) = plan_window(&rows, 8_000, 1_000, keep) {
                prop_assert!(plan.head_end < plan.tail_start);
                prop_assert!(plan.tail_start < rows.len());
                prop_assert!(plan.head_end <= 1, "only the first request is protected");
                // No tool result in the tail may answer a summarised call.
                let mut active: std::collections::HashSet<String> = std::collections::HashSet::new();
                for row in &rows[plan.tail_start..] {
                    match row.role.as_str() {
                        "assistant" => {
                            active = row
                                .tool_calls
                                .as_deref()
                                .and_then(|raw| serde_json::from_str::<Vec<serde_json::Value>>(raw).ok())
                                .map(|calls| {
                                    calls
                                        .iter()
                                        .filter_map(|call| {
                                            call.get("id").and_then(|id| id.as_str()).map(str::to_string)
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                        }
                        "tool" => prop_assert!(
                            active.contains(row.tool_call_id.as_deref().unwrap_or_default()),
                            "orphan tool result in the tail at seq {}",
                            row.seq
                        ),
                        _ => active.clear(),
                    }
                }
                prop_assert!(plan.restate_user.is_none() || plan.restate_user.unwrap() < plan.tail_start);
            }
        }

        /// INV-ANCHOR-1: a valid anchor costs exactly the provider's count plus the delta.
        #[test]
        fn anchor_budget_is_the_delta(
            base in proptest::collection::vec(spec(), 1..10),
            extra in proptest::collection::vec(spec(), 0..4),
            prompt in 0u64..80_000u64,
            completion in 0u64..4_000u64,
        ) {
            let base = build(&base);
            let mut history = base.clone();
            history.extend(build(&extra));
            let anchor = UsageAnchor {
                prompt_tokens: prompt,
                completion_tokens: completion,
                base_len: base.len(),
                base_last_id: base.last().unwrap().id.clone(),
                base_last_seq: base.last().unwrap().seq,
                revision: ANCHOR_REVISION,
                system_prompt_hash: system_prompt_hash("sys"),
                tool_tokens: 500,
                hint_tokens: 0,
            };
            let got = budget_tokens(Some(&anchor), &history, "sys", 500);
            let mut delta = &history[base.len()..];
            if delta.first().is_some_and(|row| row.role == "assistant") {
                delta = &delta[1..];
            }
            let expected = (prompt + completion) as usize
                + delta.iter().map(message_tokens).sum::<usize>();
            prop_assert_eq!(got, expected);
            prop_assert!(got >= prompt as usize, "the provider count is a floor");
        }

        /// INV-ANCHOR-2: an anchor that no longer matches falls back to the full sum.
        #[test]
        fn invalid_anchor_uses_the_full_sum(
            base in proptest::collection::vec(spec(), 1..10),
            extra in proptest::collection::vec(spec(), 0..4),
        ) {
            let base = build(&base);
            let mut history = base.clone();
            history.extend(build(&extra));
            let anchor = UsageAnchor {
                prompt_tokens: 1,
                completion_tokens: 1,
                base_len: base.len(),
                base_last_id: "gone".to_string(),
                base_last_seq: -1,
                revision: ANCHOR_REVISION,
                system_prompt_hash: system_prompt_hash("sys"),
                tool_tokens: 500,
                hint_tokens: 0,
            };
            let got = budget_tokens(Some(&anchor), &history, "sys", 500);
            let expected = estimate_request_tokens("sys", &history, 500);
            prop_assert_eq!(got, expected);

            // The same anchor against a truncated history is stale too.
            let short = budget_tokens(Some(&anchor), &base[..1], "sys", 0);
            prop_assert_eq!(short, estimate_request_tokens("sys", &base[..1], 0));
        }

        /// Appending a message never shrinks the budget.
        #[test]
        fn budget_is_monotonic(
            base in proptest::collection::vec(spec(), 1..10),
            extra in proptest::collection::vec(spec(), 1..5),
        ) {
            let base = build(&base);
            let anchor = UsageAnchor {
                prompt_tokens: 1_000,
                completion_tokens: 10,
                base_len: base.len(),
                base_last_id: base.last().unwrap().id.clone(),
                base_last_seq: base.last().unwrap().seq,
                revision: ANCHOR_REVISION,
                system_prompt_hash: system_prompt_hash("sys"),
                tool_tokens: 0,
                hint_tokens: 0,
            };
            let mut history = base.clone();
            let mut previous = budget_tokens(Some(&anchor), &history, "sys", 0);
            for spec in &extra {
                let start = history.len();
                history.extend(build(std::slice::from_ref(spec)).into_iter().map(|mut row| {
                    row.id = format!("{}-{start}", row.id);
                    row.seq = start as i64;
                    row
                }));
                let next = budget_tokens(Some(&anchor), &history, "sys", 0);
                prop_assert!(next >= previous, "{next} < {previous}");
                previous = next;
            }
        }
    }
}
