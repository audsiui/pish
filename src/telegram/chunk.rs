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
/// Keeping the three parts apart is what makes the no-content-lost property
/// checkable exactly: the bodies concatenated are the rendered reply, byte for
/// byte. Only markers are ever added.
struct Piece {
    prefix: String,
    body: String,
    suffix: String,
    /// One atomic unit (an inline code span, an escape pair, a fence) that no
    /// split can shrink, together with the markers it needs. The piece may
    /// exceed the ceiling because dropping the markers would make it invalid
    /// MarkdownV2 instead; the sender falls back to a document for it.
    ///
    /// The sender derives this from the rendered length; the field exists so
    /// the splitter states the case and INV-TG-1 can assert on it.
    #[allow(dead_code)] // Written by the splitter; read by the chunking tests.
    unsplittable: bool,
}

impl Piece {
    fn render(&self) -> String {
        let mut out =
            String::with_capacity(self.prefix.len() + self.body.len() + self.suffix.len());
        out.push_str(&self.prefix);
        out.push_str(&self.body);
        out.push_str(&self.suffix);
        out
    }
}

fn split_pieces(formatted: &str, max_utf16: usize) -> Vec<Piece> {
    let whole = || {
        vec![Piece {
            prefix: String::new(),
            body: formatted.to_string(),
            suffix: String::new(),
            unsplittable: utf16_len(formatted) > max_utf16,
        }]
    };
    if formatted.is_empty() || max_utf16 < MIN_SPLIT_BUDGET {
        return whole();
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
        let mut unsplittable = false;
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
                // One unit is bigger than the whole budget: give it its own
                // piece and tell the caller it cannot be sent as a message.
                unsplittable = true;
                break;
            }
        }
        let mut cut = j;
        if j < units.len() {
            let preferred = prefer_boundary(formatted, &units, pos, j);
            if preferred != j {
                let preferred_state = state_after(&state, &units[pos..preferred]);
                if utf16_len(&prefix)
                    + utf16_len(&formatted[units[pos].start..units[preferred - 1].end])
                    + preferred_state.close_len()
                    <= max_utf16
                {
                    cut = preferred;
                    accepted = preferred_state;
                    unsplittable = false;
                }
            }
        }
        out.push(Piece {
            prefix,
            body: formatted[units[pos].start..units[cut - 1].end].to_string(),
            suffix: accepted.close(),
            unsplittable,
        });
        state = accepted;
        pos = cut;
    }
    out
}

/// The entity state after taking `units` on from `state`.
fn state_after(state: &State, units: &[Unit<'_>]) -> State {
    let mut next = state.clone();
    for unit in units {
        next.apply(unit.sig);
    }
    next
}

/// Split rendered MarkdownV2 into pieces of at most `max_utf16` UTF-16 units.
///
/// One case cannot be split at all: a single atomic unit (an inline code span, an
/// escape pair, a fence) whose own text plus the markers it needs is over the
/// budget. It keeps a piece of its own and the rendered chunk stays over the
/// limit, so the caller measures the chunks and sends a document instead.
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
    use crate::telegram::markdown::{plain_text, to_markdown_v2};

    fn plain(chunks: &[String]) -> String {
        crate::telegram::markdown::plain_squash(
            &chunks
                .iter()
                .map(|chunk| plain_text(chunk))
                .collect::<String>(),
        )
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
        assert_eq!(
            plain(&chunks),
            crate::telegram::markdown::plain_squash(&plain_text(&formatted))
        );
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
        assert_eq!(
            plain(&chunks),
            crate::telegram::markdown::plain_squash(&plain_text(&formatted))
        );
    }

    #[test]
    fn cjk_without_whitespace_still_splits() {
        let formatted = to_markdown_v2(&"中文字符测试".repeat(400));
        let chunks = split_formatted_markdown(&formatted, 100);
        assert!(chunks.len() > 1);
        for chunk in &chunks {
            assert!(utf16_len(chunk) <= 100, "{}", utf16_len(chunk));
        }
        assert_eq!(
            plain(&chunks),
            crate::telegram::markdown::plain_squash(&plain_text(&formatted))
        );
    }

    #[test]
    fn escaped_markers_are_never_split() {
        let formatted = r"a\.b\\c\*d".repeat(50);
        let chunks = split_formatted_markdown(&formatted, 64);
        for chunk in &chunks {
            assert!(
                !chunk.ends_with('\\') || chunk.ends_with("\\\\"),
                "{chunk:?}"
            );
        }
        assert_eq!(
            plain(&chunks),
            crate::telegram::markdown::plain_squash(&plain_text(&formatted))
        );
    }

    #[test]
    fn utf16_len_counts_surrogate_pairs() {
        assert_eq!(utf16_len("abc"), 3);
        assert_eq!(utf16_len("中"), 1);
        assert_eq!(utf16_len("😀"), 2);
    }

    /// Regression: an inline code span sitting just under the ceiling still
    /// needs its surrounding `_`, so the chunk cannot fit. It must be flagged
    /// rather than silently sent as an over-limit message.
    #[test]
    fn markers_that_do_not_fit_are_flagged() {
        let reply = " *`𐀀 0  𐀀AA\\aA𐀀Aa\u{12d60}\u{ce123}5\u{c8fbc}\u{41d8c}🕴\u{a64d4}i9E*$VF/\u{feff}\u{4d507}¥9XrnT\r=V*\"|該*..Ⱥ®\u{f2301}\"\"\u{ac478}𧨫Ⱥ\u{1b}\u{b531c}`𗺉* ||secret||  ~~gone~~  `code`  ~~gone~~ \n\n**bold** \n```rust\nlet x = 1;\n```\n";
        let formatted = to_markdown_v2(reply);
        for max in 64..512 {
            for piece in split_pieces(&formatted, max) {
                let rendered = piece.render();
                assert!(
                    utf16_len(&rendered) <= max || piece.unsplittable,
                    "piece of {} units over the {max} ceiling: {:?}",
                    utf16_len(&rendered),
                    rendered
                );
            }
        }
    }

    /// The flag is not a licence to overflow: a piece that could have been
    /// split smaller must never carry it.
    #[test]
    fn splittable_pieces_always_fit() {
        let formatted =
            to_markdown_v2(&"long prose that has plenty of spaces to cut at ".repeat(40));
        for max in 64..512 {
            for piece in split_pieces(&formatted, max) {
                assert!(
                    !piece.unsplittable,
                    "flagged a piece that fits: {max} {:?}",
                    piece.body
                );
                assert!(utf16_len(&piece.render()) <= max, "over at {max}");
            }
        }
    }

    #[test]
    fn chunk_that_fits_is_returned_unchanged() {
        let formatted = to_markdown_v2("*bold* and `code` and 中文");
        let chunks = split_formatted_markdown(&formatted, 4096);
        assert_eq!(chunks, vec![formatted]);
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use crate::telegram::markdown::to_markdown_v2;
    use proptest::prelude::*;

    fn text() -> impl Strategy<Value = String> {
        proptest::collection::vec(any::<char>(), 0..400)
            .prop_map(|chars| chars.into_iter().collect())
    }

    fn markdown() -> impl Strategy<Value = String> {
        (
            proptest::collection::vec(any::<char>(), 0..200),
            proptest::collection::vec(0usize..6, 0..12),
        )
            .prop_map(|(chars, marks)| {
                let mut text = chars.into_iter().collect::<String>();
                for mark in marks {
                    text.push_str(match mark {
                        0 => "\n\n**bold** ",
                        1 => " _italic_ ",
                        2 => " `code` ",
                        3 => "\n```rust\nlet x = 1;\n```\n",
                        4 => " ~~gone~~ ",
                        _ => " ||secret|| ",
                    });
                }
                text
            })
    }

    fn balanced(text: &str) -> bool {
        let mut state = State::default();
        for unit in parse_units(text) {
            state.apply(unit.sig);
        }
        state.open.is_empty() && state.fence.is_none()
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 96, ..ProptestConfig::default() })]

        /// INV-TG-1 / B08: no piece ever exceeds the ceiling, and nothing panics.
        #[test]
        fn chunks_fit_the_ceiling(reply in markdown(), max in 64usize..512) {
            let formatted = to_markdown_v2(&reply);
            let pieces = split_pieces(&formatted, max);
            prop_assert!(!pieces.is_empty());
            for piece in &pieces {
                let rendered = piece.render();
                prop_assert!(
                    utf16_len(&rendered) <= max || piece.unsplittable,
                    "piece of {} units over the {max} ceiling without being flagged",
                    utf16_len(&rendered)
                );
            }
        }

        /// INV-TG-2: the bodies concatenate back to the rendered reply exactly;
        /// only markers are added, and every piece balances on its own.
        #[test]
        fn bodies_are_preserved_verbatim(reply in markdown(), max in 64usize..400) {
            let formatted = to_markdown_v2(&reply);
            let pieces = split_pieces(&formatted, max);
            let bodies = pieces.iter().map(|piece| piece.body.as_str()).collect::<String>();
            prop_assert_eq!(bodies, formatted);
            for piece in &pieces {
                prop_assert!(balanced(&piece.render()), "unbalanced piece");
            }
        }

        /// A reply that already fits is returned byte for byte as one piece.
        #[test]
        fn fitting_text_is_returned_unchanged(reply in text()) {
            let formatted = to_markdown_v2(&reply);
            let pieces = split_pieces(&formatted, 4_096);
            prop_assert_eq!(pieces.len(), 1);
            prop_assert_eq!(pieces[0].body.as_str(), formatted.as_str());
            if balanced(&formatted) {
                prop_assert!(pieces[0].prefix.is_empty());
                prop_assert!(pieces[0].suffix.is_empty());
            }
        }
    }
}
