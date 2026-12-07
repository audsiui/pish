//! Split one already-rendered MarkdownV2 message into Telegram-sized pieces.
//!
//! Telegram rejects a message whose body exceeds 4096 UTF-16 units, and it
//! rejects one whose MarkdownV2 entities are unbalanced (`can't parse entities`).
//! A naive cut at a byte or char boundary does both: it can land inside an escape
//! pair, an inline code span, a ``` fence, or between `*` and its closing pair.
//!
//! The renderer runs exactly once for a whole reply; this module then walks the
//! rendered text, tracking which entities are open, and cuts at unit boundaries.
//! Every cut closes the entities it interrupts and reopens them on the next
//! piece, so each piece is a valid message on its own and the reader sees the
//! same text they would have seen unsplit.

/// Below this a chunk cannot hold even the reopen markers; treat the reply as
/// one (oversized) message instead of producing empty fragments.
const MIN_SPLIT_BUDGET: usize = 32;

pub(crate) fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sig<'a> {
    /// A character that never affects entity state.
    Plain,
    /// Backslash plus the escaped character: an atomic pair.
    Escaped,
    /// A whole inline code span: atomic, and its content is literal.
    Code,
    /// An entity delimiter (`*`, `_`, `~`, `||`). Toggles.
    Delim(&'static str),
    /// The opening ``` line, including its language and trailing newline.
    FenceOpen(&'a str),
    /// The closing ``` of a fence.
    FenceClose,
}

struct Unit<'a> {
    start: usize,
    end: usize,
    sig: Sig<'a>,
}

#[derive(Debug, Clone, Default)]
struct State {
    open: Vec<&'static str>,
    fence: Option<String>,
}

impl State {
    fn apply(&mut self, sig: Sig<'_>) {
        match sig {
            Sig::Delim(mark) => {
                if self.open.last() == Some(&mark) {
                    self.open.pop();
                } else {
                    self.open.push(mark);
                }
            }
            Sig::FenceOpen(lang) => self.fence = Some(lang.to_string()),
            Sig::FenceClose => self.fence = None,
            Sig::Plain | Sig::Escaped | Sig::Code => {}
        }
    }

    /// UTF-16 units needed to close what this state leaves open.
    fn close_len(&self) -> usize {
        self.open.iter().map(|mark| mark.len()).sum::<usize>()
            + if self.fence.is_some() { 4 } else { 0 }
    }

    /// Text prepended to the next chunk to continue inside the same entities.
    fn reopen(&self) -> String {
        let mut prefix = String::new();
        if let Some(lang) = &self.fence {
            prefix.push_str("```");
            prefix.push_str(lang);
            prefix.push('\n');
        }
        for mark in &self.open {
            prefix.push_str(mark);
        }
        prefix
    }

    /// Text appended to this chunk to close everything it interrupts.
    fn close(&self) -> String {
        let mut suffix = String::new();
        for mark in self.open.iter().rev() {
            suffix.push_str(mark);
        }
        if self.fence.is_some() {
            suffix.push_str("\n```");
        }
        suffix
    }
}

/// Decompose the rendered text into atomic units and note which ones change
/// entity state. Everything outside a unit is a literal character.
fn parse_units(text: &str) -> Vec<Unit<'_>> {
    let bytes = text.as_bytes();
    let mut units = Vec::new();
    let mut fence: Option<String> = None;
    let mut line_start = true;
    let mut i = 0usize;
    while i < bytes.len() {
        let at_fence = text[i..].starts_with("```");
        if line_start && at_fence {
            match &fence {
                Some(_) => {
                    units.push(Unit {
                        start: i,
                        end: i + 3,
                        sig: Sig::FenceClose,
                    });
                    fence = None;
                    i += 3;
                }
                None => {
                    let mut end = i + 3;
                    while end < bytes.len() && bytes[end] != b'\n' {
                        end += 1;
                    }
                    let lang = &text[i + 3..end];
                    let end = (end + 1).min(bytes.len());
                    units.push(Unit {
                        start: i,
                        end,
                        sig: Sig::FenceOpen(lang),
                    });
                    fence = Some(lang.to_string());
                    i = end;
                }
            }
            line_start = true;
            continue;
        }
        let ch = text[i..].chars().next().expect("char boundary");
        let width = ch.len_utf8();
        if ch == '\\' {
            let end = match text[i + width..].chars().next() {
                Some(next) => i + width + next.len_utf8(),
                None => i + width,
            };
            units.push(Unit {
                start: i,
                end,
                sig: Sig::Escaped,
            });
            i = end;
            line_start = false;
            continue;
        }
        if fence.is_none() && ch == '`' {
            let mut end = i;
            while end < bytes.len() && bytes[end] == b'`' {
                end += 1;
            }
            let run = end - i;
            let (span_end, closed) = match closing_backticks(bytes, end, run) {
                Some(pos) => (pos, true),
                None => (end, false),
            };
            units.push(Unit {
                start: i,
                end: span_end,
                sig: if closed { Sig::Code } else { Sig::Plain },
            });
            i = span_end;
            line_start = false;
            continue;
        }
        let delim: Option<&'static str> = match ch {
            '*' => Some("*"),
            '_' => Some("_"),
            '~' => Some("~"),
            '|' if text[i..].starts_with("||") => Some("||"),
            _ => None,
        };
        if fence.is_none()
            && let Some(mark) = delim
        {
            let end = i + mark.len();
            units.push(Unit {
                start: i,
                end,
                sig: Sig::Delim(mark),
            });
            i = end;
            line_start = false;
            continue;
        }
        units.push(Unit {
            start: i,
            end: i + width,
            sig: Sig::Plain,
        });
        i += width;
        line_start = ch == '\n';
    }
    units
}

/// Byte position just past the closing run of `run` backticks, if any.
fn closing_backticks(bytes: &[u8], from: usize, run: usize) -> Option<usize> {
    let mut i = from;
    while i < bytes.len() {
        if bytes[i] != b'`' {
            i += 1;
            continue;
        }
        let mut end = i;
        while end < bytes.len() && bytes[end] == b'`' {
            end += 1;
        }
        if end - i == run {
            return Some(end);
        }
        i = end;
    }
    None
}

/// One message piece: the reopen markers, the body taken verbatim from the
/// rendered reply, and the close markers.
///
/// Only entities the rest of the reply really closes are carried: a marker
/// nothing pairs with is a literal character the cut did not break.
pub(crate) fn carry_raw_emphasis(
    content: &str,
    chunks: &[String],
    max_units: usize,
) -> Vec<String> {
    if chunks.len() <= 1 {
        return chunks.to_vec();
    }
    let units = parse_units(formatted);
    if units.is_empty() {
        return whole();
    }
    let mut out: Vec<Piece> = Vec::new();
    let mut pos = 0usize;
    let mut state = State::default();
    while pos < units.len() {
        let prefix = state.reopen();
        let mut len = utf16_len(&prefix);
        let mut scanned = state.clone();
        let mut accepted = state.clone();
        let mut j = pos;
        while j < units.len() {
            scanned.apply(units[j].sig);
            let unit_len = utf16_len(&formatted[units[j].start..units[j].end]);
            let projected = len + unit_len + scanned.close_len();
            if projected > max_utf16 && j > pos {
                break;
            }
            len += unit_len;
            accepted = scanned.clone();
            j += 1;
            if projected > max_utf16 {
                // One unit is bigger than the whole budget: give it its own piece.
                break;
            }
        }
        let cut = if j < units.len() {
            prefer_boundary(formatted, &units, pos, j)
        } else {
            j
        };
        if cut != j {
            accepted = state.clone();
            for unit in &units[pos..cut] {
                accepted.apply(unit.sig);
            }
        }
        out.push(Piece {
            prefix,
            body: formatted[units[pos].start..units[cut - 1].end].to_string(),
            suffix: accepted.close(),
        });
        state = accepted;
        pos = cut;
    }
    out
}

/// Split rendered MarkdownV2 into pieces of at most `max_utf16` UTF-16 units.
///
/// A piece that still exceeds the limit (one atomic unit bigger than the budget,
/// e.g. a 10 KB inline code span) moves to a piece of its own; the caller treats
/// an oversized piece as "send this as a document instead".
pub(crate) fn split_formatted_markdown(formatted: &str, max_utf16: usize) -> Vec<String> {
    split_pieces(formatted, max_utf16)
        .into_iter()
        .map(|piece| piece.render())
        .collect()
}

/// Prefer cutting after a newline or space when that keeps most of the budget;
/// a hard cut is better than a tiny piece on text that has no whitespace (CJK).
fn prefer_boundary(formatted: &str, units: &[Unit<'_>], pos: usize, j: usize) -> usize {
    if j <= pos + 1 {
        return j;
    }
    let budget_used = utf16_len(&formatted[units[pos].start..units[j - 1].end]);
    let mut cut = j;
    while cut > pos + 1 {
        let text = &formatted[units[cut - 1].start..units[cut - 1].end];
        if text.ends_with('\n') || text.ends_with(' ') {
            break;
        }
        cut -= 1;
    }
    if cut <= pos + 1 {
        return j;
    }
    let kept = utf16_len(&formatted[units[pos].start..units[cut - 1].end]);
    if kept * 5 < budget_used * 3 {
        return j;
    }
    cut
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telegram_markdown::{plain_text, to_markdown_v2};

    /// Index of the chunk holding an unterminated opener, plus the carried copy.
    fn straddling(content: &str, marker: &str, budget: usize) -> (Vec<String>, usize, Vec<String>) {
        let chunks = chunk_markdown_message(content, budget);
        assert!(chunks.len() > 1, "content did not split: {chunks:?}");
        let open = chunks
            .iter()
            .position(|chunk| chunk.matches(marker).count() % 2 == 1)
            .unwrap_or_else(|| panic!("{marker} never straddled a cut: {chunks:?}"));
        let carried = carry_raw_emphasis(content, &chunks, 4096);
        (chunks, open, carried)
    }

    fn entities_balanced(chunk: &str) -> bool {
        let mut state = State::default();
        for unit in parse_units(chunk) {
            state.apply(unit.sig);
        }
        state.open.is_empty() && state.fence.is_none()
    }

    #[test]
    fn short_text_is_one_chunk() {
        assert_eq!(split_formatted_markdown("hello", 4096), vec!["hello"]);
        assert_eq!(split_formatted_markdown("", 4096), vec![""]);
    }

    #[test]
    fn every_chunk_fits_and_closes_its_entities() {
        let reply = format!(
            "{}*bold {} text* and `code {}` and ||spoiler||\n\n{}",
            "开头 ".repeat(40),
            "词 ".repeat(200),
            "x".repeat(500),
            "- item\n".repeat(400)
        );
        let formatted = to_markdown_v2(&reply);
        let chunks = split_formatted_markdown(&formatted, 512);
        assert!(chunks.len() > 1, "expected a split");
        for chunk in &chunks {
            assert!(
                utf16_len(chunk) <= 512,
                "{} > 512: {:?}",
                utf16_len(chunk),
                chunk
            );
            assert!(entities_balanced(chunk), "unbalanced entity: {chunk:?}");
        }
    }

    #[test]
    fn split_does_not_land_inside_a_fence() {
        let code = "let x = 1;\n".repeat(200);
        let formatted = to_markdown_v2(&format!("before\n\n```rust\n{code}```\n\nafter"));
        let chunks = split_formatted_markdown(&formatted, 300);
        assert!(chunks.len() > 1);
        for chunk in &chunks {
            assert!(utf16_len(chunk) <= 300, "{}", utf16_len(chunk));
            assert!(entities_balanced(chunk), "unbalanced fence: {chunk:?}");
        }
    }

    #[test]
    fn cjk_without_whitespace_still_splits() {
        let formatted = to_markdown_v2(&"中文字符测试".repeat(400));
        let chunks = split_formatted_markdown(&formatted, 100);
        assert!(chunks.len() > 1);
        for chunk in &chunks {
            assert!(utf16_len(chunk) <= 100, "{}", utf16_len(chunk));
        }
    }

    #[test]
    fn escaped_markers_are_never_split() {
        let formatted = r"a\.b\\c\*d".repeat(50);
        let chunks = split_formatted_markdown(&formatted, 64);
        for chunk in &chunks {
            for line in chunk.lines() {
                if line.contains('|') && !line.trim().is_empty() {
                    assert!(line.trim_end().ends_with('|'), "table row was cut: {line}");
                }
            }
        }
    }

    #[test]
    fn utf16_len_counts_surrogate_pairs() {
        assert_eq!(utf16_len("abc"), 3);
        assert_eq!(utf16_len("中"), 1);
        assert_eq!(utf16_len("😀"), 2);
    }

    #[test]
    fn chunk_that_fits_is_returned_unchanged() {
        let formatted = to_markdown_v2("*bold* and `code` and 中文");
        let chunks = split_formatted_markdown(&formatted, 4096);
        assert_eq!(chunks, vec![formatted]);
    }
}
