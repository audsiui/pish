//! Answering a pending `clarify` question from typed text.
//!
//! One implementation for typed answers on the Telegram surface: the same
//! tokens, the same `(Recommended)` handling, the same three outcomes. Telegram
//! only renders the question; what a typed reply means is decided here.
//!
//! Mirrors `hermes-agent/approval/clarify_gateway.py`
//! (`attempt_text_response`): a selection-shaped reply that does not resolve is
//! *rejected* (the question stays armed so the user can retry), while anything
//! else is prose — the caller cancels the question and routes the message
//! normally, because a redirect cannot drain while the tool is blocked.

/// What a typed line means for the pending question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextAnswer {
    /// Resolved to these option labels (empty = the user skipped).
    Answer(Vec<String>),
    /// Looks like a pick, but no option matches: keep the question armed.
    InvalidSelection,
    /// Unrelated text: cancel the question and route the message normally.
    Prose,
}

pub const SKIP_WORD: &str = "skip";
pub const SKIP_WORD_ZH: &str = "跳过";
pub const RECOMMENDED_LABEL: &str = "(Recommended)";

/// Strip the presentation-only recommendation suffix; idempotent, and applied
/// to both the card and the reply so a displayed label maps back to the raw
/// option the model sees in `user_response`.
pub fn strip_recommended(text: &str) -> &str {
    let text = text.trim();
    text.strip_suffix(RECOMMENDED_LABEL)
        .map(str::trim)
        .unwrap_or(text)
}

/// The choices as a surface shows them: the first of two or more options is
/// the recommendation, a lone option has nothing to prefer it over.
pub fn display_choices(choices: &[String]) -> Vec<String> {
    choices
        .iter()
        .enumerate()
        .map(|(index, choice)| {
            let bare = strip_recommended(choice);
            if index == 0 && choices.len() > 1 && !choice.trim().ends_with(RECOMMENDED_LABEL) {
                format!("{bare} {RECOMMENDED_LABEL}")
            } else if choice.trim().ends_with(RECOMMENDED_LABEL) {
                // Already decorated (or the label is part of the text): never
                // double the suffix, never drop it either.
                choice.trim().to_string()
            } else {
                bare.to_string()
            }
        })
        .collect()
}

/// One numbered card body shared by every surface. `hint` is the surface's own
/// instruction line, appended after the options.
pub fn render_question(
    question: &str,
    choices: &[String],
    index: usize,
    total: usize,
    hint: &str,
) -> String {
    let mut text = format!("❓ {question}");
    if total > 1 && index < total {
        text.push_str(&format!("\n（问题 {} / {}）", index + 1, total));
    }
    if choices.is_empty() {
        text.push_str("\n\n请直接输入回答。");
        return text;
    }
    for (position, choice) in display_choices(choices).iter().enumerate() {
        text.push_str(&format!("\n{}. {choice}", position + 1));
    }
    text.push('\n');
    text.push_str(hint);
    text
}

/// Classify and resolve one typed reply against the pending question.
///
/// Order matters and matches the reference implementation: the skip word, then
/// a whole-line option match (a label may contain spaces), then numbered or
/// comma-separated tokens, and only then prose.
pub fn parse_text_answer(
    choices: &[String],
    multi_select: bool,
    awaiting_text: bool,
    line: &str,
) -> TextAnswer {
    let text = line.trim();
    if text.is_empty() {
        return TextAnswer::Prose;
    }
    // Open-ended, or the user typed after choosing "Other": the line is the
    // answer verbatim, whatever it looks like.
    if awaiting_text || choices.is_empty() {
        return TextAnswer::Answer(vec![text.to_string()]);
    }
    if let Some(choice) = choices
        .iter()
        .find(|choice| strip_recommended(choice).eq_ignore_ascii_case(strip_recommended(text)))
    {
        return TextAnswer::Answer(vec![choice.clone()]);
    }
    if is_skip_word(text) {
        return TextAnswer::Answer(Vec::new());
    }
    // Only a selection-shaped reply is rejected for retry; everything else is
    // prose the caller routes as a normal message.
    let tokens = selection_tokens(text);
    let Some(tokens) = tokens else {
        return TextAnswer::Prose;
    };
    let mut values: Vec<String> = Vec::with_capacity(tokens.len());
    for token in tokens {
        let Some(label) = resolve_token(choices, token) else {
            return TextAnswer::InvalidSelection;
        };
        if !values.contains(&label) {
            values.push(label);
        }
    }
    if multi_select {
        return TextAnswer::Answer(values);
    }
    // A single-select question takes exactly one option; `1,2` is not a
    // half-answer to guess at.
    match values.len() {
        1 => TextAnswer::Answer(values),
        _ => TextAnswer::InvalidSelection,
    }
}

/// The pieces of a reply that reads as a pick: comma-separated tokens, or
/// whitespace-separated numbers. `None` means the reply is prose.
fn selection_tokens(text: &str) -> Option<Vec<&str>> {
    let comma_separated: Vec<&str> = text
        .split([',', '，'])
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .collect();
    if comma_separated.len() > 1 {
        return Some(comma_separated);
    }
    let token = comma_separated.first().copied().unwrap_or(text);
    if token.parse::<usize>().is_ok() {
        return Some(vec![token]);
    }
    let numbers: Vec<&str> = token
        .split_whitespace()
        .filter(|part| !part.is_empty())
        .collect();
    (numbers.len() > 1 && numbers.iter().all(|part| part.parse::<usize>().is_ok()))
        .then_some(numbers)
}

fn is_skip_word(text: &str) -> bool {
    text.eq_ignore_ascii_case(SKIP_WORD) || text == SKIP_WORD_ZH
}

/// `1`-based number, or a label — with or without the recommendation suffix.
fn resolve_token(choices: &[String], token: &str) -> Option<String> {
    if let Ok(number) = token.parse::<usize>() {
        return (1..=choices.len())
            .contains(&number)
            .then(|| choices[number - 1].clone());
    }
    choices
        .iter()
        .find(|choice| strip_recommended(choice).eq_ignore_ascii_case(strip_recommended(token)))
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choices(labels: &[&str]) -> Vec<String> {
        labels.iter().map(|label| label.to_string()).collect()
    }

    #[test]
    fn numbers_and_labels_resolve_to_raw_choices() {
        let options = choices(&["测试 (Recommended)", "生产"]);
        assert_eq!(
            parse_text_answer(&options, false, false, "1"),
            TextAnswer::Answer(vec!["测试 (Recommended)".to_string()])
        );
        assert_eq!(
            parse_text_answer(&options, false, false, "生产"),
            TextAnswer::Answer(vec!["生产".to_string()])
        );
        assert_eq!(
            parse_text_answer(&options, false, false, "测试"),
            TextAnswer::Answer(vec!["测试 (Recommended)".to_string()])
        );
    }

    #[test]
    fn labels_with_spaces_match_whole_line_and_inside_comma_lists() {
        let options = choices(&["生产 环境", "测试"]);
        assert_eq!(
            parse_text_answer(&options, false, false, "生产 环境"),
            TextAnswer::Answer(vec!["生产 环境".to_string()])
        );
        assert_eq!(
            parse_text_answer(&options, true, false, "生产 环境,测试"),
            TextAnswer::Answer(vec!["生产 环境".to_string(), "测试".to_string()])
        );
    }

    #[test]
    fn selection_shaped_but_unresolvable_is_kept_armed() {
        let options = choices(&["a", "b"]);
        assert_eq!(
            parse_text_answer(&options, false, false, "9"),
            TextAnswer::InvalidSelection
        );
        assert_eq!(
            parse_text_answer(&options, false, false, "1,2"),
            TextAnswer::InvalidSelection
        );
        assert_eq!(
            parse_text_answer(&options, true, false, "1,9"),
            TextAnswer::InvalidSelection
        );
    }

    #[test]
    fn unrelated_text_is_prose() {
        let options = choices(&["a", "b"]);
        assert_eq!(
            parse_text_answer(&options, false, false, "先别部署"),
            TextAnswer::Prose
        );
    }

    #[test]
    fn skip_word_is_a_skip_unless_it_is_an_option() {
        let options = choices(&["run", "skip"]);
        assert_eq!(
            parse_text_answer(&options, false, false, "skip"),
            TextAnswer::Answer(vec!["skip".to_string()])
        );
        let other = choices(&["run", "stop"]);
        assert_eq!(
            parse_text_answer(&other, false, false, "SKIP"),
            TextAnswer::Answer(Vec::new())
        );
        // Open-ended questions have nothing to skip.
        assert_eq!(
            parse_text_answer(&[], false, false, "skip"),
            TextAnswer::Answer(vec!["skip".to_string()])
        );
    }

    #[test]
    fn awaiting_text_takes_the_line_verbatim() {
        let options = choices(&["a", "b"]);
        assert_eq!(
            parse_text_answer(&options, false, true, "1,3 因为"),
            TextAnswer::Answer(vec!["1,3 因为".to_string()])
        );
    }

    #[test]
    fn display_marks_only_the_first_of_several() {
        assert_eq!(
            display_choices(&choices(&["a", "b"])),
            choices(&["a (Recommended)", "b"])
        );
        assert_eq!(display_choices(&choices(&["only"])), choices(&["only"]));
        assert_eq!(
            display_choices(&choices(&["a (Recommended)", "b"])),
            choices(&["a (Recommended)", "b"])
        );
    }
}
