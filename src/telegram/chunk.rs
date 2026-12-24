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

use std::collections::HashMap;

/// Below this a chunk cannot hold even the reopen markers; treat the reply as
/// one (oversized) message instead of producing empty fragments.
const MIN_SPLIT_BUDGET: usize = 32;

pub(crate) fn utf16_len(text: &str) -> usize {
    if text.is_ascii() {
        return text.len();
    }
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
struct State<'a> {
    open: Vec<&'static str>,
    fence: Option<&'a str>,
}

impl<'a> State<'a> {
    fn apply(&mut self, sig: Sig<'a>) {
        match sig {
            Sig::Delim(mark) => {
                if self.open.last() == Some(&mark) {
                    self.open.pop();
                } else {
                    self.open.push(mark);
                }
            }
            Sig::FenceOpen(lang) => self.fence = Some(lang),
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

fn flush_plain<'a>(units: &mut Vec<Unit<'a>>, plain_start: &mut Option<usize>, end: usize) {
    if let Some(start) = plain_start.take()
        && start < end
    {
        units.push(Unit {
            start,
            end,
            sig: Sig::Plain,
        });
    }
}

/// Precompute each backtick run's next run of the same width in one pass.
/// Previously every unmatched run rescanned to the end of the text, which is
/// superlinear on adversarial input.
fn backtick_matches(bytes: &[u8]) -> HashMap<usize, usize> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            // A backtick escaped by an odd run of backslashes is literal text
            // (MarkdownV2 escapes every backtick in prose and inside code
            // spans), not a code-span delimiter.
            let escaped = bytes[..i]
                .iter()
                .rev()
                .take_while(|byte| **byte == b'\\')
                .count()
                % 2
                == 1;
            if escaped {
                i += 1;
                continue;
            }
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i] == b'`' {
                i += 1;
            }
            runs.push((start, i));
        } else {
            i += 1;
        }
    }
    let mut next_end: HashMap<usize, usize> = HashMap::new();
    let mut matches = HashMap::new();
    for (start, end) in runs.into_iter().rev() {
        let width = end - start;
        if let Some(&close_end) = next_end.get(&width) {
            matches.insert(start, close_end);
        }
        next_end.insert(width, end);
    }
    matches
}

/// Decompose the rendered text into atomic units and note which ones change
/// entity state. Consecutive plain characters share one unit; the splitter may
/// cut inside it at any character boundary.
fn parse_units(text: &str) -> Vec<Unit<'_>> {
    let bytes = text.as_bytes();
    let backticks = backtick_matches(bytes);
    let mut units = Vec::new();
    let mut fence_open = false;
    let mut line_start = true;
    let mut plain_start: Option<usize> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        if line_start && text[i..].starts_with("```") {
            flush_plain(&mut units, &mut plain_start, i);
            if fence_open {
                units.push(Unit {
                    start: i,
                    end: i + 3,
                    sig: Sig::FenceClose,
                });
                fence_open = false;
                i += 3;
            } else {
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
                fence_open = true;
                i = end;
            }
            line_start = true;
            continue;
        }
        let (ch, width) = if bytes[i] < 0x80 {
            (bytes[i] as char, 1usize)
        } else {
            let ch = text[i..].chars().next().expect("char boundary");
            (ch, ch.len_utf8())
        };
        if ch == '\\' {
            flush_plain(&mut units, &mut plain_start, i);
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
        if !fence_open && ch == '`' {
            flush_plain(&mut units, &mut plain_start, i);
            let mut run_end = i;
            while run_end < bytes.len() && bytes[run_end] == b'`' {
                run_end += 1;
            }
            let (span_end, closed) = match backticks.get(&i).copied() {
                Some(pos) => (pos, true),
                None => (run_end, false),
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
        let delim: Option<&'static str> = if fence_open {
            None
        } else {
            match ch {
                '*' => Some("*"),
                '_' => Some("_"),
                '~' => Some("~"),
                '|' if bytes[i..].starts_with(b"||") => Some("||"),
                _ => None,
            }
        };
        if let Some(mark) = delim {
            flush_plain(&mut units, &mut plain_start, i);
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
        if plain_start.is_none() {
            plain_start = Some(i);
        }
        i += width;
        line_start = ch == '\n';
    }
    flush_plain(&mut units, &mut plain_start, i);
    units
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
    let mut state: State<'_> = State::default();
    let mut unit_idx = 0usize;
    let mut byte_cursor = 0usize;
    while unit_idx < units.len() {
        let prefix = state.reopen();
        let mut len = utf16_len(&prefix);
        let state_at_start = state.clone();
        let start_unit_idx = unit_idx;
        let start_byte = byte_cursor;
        let mut scan_unit = unit_idx;
        let mut scan_byte = byte_cursor;
        let mut accepted_state = state.clone();
        let mut cut_byte = start_byte;
        let mut unsplittable = false;
        let mut last_boundary: Option<usize> = None;
        loop {
            if scan_unit >= units.len() {
                break;
            }
            let unit = &units[scan_unit];
            if scan_byte >= unit.end {
                scan_unit += 1;
                if scan_unit < units.len() {
                    scan_byte = units[scan_unit].start;
                }
                continue;
            }
            match unit.sig {
                Sig::Plain => {
                    let room = max_utf16.saturating_sub(len + accepted_state.close_len());
                    let slice = &formatted[scan_byte..unit.end];
                    let mut consumed_utf16 = 0usize;
                    let mut consumed_bytes = 0usize;
                    let mut local_boundary: Option<usize> = None;
                    if room > 0 {
                        for (offset, ch) in slice.char_indices() {
                            let ch_units = ch.len_utf16();
                            if consumed_utf16 + ch_units > room {
                                break;
                            }
                            consumed_utf16 += ch_units;
                            consumed_bytes = offset + ch.len_utf8();
                            if ch == '\n' || ch == ' ' {
                                local_boundary = Some(scan_byte + consumed_bytes);
                            }
                        }
                    }
                    if consumed_bytes > 0 {
                        len += consumed_utf16;
                        let consumed_end = scan_byte + consumed_bytes;
                        cut_byte = consumed_end;
                        scan_byte = consumed_end;
                        if let Some(boundary) = local_boundary {
                            last_boundary = Some(boundary);
                        }
                        if consumed_end < unit.end {
                            break;
                        }
                        scan_unit += 1;
                        continue;
                    }
                    if cut_byte > start_byte {
                        break;
                    }
                    // Even one character exceeds the budget; emit it alone and
                    // let the sender fall back to a document for it.
                    let first = slice.chars().next().expect("non-empty plain slice");
                    let end = scan_byte + first.len_utf8();
                    len += first.len_utf16();
                    cut_byte = end;
                    if first == '\n' || first == ' ' {
                        last_boundary = Some(end);
                    }
                    unsplittable = true;
                    break;
                }
                Sig::Escaped | Sig::Code | Sig::Delim(_) | Sig::FenceOpen(_) | Sig::FenceClose => {
                    let unit_text = &formatted[unit.start..unit.end];
                    let unit_len = utf16_len(unit_text);
                    let mut next_state = accepted_state.clone();
                    next_state.apply(unit.sig);
                    let projected = len + unit_len + next_state.close_len();
                    if projected > max_utf16 && cut_byte > start_byte {
                        break;
                    }
                    len += unit_len;
                    accepted_state = next_state;
                    cut_byte = unit.end;
                    scan_byte = unit.end;
                    if unit_text.ends_with('\n') || unit_text.ends_with(' ') {
                        last_boundary = Some(unit.end);
                    }
                    if projected > max_utf16 {
                        unsplittable = true;
                        break;
                    }
                    scan_unit += 1;
                    continue;
                }
            }
        }
        if let Some(boundary) = last_boundary
            && boundary > start_byte
            && boundary < cut_byte
            && cut_byte < formatted.len()
        {
            let budget_used = utf16_len(&formatted[start_byte..cut_byte]);
            let kept = utf16_len(&formatted[start_byte..boundary]);
            if kept * 5 >= budget_used * 3 {
                let candidate_state =
                    state_before_byte(state_at_start.clone(), &units, start_unit_idx, boundary);
                if utf16_len(&prefix) + kept + candidate_state.close_len() <= max_utf16 {
                    cut_byte = boundary;
                    accepted_state = candidate_state;
                    unsplittable = false;
                }
            }
        }
        out.push(Piece {
            prefix,
            body: formatted[start_byte..cut_byte].to_string(),
            suffix: accepted_state.close(),
            unsplittable,
        });
        state = accepted_state;
        let mut next_unit = start_unit_idx;
        while next_unit < units.len() && units[next_unit].end <= cut_byte {
            next_unit += 1;
        }
        unit_idx = next_unit;
        byte_cursor = cut_byte;
    }
    out
}

/// The entity state after taking every unit that ends at or before `cut_byte`.
fn state_before_byte<'a>(
    mut state: State<'a>,
    units: &[Unit<'a>],
    from_unit: usize,
    cut_byte: usize,
) -> State<'a> {
    let mut index = from_unit;
    while index < units.len() && units[index].end <= cut_byte {
        state.apply(units[index].sig);
        index += 1;
    }
    state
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

    #[test]
    fn long_plain_run_splits_without_unsplittable_piece() {
        let formatted = "x".repeat(5_000);
        let pieces = split_pieces(&formatted, 100);
        assert!(pieces.len() > 1);
        assert!(pieces.iter().all(|piece| !piece.unsplittable));
        assert!(pieces.iter().all(|piece| utf16_len(&piece.render()) <= 100));
        let bodies = pieces
            .iter()
            .map(|piece| piece.body.as_str())
            .collect::<String>();
        assert_eq!(bodies, formatted);
        let chunks = split_formatted_markdown(&formatted, 100);
        assert_eq!(chunks.concat(), formatted);
        assert!(chunks.iter().all(|chunk| utf16_len(chunk) <= 100));
    }

    #[test]
    fn unmatched_backtick_runs_stay_plain_and_split() {
        let mut text = String::new();
        for width in 1..=120 {
            text.push_str(&"`".repeat(width));
            text.push('a');
        }
        let pieces = split_pieces(&text, 256);
        assert!(pieces.len() > 1);
        let bodies = pieces
            .iter()
            .map(|piece| piece.body.as_str())
            .collect::<String>();
        assert_eq!(bodies, text);
        for piece in &pieces {
            assert!(utf16_len(&piece.render()) <= 256, "{:?}", piece.body);
        }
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
                prop_assert!(balanced(&piece.render()), "unbalanced piece: {:?}", piece.render());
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
