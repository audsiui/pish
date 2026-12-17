//! GFM pipe tables rewritten into Telegram-friendly bullet groups.
//!
//! MarkdownV2 has no table syntax: Telegram either refuses a `| a | b |` block
//! (`can't parse entities`) or shows escaped pipes.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::LazyLock;

use super::rich::{Fence, closes_fence, fence_opener};

use regex::Regex;

/// Optional outer pipes, dash cells with optional alignment colons, and at
/// least one internal `|` so a lone `---` rule is not a separator.
static SEPARATOR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*\|?\s*:?-+:?\s*(?:\|\s*:?-+:?\s*){1,}\|?\s*$").expect("static regex is valid")
});

pub(crate) fn is_separator(line: &str) -> bool {
    SEPARATOR.is_match(line)
}

/// A line that could plausibly be a table data row.
pub(crate) fn is_row(line: &str) -> bool {
    line.trim().contains('|')
}

/// Split a GFM row on unescaped pipes outside matched inline-code spans.
///
/// A naive `split('|')` miscounts columns in `\`ls | grep\``, `a \| b` and
/// `don`t | it`s`, where a pipe is escaped, inside code, or between two
/// backticks typed as apostrophes.
pub(crate) fn split_row(line: &str) -> Vec<String> {
    let row: Vec<char> = line.chars().collect();
    let len = row.len();

    // Backtick runs indexed by width: an unmatched tick must not rescan the
    // rest of a long, model-generated row.
    let mut next_run: HashMap<usize, usize> = HashMap::new();
    let mut matching_ends: HashMap<usize, usize> = HashMap::new();
    let mut cursor = len;
    while cursor > 0 {
        cursor -= 1;
        if row[cursor] != '`' {
            continue;
        }
        let end = cursor + 1;
        let mut start = cursor;
        while start > 0 && row[start - 1] == '`' {
            start -= 1;
        }
        cursor = start;
        let width = end - start;
        if width > 1
            && let Some(&next) = next_run.get(&(width - 1))
        {
            // The opener left after an escaped first tick.
            matching_ends.insert(start + 1, next);
        }
        if let Some(&next) = next_run.get(&width) {
            matching_ends.insert(start, next);
        }
        next_run.insert(width, end);
    }

    // A span may hold a spaced pipe (`ls | grep`), but backticks used as
    // apostrophes in two cells (`don`t | it`s`) never pair across one.
    let mut cell_edges: Vec<usize> = Vec::new();
    let mut i = 0usize;
    while i + 2 < len {
        if row[i] == ' ' && row[i + 1] == '|' && row[i + 2] == ' ' {
            cell_edges.push(i + 1);
            i += 3;
        } else {
            i += 1;
        }
    }

    let mut separators: Vec<usize> = Vec::new();
    let mut i = 0usize;
    while i < len {
        if row[i] == '\\' {
            let slash_start = i;
            while i < len && row[i] == '\\' {
                i += 1;
            }
            if (i - slash_start) % 2 == 1 && i < len {
                i += 1; // the next character is escaped, including a pipe or backtick
            }
            continue;
        }
        if row[i] == '`' {
            let mut end = i + 1;
            while end < len && row[end] == '`' {
                end += 1;
            }
            if let Some(&closing_end) = matching_ends.get(&i) {
                let edge = cell_edges.partition_point(|&edge| edge < end);
                let within_cell = edge == cell_edges.len()
                    || cell_edges[edge] >= closing_end.saturating_sub(end - i);
                if within_cell || !not_a_code_span(&row, i, end, closing_end) {
                    i = closing_end;
                    continue;
                }
            }
            i = end; // an unmatched or cross-cell tick is literal
            continue;
        }
        if row[i] == '|' {
            separators.push(i);
        }
        i += 1;
    }

    let mut start = 0usize;
    let mut end = len;
    if let Some(&first) = separators.first()
        && blank(&row[..first])
    {
        start = first + 1;
    }
    if let Some(&last) = separators.last()
        && blank(&row[last + 1..])
    {
        end = last;
    }
    if start > end {
        return vec![String::new()];
    }

    let mut cells: Vec<String> = Vec::new();
    let mut cell_start = start;
    for separator in separators {
        if start <= separator && separator < end {
            cells.push(collect(&row[cell_start..separator]));
            cell_start = separator + 1;
        }
    }
    cells.push(collect(&row[cell_start.min(row.len())..end]));
    cells
}

/// Rewrite every pipe table outside fenced code into bold-heading bullet groups.
pub(crate) fn wrap_tables(input: &str) -> Cow<'_, str> {
    if !input.contains('|') || !input.contains('-') {
        return Cow::Borrowed(input);
    }
    let lines: Vec<&str> = input.split('\n').collect();
    let mut out: Option<String> = None;
    let mut fence: Option<Fence> = None;
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        let opener = if fence.is_none() {
            fence_opener(line)
        } else {
            None
        };
        let closes = fence.as_ref().is_some_and(|open| closes_fence(line, open));
        let fence_line = opener.is_some() || closes;
        if let Some(open) = opener {
            fence = Some(open);
        } else if closes {
            fence = None;
        }
        let starts_table = !(fence.is_some() || fence_line)
            && line.contains('|')
            && lines.get(i + 1).is_some_and(|next| is_separator(next));
        if starts_table {
            let mut j = i + 2;
            while j < lines.len() && is_row(lines[j]) {
                j += 1;
            }
            let block = render_block(&lines[i..j]);
            let out = out.get_or_insert_with(|| {
                let mut prefix = String::with_capacity(input.len() + 32);
                for (index, line) in lines[..i].iter().enumerate() {
                    if index > 0 {
                        prefix.push('\n');
                    }
                    prefix.push_str(line);
                }
                prefix
            });
            if i > 0 {
                out.push('\n');
            }
            out.push_str(&block);
            i = j;
        } else {
            if let Some(out) = out.as_mut() {
                if i > 0 {
                    out.push('\n');
                }
                out.push_str(line);
            }
            i += 1;
        }
    }
    out.map_or(Cow::Borrowed(input), Cow::Owned)
}

/// One table block (header, separator, data rows) as heading + bullet groups.
fn render_block(block: &[&str]) -> String {
    let headers = if block.len() >= 3 {
        split_row(block[0])
    } else {
        Vec::new()
    };
    if headers.len() < 2 {
        return block.join("\n");
    }
    let data_rows = &block[2..];
    let has_row_label_col = data_rows
        .first()
        .is_some_and(|row| split_row(row).len() == headers.len() + 1);
    let mut groups: Vec<String> = Vec::new();
    for (index, row) in data_rows.iter().enumerate() {
        let cells = split_row(row);
        let (heading, data_cells) = if has_row_label_col {
            let heading = cells
                .first()
                .filter(|cell| !cell.is_empty())
                .cloned()
                .unwrap_or_else(|| format!("Row {}", index + 1));
            (heading, cells.get(1..).unwrap_or(&[]).to_vec())
        } else {
            let heading = cells
                .iter()
                .find(|cell| !cell.is_empty())
                .cloned()
                .unwrap_or_else(|| format!("Row {}", index + 1));
            (heading, cells.clone())
        };
        let mut data = data_cells;
        data.resize(headers.len(), String::new());
        data.truncate(headers.len());
        let mut lines = vec![format!("**{heading}**")];
        lines.extend(
            headers
                .iter()
                .zip(&data)
                .filter(|(_, value)| has_row_label_col || **value != heading)
                .map(|(header, value)| format!("• {header}: {value}")),
        );
        groups.push(lines.join("\n"));
    }
    groups.join("\n\n")
}

fn blank(chars: &[char]) -> bool {
    chars.iter().all(|c| c.is_whitespace())
}

fn collect(chars: &[char]) -> String {
    chars.iter().collect::<String>().trim().to_string()
}

fn is_space(row: &[char], pos: isize) -> bool {
    if pos < 0 || pos as usize >= row.len() {
        return true;
    }
    row[pos as usize].is_whitespace()
}

/// The backtick run `row[start..end]` is a whole cell: whitespace (then a pipe
/// or the row edge) on both sides. A run touching a pipe opens or closes code
/// that holds it.
fn fills_cell(row: &[char], start: usize, end: usize) -> bool {
    let mut left = start;
    while left > 0 && row[left - 1].is_whitespace() {
        left -= 1;
    }
    let mut right = end;
    while right < row.len() && row[right].is_whitespace() {
        right += 1;
    }
    let left_ok = left == 0 || (row[left - 1] == '|' && left < start);
    let right_ok = right == row.len() || (row[right] == '|' && right > end);
    left_ok && right_ok
}

/// The letters an English contraction leaves after its apostrophe (`don`t`,
/// `it`s`, `you`re`).
fn contraction_tail(row: &[char], pos: usize) -> bool {
    let at = |i: usize| row.get(i).map(|c| c.to_ascii_lowercase());
    let follows_is_letter = |i: usize| row.get(i).is_some_and(|c| c.is_ascii_alphabetic());
    if let Some('l' | 'r' | 'v') = at(pos)
        && let Some('l' | 'e') = at(pos + 1)
    {
        return !follows_is_letter(pos + 2);
    }
    matches!(at(pos), Some('s' | 't' | 'd' | 'm')) && !follows_is_letter(pos + 1)
}

/// `row[start..end]` is one backtick typed for an apostrophe inside an ASCII
/// word (`don`t`).
fn is_apostrophe(row: &[char], start: usize, end: usize) -> bool {
    end - start == 1
        && start > 0
        && row[start - 1].is_ascii_alphabetic()
        && contraction_tail(row, end)
}

/// A backtick pair crossing a spaced pipe without being code: an opener typed
/// as an apostrophe, an opener ending the word before it, a closer starting the
/// word after it, or both runs alone in their cells.
fn not_a_code_span(row: &[char], opener: usize, opener_end: usize, closing_end: usize) -> bool {
    let closer = closing_end.saturating_sub(opener_end - opener);
    if is_apostrophe(row, opener, opener_end) {
        return true;
    }
    if is_space(row, opener_end as isize)
        && !is_space(row, opener as isize - 1)
        && row[opener - 1] != '|'
    {
        return true;
    }
    if is_space(row, closer as isize - 1) && !is_space(row, closing_end as isize) {
        return true;
    }
    fills_cell(row, opener, opener_end) && fills_cell(row, closer, closing_end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separator_detection_needs_an_internal_pipe() {
        assert!(is_separator("| --- | --- |"));
        assert!(is_separator("--- | ---"));
        assert!(is_separator(" | :--- | ---: | :-: | "));
        assert!(!is_separator("---"));
        assert!(!is_separator("| a | b |"));
    }

    #[test]
    fn rows_split_on_unescaped_pipes_only() {
        assert_eq!(split_row("| a | b |"), vec!["a", "b"]);
        assert_eq!(split_row("a | b"), vec!["a", "b"]);
        assert_eq!(split_row("`ls | grep`"), vec!["`ls | grep`"]);
        assert_eq!(split_row(r"a \| b"), vec![r"a \| b"]);
        assert_eq!(split_row("don`t | it`s"), vec!["don`t", "it`s"]);
    }

    #[test]
    fn plain_table_becomes_headings_and_bullets() {
        let text = "| name | value |\n| --- | --- |\n| alpha | 1 |\n| beta | 2 |";
        let rendered = wrap_tables(text);
        assert!(
            !rendered.contains(" | "),
            "raw separator survived: {rendered}"
        );
        assert!(rendered.contains("**alpha**"), "{rendered}");
        assert!(rendered.contains("• value: 1"), "{rendered}");
        assert!(rendered.contains("**beta**"), "{rendered}");
        assert!(rendered.contains("• value: 2"), "{rendered}");
        // Without a row-label column the bullet repeating the heading is dropped.
        assert!(!rendered.contains("• name: alpha"), "{rendered}");
    }

    #[test]
    fn row_label_column_becomes_the_heading() {
        let text = "| q1 | q2 |\n| --- | --- |\n| revenue | 10 | 20 |";
        let rendered = wrap_tables(text);
        assert!(rendered.starts_with("**revenue**"), "{rendered}");
        assert!(rendered.contains("• q1: 10"), "{rendered}");
        assert!(rendered.contains("• q2: 20"), "{rendered}");
    }

    #[test]
    fn fenced_code_keeps_its_pipes() {
        let text = "```\n| a | b |\n| --- | --- |\n| 1 | 2 |\n```\n";
        assert_eq!(wrap_tables(text), text);
    }

    #[test]
    fn tilde_and_wide_backtick_fences_keep_pipes() {
        let tilde = "~~~markdown\n| a | b |\n| --- | --- |\n| 1 | 2 |\n~~~\n";
        assert_eq!(wrap_tables(tilde), tilde);
        let wide = "````markdown\n```\n| a | b |\n| --- | --- |\n```\n````\n";
        assert_eq!(wrap_tables(wide), wide);
    }

    #[test]
    fn text_without_tables_is_untouched() {
        let text = "hello\n\n- a\n- b\n";
        assert_eq!(wrap_tables(text), text);
    }
}
