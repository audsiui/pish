//! Structured questions to the user: a small multiple-choice / open-ended
//! form that blocks the turn until the surface answers or the deadline fires.
//!
//! The tool owns no transport. It publishes `ClarifyRequested` on the turn's
//! existing event stream, parks one answer channel on the session, and lets
//! Telegram render and answer. This keeps the tool testable without a bot and
//! reuses the daemon's one client-facing mechanism (events out,
//! method calls in) instead of inventing a second protocol direction.

use std::time::Instant;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::{ToolRuntime, parse_args, tool_error, tool_ok};
use crate::session::{ClarifyChoice, PendingClarify};
use crate::turn::TurnEvent;

pub const MAX_QUESTIONS: usize = 5;
pub const MAX_CHOICES: usize = 4;
/// A surface truncates or wraps long options; reject at the source so
/// `choices_offered` never claims to have shown something the user cannot see.
pub const MAX_CHOICE_CHARS: usize = 8000;
/// Optional presentation hints on a rich choice.
pub const MAX_CHOICE_DETAIL_CHARS: usize = 2_000;
pub const MAX_CHOICE_PREVIEW_CHARS: usize = 8_000;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ClarifyArgs {
    /// One to five independent questions. A single question is a one-entry
    /// array; put several unrelated questions in one call instead of a chain
    /// of calls.
    pub questions: Vec<ClarifyQuestionArgs>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ClarifyQuestionArgs {
    /// The question text (non-empty after trimming). Markdown is rendered by
    /// rich surfaces; put selectable options in `choices` rather than only in
    /// this text, since options written here are prose the user cannot tap.
    pub question: String,
    /// Up to four options, best first: the UI marks the first as Recommended.
    /// Each option is either a plain label or `{ "label", "description"?,
    /// "preview"? }`. Labels are trimmed and must be <=8,000 chars (blank labels
    /// are dropped; all-blank is an error). `description` (<=2,000 chars) and
    /// `preview` (<=8,000 chars) are optional Markdown hints shown by rich
    /// surfaces such as the WebUI. Omit or pass `[]` for an open-ended question.
    #[serde(default)]
    pub choices: Option<Vec<ClarifyChoiceArgs>>,
    /// Allow more than one option; only applies when `choices` are present
    /// (surfaces show toggles plus Send).
    #[serde(default)]
    pub multi_select: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ClarifyChoiceArgs {
    Label(String),
    Rich(ClarifyChoiceRich),
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ClarifyChoiceRich {
    /// Choice label shown by the surface; required, trimmed, non-empty after
    /// trimming (blank labels are dropped), <=8,000 chars.
    pub label: String,
    /// Optional short Markdown explanation shown under the label (trimmed, blank
    /// omitted, <=2,000 chars).
    #[serde(default)]
    pub description: Option<String>,
    /// Optional Markdown preview (snippet, table, or image link) shown when
    /// choosing this option (trimmed, blank omitted, <=8,000 chars).
    #[serde(default)]
    pub preview: Option<String>,
}

#[derive(Debug, Clone)]
struct Question {
    text: String,
    choices: Option<Vec<ClarifyChoice>>,
    multi_select: bool,
}

enum WaitOutcome {
    Answered(Vec<String>),
    Cancelled,
}

/// The tool entry point. Always returns a JSON string, including for
/// validation and unavailable errors, so the model can act on the failure.
pub async fn clarify(runtime: &ToolRuntime, args: Value) -> String {
    let args = match parse_args::<ClarifyArgs>(args) {
        Ok(args) => args,
        Err(err) => return tool_error(err),
    };
    let questions = match normalize(args) {
        Ok(questions) => questions,
        Err(err) => return tool_error(err),
    };
    tool_ok(run(runtime, &questions).await)
}

async fn run(runtime: &ToolRuntime, questions: &[Question]) -> Value {
    let total = questions.len();
    // One slot per question from the start: the answer always comes back in
    // question order, however far the asking got.
    let mut responses: Vec<Value> = questions
        .iter()
        .map(|question| response_json(question, "unanswered", None))
        .collect();
    // The deadline is shared by the whole call, split evenly so an unanswered
    // first question cannot starve the rest.
    let deadline = Instant::now() + runtime.clarify_timeout;
    let mut outcome = "submitted";

    for (index, question) in questions.iter().enumerate() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let share = remaining / (total - index) as u32;
        if share.is_zero() {
            outcome = "timed_out";
            break;
        }
        if runtime.cancel.is_cancelled() {
            outcome = "cancelled";
            break;
        }
        if !runtime.clarify_available || runtime.events.receiver_count() == 0 {
            outcome = "unavailable";
            break;
        }

        let (answer_tx, answer_rx) = oneshot::channel();
        let clarify_id = short_id();
        let pending = PendingClarify::new(
            clarify_id.clone(),
            question.text.clone(),
            question.choices.clone(),
            question.multi_select,
            index,
            total,
            telegram_chat_id(runtime.origin.as_ref()),
            answer_tx,
        );
        if !runtime.session.begin_clarify(pending) {
            // Serial tool calls make this unreachable; report rather than
            // overwrite another question's answer channel.
            runtime.session.clear_clarify(&clarify_id);
            return json!({
                "error": "另一个提问尚未结束，请等待它完成后再问",
                "outcome": "error",
            });
        }
        let requested = TurnEvent::ClarifyRequested {
            session_id: runtime.session.id.clone(),
            clarify_id: clarify_id.clone(),
            question: question.text.clone(),
            choices: question.choices.clone(),
            multi_select: question.multi_select,
            index,
            total,
            chat_id: telegram_chat_id(runtime.origin.as_ref()),
        };
        if runtime.events.send(requested).is_err() {
            runtime.session.clear_clarify(&clarify_id);
            outcome = "unavailable";
            break;
        }

        let wait = tokio::time::timeout(share, async {
            tokio::select! {
                answer = answer_rx => match answer {
                    Ok(values) => WaitOutcome::Answered(values),
                    Err(_) => WaitOutcome::Cancelled,
                },
                _ = runtime.cancel.cancelled() => WaitOutcome::Cancelled,
            }
        })
        .await;

        let (status, values) = match wait {
            Ok(WaitOutcome::Answered(values)) => {
                let values = clean_answer(values);
                match values.is_empty() {
                    true => ("skipped", None),
                    false => ("answered", Some(values)),
                }
            }
            Ok(WaitOutcome::Cancelled) => {
                runtime.session.clear_clarify(&clarify_id);
                let _ = runtime.events.send(TurnEvent::ClarifySettled {
                    clarify_id,
                    reason: "cancelled".to_string(),
                    detail: None,
                });
                outcome = "cancelled";
                break;
            }
            Err(_) => {
                runtime.session.clear_clarify(&clarify_id);
                let _ = runtime.events.send(TurnEvent::ClarifySettled {
                    clarify_id,
                    reason: "timed_out".to_string(),
                    detail: None,
                });
                outcome = "timed_out";
                break;
            }
        };

        runtime.session.clear_clarify(&clarify_id);
        let detail = values.as_ref().map(|values| values.join(", "));
        let _ = runtime.events.send(TurnEvent::ClarifySettled {
            clarify_id,
            reason: status.to_string(),
            detail,
        });
        responses[index] = response_json(question, status, values);
    }

    json!({ "responses": responses, "outcome": outcome })
}

/// Drop blank answers. An empty line is not an answer: the model must see
/// `skipped`/`unanswered`, never `answered` with an empty string.
fn clean_answer(values: Vec<String>) -> Vec<String> {
    values
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect()
}

fn response_json(question: &Question, status: &str, values: Option<Vec<String>>) -> Value {
    let answer = match values {
        Some(values) if question.multi_select => json!(values),
        Some(values) => json!(values.into_iter().next().unwrap_or_default()),
        None => Value::Null,
    };
    let offered = question.choices.as_ref().map(|choices| {
        choices
            .iter()
            .map(|choice| choice.label.clone())
            .collect::<Vec<_>>()
    });
    json!({
        "question": question.text,
        "choices_offered": offered,
        "status": status,
        "user_response": answer,
    })
}

/// Normalize and reject what a surface cannot render or answer unambiguously.
/// Truncating silently would make `choices_offered` lie about what was shown,
/// so anything over the limits is an error the model can fix.
fn normalize(args: ClarifyArgs) -> Result<Vec<Question>, String> {
    if args.questions.is_empty() {
        return Err("questions 至少需要 1 项".to_string());
    }
    if args.questions.len() > MAX_QUESTIONS {
        return Err(format!("questions 最多 {MAX_QUESTIONS} 项"));
    }
    let mut questions = Vec::with_capacity(args.questions.len());
    for (index, item) in args.questions.into_iter().enumerate() {
        let text = item.question.trim().to_string();
        if text.is_empty() {
            return Err(format!("questions[{index}].question 不能为空"));
        }
        let choices = match item.choices {
            // Absent or empty asks an open-ended question.
            None => None,
            // An empty array is the same as omitting it.
            Some(choices) if choices.is_empty() => None,
            Some(choices) => {
                let mut normalized = Vec::with_capacity(choices.len());
                for (position, choice) in choices.into_iter().enumerate() {
                    let (label, description, preview) = match choice {
                        ClarifyChoiceArgs::Label(label) => (label, None, None),
                        ClarifyChoiceArgs::Rich(rich) => {
                            (rich.label, rich.description, rich.preview)
                        }
                    };
                    let label = label.trim().to_string();
                    if label.is_empty() {
                        continue;
                    }
                    if label.chars().count() > MAX_CHOICE_CHARS {
                        return Err(format!(
                            "questions[{index}].choices[{position}] 有 {} 个字符，上限 {MAX_CHOICE_CHARS}；把细节移进 question 文本后重发",
                            label.chars().count()
                        ));
                    }
                    let description = clean_detail(
                        description,
                        MAX_CHOICE_DETAIL_CHARS,
                        &format!("questions[{index}].choices[{position}].description"),
                    )?;
                    let preview = clean_detail(
                        preview,
                        MAX_CHOICE_PREVIEW_CHARS,
                        &format!("questions[{index}].choices[{position}].preview"),
                    )?;
                    let mut choice = ClarifyChoice::new(label);
                    choice.description = description;
                    choice.preview = preview;
                    normalized.push(choice);
                }
                if normalized.is_empty() {
                    return Err(format!(
                        "questions[{index}].choices 全为空；填入真实选项，或省略 choices 改为开放式提问"
                    ));
                }
                if normalized.len() > MAX_CHOICES {
                    return Err(format!(
                        "questions[{index}].choices 最多 {MAX_CHOICES} 项；把次要选项拆成另一个问题"
                    ));
                }
                Some(normalized)
            }
        };
        questions.push(Question {
            text,
            multi_select: item.multi_select.unwrap_or(false) && choices.is_some(),
            choices,
        });
    }
    Ok(questions)
}

fn clean_detail(
    value: Option<String>,
    limit: usize,
    field: &str,
) -> Result<Option<String>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > limit {
        return Err(format!(
            "{field} 有 {} 个字符，上限 {limit}",
            trimmed.chars().count()
        ));
    }
    Ok(Some(trimmed.to_string()))
}

fn short_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..10].to_string()
}

fn telegram_chat_id(origin: Option<&crate::channel::ChannelRoute>) -> Option<i64> {
    origin.and_then(crate::channel::ChannelRoute::telegram_chat_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(value: Value) -> Result<Vec<Question>, String> {
        normalize(serde_json::from_value::<ClarifyArgs>(value).unwrap())
    }

    #[test]
    fn rejects_more_than_five_questions() {
        let questions = (0..6)
            .map(|index| json!({"question": format!("q{index}")}))
            .collect::<Vec<_>>();
        let err = parse(json!({"questions": questions})).unwrap_err();
        assert!(err.contains("最多 5"), "{err}");
    }

    #[test]
    fn rejects_more_than_four_choices_instead_of_truncating() {
        let err = parse(json!({"questions": [{
            "question": "pick",
            "choices": ["a", "b", "c", "d", "e"]
        }]}))
        .unwrap_err();
        assert!(err.contains("最多 4"), "{err}");
    }

    #[test]
    fn blank_choices_are_an_error_not_a_silent_open_question() {
        let err = parse(json!({"questions": [{
            "question": "为什么？",
            "choices": ["  ", ""]
        }]}))
        .unwrap_err();
        assert!(err.contains("全为空"), "{err}");
        // Omitting the field, or an empty array, stays open-ended.
        let questions =
            parse(json!({"questions": [{"question": "为什么？", "choices": []}]})).unwrap();
        assert!(questions[0].choices.is_none());
        assert!(!questions[0].multi_select);
    }

    #[test]
    fn overlong_choice_is_rejected_with_its_position() {
        let long = "x".repeat(MAX_CHOICE_CHARS + 1);
        let err = parse(json!({"questions": [{
            "question": "pick",
            "choices": ["a", long]
        }]}))
        .unwrap_err();
        assert!(err.contains("choices[1]"), "{err}");
        assert!(err.contains(&MAX_CHOICE_CHARS.to_string()), "{err}");
    }

    #[test]
    fn multi_select_survives_with_choices() {
        let questions = parse(json!({"questions": [{
            "question": "pick",
            "choices": ["a", "b"],
            "multi_select": true
        }]}))
        .unwrap();
        assert!(questions[0].multi_select);
        assert_eq!(questions[0].choices.as_ref().unwrap().len(), 2);
    }

    #[test]
    fn rich_choices_keep_labels_separate_from_presentation_hints() {
        let questions = parse(json!({"questions": [{
            "question": "**选哪个**？",
            "choices": [
                "纯文本",
                {
                    "label": "带说明",
                    "description": "看起来更好",
                    "preview": "![图](https://example.com/a.png)"
                }
            ]
        }]}))
        .unwrap();
        let choices = questions[0].choices.as_ref().unwrap();
        assert_eq!(choices[0], ClarifyChoice::new("纯文本"));
        assert_eq!(choices[1].label, "带说明");
        assert_eq!(choices[1].description.as_deref(), Some("看起来更好"));
        assert_eq!(
            choices[1].preview.as_deref(),
            Some("![图](https://example.com/a.png)")
        );
    }

    #[test]
    fn overlong_choice_detail_is_rejected_with_its_field() {
        let long = "x".repeat(MAX_CHOICE_DETAIL_CHARS + 1);
        let err = parse(json!({"questions": [{
            "question": "pick",
            "choices": [{"label": "a", "description": long}]
        }]}))
        .unwrap_err();
        assert!(err.contains("choices[0].description"), "{err}");
    }

    #[test]
    fn chat_id_comes_only_from_a_telegram_origin() {
        use crate::channel::ChannelRoute;
        assert_eq!(
            telegram_chat_id(Some(&ChannelRoute::Telegram { chat_id: 42 })),
            Some(42)
        );
        assert_eq!(
            telegram_chat_id(Some(&ChannelRoute::WebUi {
                session_id: "s1".to_string()
            })),
            None
        );
        assert_eq!(telegram_chat_id(Some(&ChannelRoute::Local)), None);
        assert_eq!(telegram_chat_id(None), None);
    }
}
