use openai_dive::v1::resources::chat::{ChatMessageContent, ChatMessageContentPart, DeltaToolCall};
use openai_dive::v1::resources::shared::{FinishReason as DiveFinishReason, Usage};

use crate::reasoning::ReasoningCarrier;
use crate::usage::TokenUsage;

use super::errors::FinishReason;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// One model round-trip. Incomplete tool calls are returned as-is; the turn
/// runtime decides whether to retry, repair or fail.
#[derive(Debug, Clone)]
pub struct AssistantTurn {
    pub text: String,
    /// Raw reasoning returned by thinking-mode providers, replayed verbatim on
    /// later requests (DeepSeek/Kimi require the field back).
    pub reasoning_content: Option<String>,
    /// Wire field `reasoning_content` above arrived on; replaying it on the
    /// same field preserves the endpoint's own convention.
    pub reasoning_carrier: Option<ReasoningCarrier>,
    pub tool_calls: Vec<ToolCall>,
    pub tool_calls_complete: bool,
    pub finish_reason: FinishReason,
    pub usage: Option<TokenUsage>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper; a parameter struct would only rename the same values without a second call site to justify it"
)]
pub(super) fn apply_delta(
    content: Option<ChatMessageContent>,
    reasoning: Option<String>,
    reasoning_content: Option<String>,
    tool_calls: Option<Vec<DeltaToolCall>>,
    text: &mut String,
    reasoning_text: &mut String,
    carrier: &mut Option<ReasoningCarrier>,
    calls: &mut Vec<PartialCall>,
    emitted: &mut bool,
    on_text: &mut dyn FnMut(&str),
    on_reasoning: &mut dyn FnMut(&str, ReasoningCarrier),
) {
    // Some providers mirror reasoning into both wire fields; prefer
    // reasoning_content to avoid counting the text twice.
    let piece = reasoning_content
        .filter(|text| !text.is_empty())
        .map(|text| (text, ReasoningCarrier::Content))
        .or_else(|| {
            reasoning
                .filter(|text| !text.is_empty())
                .map(|text| (text, ReasoningCarrier::Reasoning))
        });
    if let Some((reasoning, wire)) = piece {
        if wire == ReasoningCarrier::Content || carrier.is_none() {
            *carrier = Some(wire);
        }
        reasoning_text.push_str(&reasoning);
        *emitted = true;
        on_reasoning(&reasoning, wire);
    }
    if let Some(content) = content {
        let delta = content_text(content);
        if !delta.is_empty() {
            text.push_str(&delta);
            *emitted = true;
            on_text(&delta);
        }
    }
    if let Some(tool_calls) = tool_calls {
        for tool_call in tool_calls {
            let index = tool_call.index.unwrap_or(0) as usize;
            if index >= MAX_STREAMED_TOOL_CALLS {
                log::warn!("忽略异常 tool_call index: {index}");
                continue;
            }
            *emitted = true;
            while calls.len() <= index {
                calls.push(PartialCall::default());
            }
            let target = &mut calls[index];
            if let Some(id) = tool_call.id.filter(|id| !id.is_empty()) {
                target.id = id;
            }
            let function = tool_call.function;
            if let Some(name) = function.name.filter(|name| !name.is_empty()) {
                // Tool names arrive complete, but some providers (MiniMax via
                // NVIDIA NIM) resend the full name on every fragment. Assigning
                // instead of appending keeps `terminal` from becoming
                // `terminalterminal`.
                target.name = name;
            }
            if let Some(arguments) = function.arguments {
                target.arguments.push_str(&arguments);
            }
        }
    }
}

fn content_text(content: ChatMessageContent) -> String {
    match content {
        ChatMessageContent::Text(text) => text,
        ChatMessageContent::ContentPart(parts) => parts
            .into_iter()
            .filter_map(|part| match part {
                ChatMessageContentPart::Text(part) => Some(part.text),
                _ => None,
            })
            .collect(),
        ChatMessageContent::None => String::new(),
    }
}

pub(super) fn usage_from_openai(raw: &Usage) -> TokenUsage {
    TokenUsage::from_openai(raw)
}

pub(super) fn convert_finish_reason(reason: Option<DiveFinishReason>) -> FinishReason {
    match reason {
        Some(DiveFinishReason::StopSequenceReached | DiveFinishReason::EndTurn) => {
            FinishReason::Stop
        }
        Some(DiveFinishReason::TokenLimitReached) => FinishReason::Length,
        Some(DiveFinishReason::ToolCalls) => FinishReason::ToolCalls,
        Some(DiveFinishReason::ContentFilterFlagged) => FinishReason::ContentFilter,
        Some(DiveFinishReason::MalformedFunctionCall) => {
            FinishReason::Other("malformed_function_call".to_string())
        }
        Some(DiveFinishReason::FinishReasonUnspecified) => {
            FinishReason::Other("finish_reason_unspecified".to_string())
        }
        Some(DiveFinishReason::Other) => FinishReason::Other("other".to_string()),
        None => FinishReason::Other("none".to_string()),
    }
}

#[derive(Default)]
pub(super) struct PartialCall {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) arguments: String,
}

/// Same acceptance rules the turn loop's argument parser uses (including
/// Markdown code fences), so a fenced-but-valid argument object is not
/// misclassified as a truncated tool call before validation ever sees it.
pub(super) fn tool_arguments_valid(arguments: &str) -> bool {
    crate::turn_loop::args::parse_object(arguments).is_ok()
}

const MAX_STREAMED_TOOL_CALLS: usize = 128;

/// Models whose request shape uses `max_completion_tokens` instead of the
/// deprecated `max_tokens`.
pub(super) fn uses_max_completion_tokens(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    ["o1", "o3", "o4", "gpt-5", "gpt-6"]
        .iter()
        .any(|family| model.contains(family))
}

#[cfg(test)]
mod tests {
    use super::*;
    use openai_dive::v1::resources::chat::{DeltaFunction, DeltaToolCall};

    fn delta(index: Option<u32>, name: &str) -> DeltaToolCall {
        DeltaToolCall {
            index,
            id: Some(format!("call-{index:?}")),
            r#type: None,
            function: DeltaFunction {
                name: Some(name.to_string()),
                arguments: Some("{}".to_string()),
            },
        }
    }

    #[test]
    fn tool_arguments_valid_uses_the_same_fence_aware_parser() {
        assert!(tool_arguments_valid(""));
        assert!(tool_arguments_valid("{\"a\":1}"));
        assert!(tool_arguments_valid("```json\n{\"a\":1}\n```"));
        assert!(!tool_arguments_valid("```json\n[1]\n```"));
        assert!(!tool_arguments_valid("{oops"));
    }

    #[test]
    fn absurd_tool_call_index_is_ignored() {
        let mut text = String::new();
        let mut reasoning = String::new();
        let mut carrier = None;
        let mut calls = Vec::new();
        let mut emitted = false;
        let mut on_text = |_: &str| {};
        let mut on_reasoning = |_: &str, _: ReasoningCarrier| {};
        apply_delta(
            None,
            None,
            None,
            Some(vec![delta(None, "terminal")]),
            &mut text,
            &mut reasoning,
            &mut carrier,
            &mut calls,
            &mut emitted,
            &mut on_text,
            &mut on_reasoning,
        );
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "terminal");

        emitted = false;
        apply_delta(
            None,
            None,
            None,
            Some(vec![delta(Some(u32::MAX), "terminal")]),
            &mut text,
            &mut reasoning,
            &mut carrier,
            &mut calls,
            &mut emitted,
            &mut on_text,
            &mut on_reasoning,
        );
        assert_eq!(calls.len(), 1);
        assert!(!emitted);
    }
}
