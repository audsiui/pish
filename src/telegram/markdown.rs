use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

/// Convert CommonMark/GFM to Telegram MarkdownV2.
///
/// Telegram does not auto-detect Markdown: the message must be sent with
/// `parse_mode = MarkdownV2` and every literal special character escaped.
/// This renderer walks pulldown-cmark events and emits the subset Telegram
/// understands; unsupported blocks (tables, task lists) degrade to text.
pub fn to_markdown_v2(input: &str) -> String {
    #[cfg(test)]
    crate::perf::bump_markdown_render();
    let input = crate::telegram::table::wrap_tables(input);
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    options.insert(Options::ENABLE_GFM);

    let mut out = String::with_capacity(input.len() + input.len() / 3);
    let mut links: Vec<String> = Vec::new();
    let mut lists: Vec<Option<u64>> = Vec::new();
    let mut quote_depth = 0usize;
    let mut in_code_block = false;
    let mut at_line_start = true;
    let mut first_table_cell = true;

    for event in Parser::new_ext(input.as_ref(), options) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => {}
                Tag::Heading { .. } => out.push('*'),
                Tag::BlockQuote(_) => {
                    quote_depth += 1;
                    if !at_line_start {
                        out.push('\n');
                    }
                    out.push_str("> ");
                    at_line_start = false;
                }
                Tag::CodeBlock(kind) => {
                    in_code_block = true;
                    out.push_str("```");
                    if let CodeBlockKind::Fenced(lang) = kind {
                        push_escape_code(&mut out, &lang);
                    }
                    out.push('\n');
                    at_line_start = true;
                }
                Tag::List(start) => {
                    if !at_line_start {
                        out.push('\n');
                    }
                    lists.push(start);
                    at_line_start = true;
                }
                Tag::Item => {
                    let indent = "  ".repeat(lists.len().saturating_sub(1));
                    out.push_str(&indent);
                    match lists.last_mut() {
                        Some(Some(number)) => {
                            let current = *number;
                            out.push_str(&format!("{current}\\. "));
                            *number += 1;
                        }
                        _ => out.push_str("• "),
                    }
                    at_line_start = false;
                }
                Tag::Emphasis => out.push('_'),
                Tag::Strong => out.push('*'),
                Tag::Strikethrough => out.push('~'),
                Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                    links.push(dest_url.to_string());
                    out.push('[');
                    at_line_start = false;
                }
                Tag::Table(_) => {}
                Tag::TableHead | Tag::TableRow => {
                    if !at_line_start {
                        out.push('\n');
                    }
                    first_table_cell = true;
                    at_line_start = true;
                }
                Tag::TableCell => {
                    if !first_table_cell {
                        out.push_str(" \\| ");
                    }
                    first_table_cell = false;
                }
                Tag::HtmlBlock
                | Tag::FootnoteDefinition(_)
                | Tag::DefinitionList
                | Tag::DefinitionListTitle
                | Tag::DefinitionListDefinition
                | Tag::Superscript
                | Tag::Subscript
                | Tag::MetadataBlock(_) => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => {
                    if quote_depth > 0 || !lists.is_empty() {
                        out.push('\n');
                    } else {
                        out.push_str("\n\n");
                    }
                    at_line_start = true;
                }
                TagEnd::Heading(_) => {
                    out.push_str("*\n\n");
                    at_line_start = true;
                }
                TagEnd::BlockQuote(_) => {
                    quote_depth = quote_depth.saturating_sub(1);
                    if !at_line_start {
                        out.push('\n');
                    }
                    at_line_start = true;
                }
                TagEnd::CodeBlock => {
                    in_code_block = false;
                    out.push_str("```\n");
                    at_line_start = true;
                }
                TagEnd::List(_) => {
                    lists.pop();
                    if !at_line_start {
                        out.push('\n');
                    }
                    at_line_start = true;
                }
                TagEnd::Item => {
                    if !at_line_start {
                        out.push('\n');
                    }
                    at_line_start = true;
                }
                TagEnd::Emphasis => out.push('_'),
                TagEnd::Strong => out.push('*'),
                TagEnd::Strikethrough => out.push('~'),
                TagEnd::Link | TagEnd::Image => {
                    let url = links.pop().unwrap_or_default();
                    out.push_str("](");
                    push_escape_url(&mut out, &url);
                    out.push(')');
                    at_line_start = false;
                }
                TagEnd::Table | TagEnd::TableHead | TagEnd::TableRow => {
                    if !at_line_start {
                        out.push('\n');
                    }
                    at_line_start = true;
                }
                _ => {}
            },
            Event::Text(text) => {
                if in_code_block {
                    push_escape_code(&mut out, &text);
                } else {
                    // MarkdownV2 has no math and no spoiler syntax of its own.
                    let prose = crate::telegram::latex::normalize_latex_mdv2(&text);
                    push_escaped_with_spoilers(&mut out, &prose);
                }
                at_line_start = text.ends_with('\n');
            }
            Event::Code(code) => {
                out.push('`');
                push_escape_code(&mut out, &code);
                out.push('`');
                at_line_start = false;
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                push_escaped_v2(&mut out, &html);
                at_line_start = false;
            }
            Event::FootnoteReference(name) => {
                let label = format!("[^{name}]");
                push_escaped_v2(&mut out, &label);
                at_line_start = false;
            }
            Event::SoftBreak | Event::HardBreak => {
                out.push('\n');
                if quote_depth > 0 {
                    out.push_str("> ");
                }
                at_line_start = true;
            }
            Event::Rule => {
                out.push_str("———\n\n");
                at_line_start = true;
            }
            Event::TaskListMarker(checked) => {
                out.push_str(if checked { "☑ " } else { "☐ " });
                at_line_start = false;
            }
            _ => {}
        }
    }

    let trimmed = out.trim();
    if trimmed.len() == out.len() && !out.contains("\n\n\n") {
        return out;
    }
    let mut result = String::with_capacity(trimmed.len());
    let mut newlines = 0usize;
    for ch in trimmed.chars() {
        if ch == '\n' {
            newlines += 1;
            if newlines <= 2 {
                result.push(ch);
            }
        } else {
            newlines = 0;
            result.push(ch);
        }
    }
    result
}

fn is_v2_special(ch: char) -> bool {
    matches!(
        ch,
        '\\' | '_'
            | '*'
            | '['
            | ']'
            | '('
            | ')'
            | '~'
            | '`'
            | '>'
            | '#'
            | '+'
            | '-'
            | '='
            | '|'
            | '{'
            | '}'
            | '.'
            | '!'
    )
}

fn push_escaped_v2(out: &mut String, text: &str) {
    if !text
        .bytes()
        .any(|byte| byte < 0x80 && is_v2_special(byte as char))
    {
        out.push_str(text);
        return;
    }
    for ch in text.chars() {
        if is_v2_special(ch) {
            out.push('\\');
        }
        out.push(ch);
    }
}

fn push_escaped_chars(out: &mut String, chars: &[char]) {
    for &ch in chars {
        if is_v2_special(ch) {
            out.push('\\');
        }
        out.push(ch);
    }
}

/// Escape prose, keeping paired `||...||` as the spoiler entity Telegram
/// understands. An unpaired `||` is an ordinary escaped pipe.
fn push_escaped_with_spoilers(out: &mut String, text: &str) {
    if !text.contains("||") {
        push_escaped_v2(out, text);
        return;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut plain_start = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '\\' {
            i += 2;
            continue;
        }
        if chars[i] == '|' && chars.get(i + 1) == Some(&'|') {
            let mut end = i + 2;
            while end + 1 < chars.len() && !(chars[end] == '|' && chars[end + 1] == '|') {
                end += 1;
            }
            if end + 1 < chars.len() && end > i + 2 {
                push_escaped_chars(out, &chars[plain_start..i]);
                out.push_str("||");
                push_escaped_chars(out, &chars[i + 2..end]);
                out.push_str("||");
                i = end + 2;
                plain_start = i;
                continue;
            }
        }
        i += 1;
    }
    push_escaped_chars(out, &chars[plain_start..]);
}

fn push_escape_code(out: &mut String, text: &str) {
    if !text.contains(['\\', '`']) {
        out.push_str(text);
        return;
    }
    for ch in text.chars() {
        if ch == '\\' || ch == '`' {
            out.push('\\');
        }
        out.push(ch);
    }
}

fn push_escape_url(out: &mut String, url: &str) {
    if !url.contains(['\\', ')']) {
        out.push_str(url);
        return;
    }
    for ch in url.chars() {
        if ch == '\\' || ch == ')' {
            out.push('\\');
        }
        out.push(ch);
    }
}

/// Every character MarkdownV2 escapes with a leading backslash.
const MDV2_SPECIAL: &str = r"_*[]()~`>#+-=|{}.!\";

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Strip MarkdownV2 escapes and formatting markers for the plain-text fallback.
///
/// A literal `\*` stays literal: unescaping first would let a pair of escaped
/// asterisks delete itself as bold. `_` only pairs on word boundaries, so
/// `snake_case` survives.
pub(crate) fn strip_markdown_v2(text: &str) -> String {
    strip_mdv2_chars(&text.chars().collect::<Vec<_>>())
}

/// The reader-visible text: [`strip_markdown_v2`] with block-level fence lines
/// dropped too. Splitting a reply legitimately duplicates fence markers (it must
/// close and reopen the code block), and a fence is structure, not content.
#[cfg(test)]
pub(crate) fn plain_text(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        if line.trim_start().starts_with("```") {
            continue;
        }
        kept.push_str(line);
    }
    strip_markdown_v2(&kept)
}

/// Reader-visible text with every whitespace run collapsed to one space.
///
/// Splitting inside a fenced block must close the block on its own line and
/// reopen it on the next, which adds exactly one line break to the visible code.
/// Collapsing whitespace is what lets the no-content-lost property be stated
/// without pretending structure is content.
#[cfg(test)]
pub(crate) fn plain_squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_mdv2_chars(chars: &[char]) -> String {
    let mut out = String::with_capacity(chars.len());
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\\'
            && let Some(&next) = chars.get(i + 1)
            && MDV2_SPECIAL.contains(next)
        {
            out.push(next);
            i += 2;
            continue;
        }
        if let Some((content, next)) = stripped_pair(chars, i) {
            out.push_str(&strip_mdv2_chars(&chars[content]));
            i = next;
            continue;
        }
        out.push(ch);
        i += 1;
    }
    out
}

/// The span of a paired marker opening at `start`, plus where the text resumes.
fn stripped_pair(chars: &[char], start: usize) -> Option<(std::ops::Range<usize>, usize)> {
    let starts_with = |marker: &str| {
        marker
            .chars()
            .enumerate()
            .all(|(offset, expected)| chars.get(start + offset) == Some(&expected))
    };
    // `**` before `*`: bold opens with the longer run.
    let marker: &str = if starts_with("**") {
        "**"
    } else if chars[start] == '*' {
        "*"
    } else if chars[start] == '~' {
        "~"
    } else if starts_with("||") {
        "||"
    } else if chars[start] == '_' && (start == 0 || !is_word_char(chars[start - 1])) {
        "_"
    } else {
        return None;
    };
    let content_start = start + marker.len();
    let closing = closing_marker(chars, content_start, marker)?;
    if closing == content_start {
        return None;
    }
    if marker == "_" && chars.get(closing + 1).is_some_and(|ch| is_word_char(*ch)) {
        return None;
    }
    Some((content_start..closing, closing + marker.len()))
}

fn closing_marker(chars: &[char], from: usize, marker: &str) -> Option<usize> {
    let mark = marker.chars().next()?;
    let paired = marker.len() > 1;
    let mut i = from;
    while i < chars.len() {
        if chars[i] == '\\' {
            i += 2;
            continue;
        }
        if chars[i] == mark {
            if !paired || chars.get(i + 1) == Some(&mark) {
                return Some(i);
            }
            return None;
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_bold_italic_code_and_link() {
        let out = to_markdown_v2("**bold** _italic_ `code` [link](https://example.com/a)");
        assert_eq!(out, "*bold* _italic_ `code` [link](https://example.com/a)");
    }

    #[test]
    fn escapes_plain_special_characters() {
        let out = to_markdown_v2("a_b*c[d] (e)");
        assert!(out.contains("a\\_b\\*c\\[d\\] \\(e\\)"), "{out}");
    }

    #[test]
    fn code_block_keeps_content() {
        let out = to_markdown_v2("```powershell\nGet-ChildItem | Select-Object Name\n```");
        assert!(out.starts_with("```powershell\n"), "{out}");
        assert!(out.contains("Get-ChildItem | Select-Object Name"), "{out}");
        assert!(out.ends_with("```"), "{out}");
    }

    #[test]
    fn headings_and_lists() {
        let out = to_markdown_v2("# Title\n\n- one\n- two");
        assert!(out.contains("*Title*"), "{out}");
        assert!(out.contains("• one"), "{out}");
        assert!(out.contains("• two"), "{out}");
    }

    #[test]
    fn table_becomes_headings_and_bullets() {
        let out = to_markdown_v2("| a | b |\n|---|---|\n| row | 1 | 2 |");
        assert!(!out.contains(" | "), "raw cell separator survived: {out}");
        assert!(out.contains("*row*"), "{out}");
        assert!(out.contains("• a: 1"), "{out}");
        assert!(out.contains("• b: 2"), "{out}");
    }

    #[test]
    fn table_inside_a_quote_escapes_its_cells() {
        // The rewriter does not see a quoted table (its separator row is
        // prefixed), so the renderer itself must escape the cell separator.
        let out = to_markdown_v2("> | a | b |\n> | --- | --- |\n> | 1 | 2 |");
        assert!(out.contains("\\|"), "{out}");
        assert!(!out.contains(" | "), "unescaped separator leaked: {out}");
    }

    #[test]
    fn plain_fallback_strips_markers_but_keeps_escaped_ones() {
        assert_eq!(strip_markdown_v2(r"a \*b\* *c* ||d||"), "a *b* c d");
        assert_eq!(
            strip_markdown_v2(r"*bold* _italic_ ~gone~"),
            "bold italic gone"
        );
        // Word-bounded italics only: an identifier keeps its underscores.
        assert_eq!(strip_markdown_v2("snake_case_name"), "snake_case_name");
    }

    #[test]
    fn spoilers_stay_a_spoiler_entity() {
        let out = to_markdown_v2("a ||secret|| b");
        assert!(out.contains("||secret||"), "{out}");
        assert!(!out.contains("\\|"), "{out}");
        // An unpaired `||` is just two escaped pipes.
        let out = to_markdown_v2("a || dangling");
        assert!(!out.contains("||"), "{out}");
    }

    #[test]
    fn latex_macros_render_but_code_keeps_them() {
        let out = to_markdown_v2(r"A \rightarrow B");
        assert!(out.contains("A → B"), "{out}");
        let out = to_markdown_v2("`\\leq`");
        assert!(out.contains("\\leq"), "{out}");
        let out = to_markdown_v2(r"$x \leq y$");
        assert!(out.contains("x ≤ y"), "{out}");
        assert!(!out.contains('$'), "{out}");
    }

    #[test]
    fn malformed_markdown_does_not_panic() {
        let _ = to_markdown_v2("**unclosed `code");
    }
}
