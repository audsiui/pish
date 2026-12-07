//! Markdown-aware message chunking for Telegram's 4096 UTF-16 unit limit.
//!
//! Ported from hermes-agent's `gateway/platforms/base_chunking.py` plus the
//! table/fence helpers in `gateway/platforms/helpers.py`.
//!
//! A naive byte/char cut can land inside `*bold*`, a ``` fence, an inline
//! code span, a `[link](url)` or a pipe table. Telegram then rejects the
//! formatted chunk (`can't parse entities`) and the plain fallback silently
//! drops the formatting. This module splits on paragraph/line/space
//! boundaries, retreats out of open inline spans and links, closes and
//! reopens fences with the same language tag, moves a table that fits to the
//! next chunk and otherwise repeats its header, and appends `(n/m)`
//! indicators so the reader knows more is coming.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

/// Room for ` (XXX/XXX)` once MarkdownV2-escaped to ` \(XXX/XXX\)`.
const INDICATOR_RESERVE: usize = 12;
const FENCE_CLOSE: &str = "\n```";

fn units(chars: &[char]) -> usize {
    chars.iter().map(|c| c.len_utf16()).sum()
}

fn to_str(chars: &[char]) -> String {
    chars.iter().collect()
}

/// Split on `\n`, keeping empty lines (`str::split` semantics).
fn split_lines(chars: &[char]) -> Vec<Vec<char>> {
    let mut out = Vec::new();
    let mut current = Vec::new();
    for &c in chars {
        if c == '\n' {
            out.push(std::mem::take(&mut current));
        } else {
            current.push(c);
        }
    }
    out.push(current);
    out
}

fn rstrip_newlines(chars: &[char]) -> &[char] {
    let mut end = chars.len();
    while end > 0 && chars[end - 1] == '\n' {
        end -= 1;
    }
    &chars[..end]
}

fn lstrip_ws(chars: &[char]) -> &[char] {
    let mut start = 0;
    while start < chars.len() && chars[start].is_whitespace() {
        start += 1;
    }
    &chars[start..]
}

fn first_line(chars: &[char]) -> &[char] {
    match chars.iter().position(|&c| c == '\n') {
        Some(i) => &chars[..i],
        None => chars,
    }
}

/// Last line after stripping trailing newlines. `rsplit('\n', 1)[-1]` on a
/// string with no newline is the whole string; on an empty one it is empty.
fn last_line(chars: &[char]) -> &[char] {
    let trimmed = rstrip_newlines(chars);
    match trimmed.iter().rposition(|&c| c == '\n') {
        Some(i) => &trimmed[i + 1..],
        None => trimmed,
    }
}

fn rfind_char(chars: &[char], from: usize, to: usize, target: char) -> Option<usize> {
    if to > chars.len() {
        return None;
    }
    (from..to).rev().find(|&i| chars[i] == target)
}

fn find_char(chars: &[char], from: usize, to: usize, target: char) -> Option<usize> {
    let to = to.min(chars.len());
    (from..to).find(|&i| chars[i] == target)
}

fn is_table_row(line: &[char]) -> bool {
    to_str(lstrip_ws(line)).contains('|')
}

/// A GFM delimiter row: optional outer pipes, dash cells with optional
/// alignment colons, at least one internal `|` so a lone `---` rule is not
/// mistaken for a table separator.
fn is_table_separator(line: &[char]) -> bool {
    let s = to_str(line);
    let t = s.trim();
    let t = t.strip_prefix('|').unwrap_or(t);
    let t = t.strip_suffix('|').unwrap_or(t);
    let cells: Vec<&str> = t.split('|').map(str::trim).collect();
    if cells.len() < 2 {
        return false;
    }
    cells.iter().all(|cell| is_dash_cell(cell))
}

fn is_dash_cell(cell: &str) -> bool {
    let without_left = cell.strip_prefix(':').unwrap_or(cell);
    let without_both = without_left.strip_suffix(':').unwrap_or(without_left);
    !without_both.is_empty() && without_both.chars().all(|c| c == '-')
}

/// Index of the header line above `i` in a pipe table, if any.
fn table_header_above(lines: &[Vec<char>], mut i: usize) -> Option<usize> {
    while i >= 1 && is_table_row(&lines[i]) {
        if is_table_separator(&lines[i]) && is_table_row(&lines[i - 1]) {
            return Some(i - 1);
        }
        i -= 1;
    }
    None
}

fn split_inside_table(head: &[char], tail: &[char]) -> bool {
    is_table_row(last_line(head)) && is_table_row(first_line(lstrip_ws(tail)))
}

/// The newline before the table row a mid-line `split_at` falls in, so a row
/// that fits a fresh chunk is never cut inside a cell.
fn table_row_start(text: &[char], split_at: usize) -> usize {
    let Some(newline) = rfind_char(text, 0, split_at.min(text.len()), '\n') else {
        return split_at;
    };
    if newline < 1 {
        return split_at;
    }
    // Already at a line boundary: nothing to retreat past.
    if split_at >= text.len() || text[split_at] == '\n' {
        return split_at;
    }
    let line_end = find_char(text, split_at, text.len(), '\n').unwrap_or(text.len());
    let lines = split_lines(&text[..line_end]);
    if table_header_above(&lines, lines.len().saturating_sub(1)).is_some() {
        newline
    } else {
        split_at
    }
}

/// When `text[..split_at]` ends inside a pipe table that fits a fresh chunk,
/// return the offset of its header so the table moves intact.
fn table_rollback_point(text: &[char], split_at: usize, max_units: usize) -> usize {
    if !split_inside_table(&text[..split_at], &text[split_at..]) {
        return split_at;
    }
    let head_lines = split_lines(&text[..split_at]);
    let mut lines = head_lines.clone();
    lines.push(first_line(lstrip_ws(&text[split_at..])).to_vec());
    let Some(header) = table_header_above(&lines, lines.len().saturating_sub(1)) else {
        return split_at;
    };
    if header == 0 {
        return split_at;
    }
    let mut start = 0;
    for (i, line) in lines[..header].iter().enumerate() {
        if i > 0 {
            start += 1;
        }
        start += line.len();
    }
    if start < text.len() {
        start += 1;
    }
    // Header (plus separator) with no rows never ends a chunk.
    if header + 2 >= head_lines.len() {
        return start;
    }
    let mut end = start;
    for line in split_lines(&text[start.min(text.len())..]) {
        if !is_table_row(&line) {
            break;
        }
        end += line.len() + 1;
    }
    let end = end.min(text.len());
    if units(rstrip_newlines(&text[start.min(end)..end])) <= max_units {
        start
    } else {
        split_at
    }
}

/// Header + separator to prepend to the next chunk when this one ended
/// mid-table. `None` when the header alone would exceed `max_units`.
fn table_header_to_repeat(
    chunk: &[char],
    rest: &[char],
    max_units: usize,
) -> Option<(Vec<char>, Vec<char>)> {
    if !split_inside_table(chunk, rest) {
        return None;
    }
    let lines = split_lines(rstrip_newlines(chunk));
    let header = table_header_above(&lines, lines.len().saturating_sub(1))?;
    if header + 1 >= lines.len() {
        return None;
    }
    let mut block = lines[header].clone();
    block.push('\n');
    let block_units = units(&block) + units(&lines[header + 1]);
    if block_units > max_units {
        return None;
    }
    Some((lines[header].clone(), lines[header + 1].clone()))
}

/// Walk `text` line by line toggling on ``` lines; return the final state.
fn fence_state_after(text: &[char], mut in_code: bool, mut lang: String) -> (bool, String) {
    for line in split_lines(text) {
        let owned = to_str(&line);
        let stripped = owned.trim();
        if let Some(rest) = stripped.strip_prefix("```") {
            if in_code {
                in_code = false;
                lang = String::new();
            } else {
                in_code = true;
                lang = rest.split_whitespace().next().unwrap_or("").to_string();
            }
        }
    }
    (in_code, lang)
}

/// Index of the `[` opening a Markdown link still unclosed at the end, if any.
fn open_link_bracket(text: &[char]) -> Option<usize> {
    let mut i = 0usize;
    let mut open_at: Option<usize> = None;
    let mut in_dest = false;
    while i < text.len() {
        let ch = text[i];
        if ch == '\\' {
            i += 2;
            continue;
        }
        if in_dest {
            if ch == ')' {
                in_dest = false;
                open_at = None;
            }
        } else if ch == '[' {
            if open_at.is_none() {
                open_at = Some(i);
            }
        } else if ch == ']' {
            if open_at.is_some() && text.get(i + 1) == Some(&'(') {
                in_dest = true;
                i += 1;
            } else {
                open_at = None;
            }
        }
        i += 1;
    }
    open_at
}

/// Count non-overlapping `\`` occurrences (an escaped backtick).
fn count_escaped_backticks(chars: &[char]) -> usize {
    let mut count = 0;
    let mut i = 0;
    while i + 1 < chars.len() {
        if chars[i] == '\\' && chars[i + 1] == '`' {
            count += 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    count
}

/// Largest codepoint offset `n` with `units(chars[..n]) <= budget`.
fn custom_unit_to_cp(chars: &[char], budget: usize) -> usize {
    if units(chars) <= budget {
        return chars.len();
    }
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        if units(&chars[..mid]) <= budget {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

/// Split `content` into chunks of at most `max_units` UTF-16 units.
pub(crate) fn chunk_markdown_message(content: &str, max_units: usize) -> Vec<String> {
    let all: Vec<char> = content.chars().collect();
    if units(&all) <= max_units {
        return vec![content.to_string()];
    }
    let fence_close_units = units(&FENCE_CLOSE.chars().collect::<Vec<_>>());
    let mut chunks: Vec<String> = Vec::new();
    let mut remaining: Vec<char> = all;
    let mut carry_lang: Option<String> = None;
    let mut carry_header: Option<Vec<char>> = None;

    while !remaining.is_empty() {
        let prefix: Vec<char> = match (&carry_lang, &carry_header) {
            (Some(lang), _) => format!("```{lang}\n").chars().collect(),
            (None, Some(header)) => {
                let mut out = header.clone();
                out.push('\n');
                out
            }
            (None, None) => Vec::new(),
        };
        let prefix_units = units(&prefix);
        let body_budget = max_units.saturating_sub(INDICATOR_RESERVE);
        // Body budget after prefix/fence/indicator; floored so a tiny
        // `max_units` cannot stall the loop.
        let mut headroom = max_units
            .saturating_sub(INDICATOR_RESERVE)
            .saturating_sub(prefix_units)
            .saturating_sub(fence_close_units);
        if headroom < 1 {
            headroom = (max_units / 2).max(1);
        }
        // Remainder fits in one final chunk; close a reopened fence if open.
        if prefix_units + units(&remaining) <= body_budget {
            let mut final_chunk = to_str(&prefix);
            final_chunk.push_str(&to_str(&remaining));
            if let Some(lang) = &carry_lang {
                if fence_state_after(&remaining, true, lang.clone()).0 {
                    final_chunk.push_str(FENCE_CLOSE);
                }
            }
            chunks.push(final_chunk);
            break;
        }
        // Natural split: newline, then space.
        let cp_limit = custom_unit_to_cp(&remaining, headroom).max(1);
        let mut split_at = match rfind_char(&remaining, 0, cp_limit, '\n') {
            Some(i) => i,
            None => 0,
        };
        if split_at < cp_limit / 2 {
            split_at = rfind_char(&remaining, 0, cp_limit, ' ').unwrap_or(0);
        }
        if split_at < 1 {
            split_at = cp_limit.min(remaining.len().saturating_sub(1)).max(1);
        }
        // Retreat out of an open inline code span or Markdown link. Each
        // guard's retreat can re-expose the other's hazard, so settle to a
        // fixed point; `split_at` strictly decreases per move, guaranteeing
        // termination.
        loop {
            let candidate = &remaining[..split_at.min(remaining.len())];
            let mut moved = false;
            let backticks = candidate.iter().filter(|&&c| c == '`').count();
            let escaped = count_escaped_backticks(candidate);
            if (backticks.saturating_sub(escaped)) % 2 == 1 {
                let mut last_bt = rfind_char(candidate, 0, candidate.len(), '`');
                while let Some(pos) = last_bt {
                    if pos > 0 && candidate[pos - 1] == '\\' {
                        last_bt = rfind_char(candidate, 0, pos, '`');
                    } else {
                        break;
                    }
                }
                if let Some(pos) = last_bt {
                    if pos > 0 {
                        let space = rfind_char(candidate, 0, pos, ' ');
                        let newline = rfind_char(candidate, 0, pos, '\n');
                        let safe = [space, newline].into_iter().flatten().max();
                        if let Some(safe) = safe {
                            if safe > cp_limit / 4 {
                                split_at = safe;
                                moved = true;
                            }
                        }
                    }
                }
            }
            if let Some(lb) = open_link_bracket(&remaining[..split_at.min(remaining.len())]) {
                if lb > 0 {
                    let space = rfind_char(&remaining[..split_at], 0, lb, ' ');
                    let newline = rfind_char(&remaining[..split_at], 0, lb, '\n');
                    let safe = [space, newline].into_iter().flatten().max();
                    if let Some(safe) = safe {
                        if safe > cp_limit / 4 {
                            split_at = safe;
                            moved = true;
                        }
                    }
                }
            }
            if !moved || split_at == 0 {
                break;
            }
        }
        // Pipe tables: move a split that lands mid-table to before the header
        // when the whole table fits a fresh chunk; a larger table splits
        // between rows and the next chunk repeats the header.
        let fenced_so_far = fence_state_after(
            &remaining[..split_at],
            carry_lang.is_some(),
            carry_lang.clone().unwrap_or_default(),
        )
        .0;
        if !fenced_so_far {
            split_at = table_row_start(&remaining, split_at);
            split_at = table_rollback_point(&remaining, split_at, body_budget);
        }
        let chunk_body: Vec<char> = remaining[..split_at].to_vec();
        remaining = lstrip_ws(&remaining[split_at..]).to_vec();
        let mut full_chunk = to_str(&prefix);
        full_chunk.push_str(&to_str(&chunk_body));
        let (in_code, lang) = fence_state_after(
            &chunk_body,
            carry_lang.is_some(),
            carry_lang.clone().unwrap_or_default(),
        );
        carry_lang = if in_code { Some(lang) } else { None };
        if in_code {
            full_chunk.push_str(FENCE_CLOSE);
        }
        let full_chars: Vec<char> = full_chunk.chars().collect();
        carry_header = if in_code {
            None
        } else {
            table_header_to_repeat(&full_chars, &remaining, (max_units / 4).max(1)).map(
                |(header, separator)| {
                    let mut block = header;
                    block.push('\n');
                    block.extend(separator);
                    block
                },
            )
        };
        chunks.push(full_chunk);
        if chunks.len() > 1 && !in_code {
            // Keep the loop honest: an indicator reserve must not let a chunk
            // blow past the platform ceiling.
            let total = chunk_indicator_len(chunks.len(), chunks.len());
            debug_assert!(total < INDICATOR_RESERVE);
        }
    }

    if chunks.len() > 1 {
        let total = chunks.len();
        chunks = chunks
            .into_iter()
            .enumerate()
            .map(|(i, chunk)| format!("{chunk} ({}/{})", i + 1, total))
            .collect();
    }
    chunks
}

fn chunk_indicator_len(index: usize, total: usize) -> usize {
    format!(" ({index}/{total})").len()
}

/// UTF-16 code units, the unit Telegram counts a message in.
pub(crate) fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Room for the closers a carried entity adds (`||**~~*_` is 9 at most).
pub(crate) const ENTITY_CARRY_RESERVE: usize = 20;

static CHUNK_INDICATOR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r" \(\d+/\d+\)$").unwrap());

/// The chunk without its trailing `(n/m)` progress indicator.
fn strip_indicator(chunk: &str) -> &str {
    match CHUNK_INDICATOR.find(chunk) {
        Some(found) => &chunk[..found.start()],
        None => chunk,
    }
}

static RAW_CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)```.*?(?:```|$)|`[^`\n]*`").unwrap());

/// One delimiter still open while the reply is paired.
struct OpenDelimiter {
    mark: String,
    entry: usize,
    line: usize,
    paragraph: usize,
}

enum Op {
    Cut,
    Pop,
    Open { entry: usize, mark: &'static str },
}

/// Close each chunk's still-open inline entity before it and reopen it in the
/// next chunk, so `**bold**` cut in half renders styled on both sides instead
/// of being escaped into a literal `**`.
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
    let cuts = cut_positions(content, chunks);
    let plan = raw_carry_plan(content, &cuts);
    apply_carry(chunks, &plan, max_units)
}

/// Where in *content* (in chars) each cut between chunks falls.
fn cut_positions(content: &str, chunks: &[String]) -> Vec<Option<usize>> {
    let mut cuts = Vec::with_capacity(chunks.len().saturating_sub(1));
    let mut pos = 0usize;
    for chunk in chunks.iter().take(chunks.len().saturating_sub(1)) {
        let piece = strip_indicator(chunk);
        // A continuation chunk opens with the fence the chunker synthesized.
        let head = match piece.split_once('\n') {
            Some((first, rest)) if first.trim_start().starts_with("```") => rest,
            _ => piece,
        };
        let core = [piece, head, head]
            .into_iter()
            .chain(piece.strip_suffix("\n```"))
            .chain(head.strip_suffix("\n```"))
            .find(|candidate| !candidate.is_empty() && content[pos..].starts_with(*candidate));
        let Some(core) = core else {
            cuts.push(None);
            continue;
        };
        pos += core.len();
        while let Some(ch) = content[pos..].chars().next() {
            if !ch.is_whitespace() {
                break;
            }
            pos += ch.len_utf8();
        }
        cuts.push(Some(content[..pos].chars().count()));
    }
    cuts
}

/// Accumulates the pairing pass: which delimiters a later run really closes,
/// and the marks still open at every cut.
struct Planner {
    open: Vec<OpenDelimiter>,
    ops: Vec<Op>,
    closed: HashSet<usize>,
    line: usize,
    paragraph: usize,
}

impl Planner {
    fn new() -> Self {
        Self {
            open: Vec::new(),
            ops: Vec::new(),
            closed: HashSet::new(),
            line: 0,
            paragraph: 0,
        }
    }

    fn cut(&mut self) {
        self.ops.push(Op::Cut);
    }

    fn line_break(&mut self, blank: bool) {
        self.line += 1;
        if blank {
            self.paragraph += 1;
        }
    }

    /// Register a delimiter run: close what it closes, then open what it opens.
    fn delimiter(&mut self, mark: String, opens: bool, closes: bool) {
        // An entity open at a line break (or, for `**`, a paragraph break) never closes.
        while let Some(top) = self.open.last() {
            let stale = if top.mark == "**" {
                top.paragraph != self.paragraph
            } else {
                top.line != self.line
            };
            if !stale {
                break;
            }
            self.open.pop();
        }
        let mut left = mark.as_str();
        if closes {
            while !left.is_empty() {
                let Some(top) = self.open.last() else { break };
                if !left.starts_with(top.mark.as_str()) {
                    break;
                }
                let width = top.mark.len();
                let entry = top.entry;
                self.open.pop();
                self.closed.insert(entry);
                self.ops.push(Op::Pop);
                left = &left[width..];
            }
        }
        if left == mark && opens {
            for part in run_parts(&mark) {
                let entry = self.ops.len();
                self.open.push(OpenDelimiter {
                    mark: part.to_string(),
                    entry,
                    line: self.line,
                    paragraph: self.paragraph,
                });
                self.ops.push(Op::Open { entry, mark: part });
            }
        }
    }

    /// Replay, keeping only the delimiters a later run closes: an entity nothing
    /// closes is a literal character, not something the cut broke.
    fn plan(self) -> Vec<Vec<&'static str>> {
        let mut plan: Vec<Vec<&'static str>> = Vec::new();
        let mut carried: Vec<&'static str> = Vec::new();
        for op in self.ops {
            match op {
                Op::Cut => plan.push(carried.clone()),
                Op::Pop => {
                    carried.pop();
                }
                Op::Open { entry, mark } => {
                    if self.closed.contains(&entry) {
                        carried.push(mark);
                    }
                }
            }
        }
        plan
    }
}

fn raw_carry_plan(content: &str, cuts: &[Option<usize>]) -> Vec<Vec<&'static str>> {
    let masked = mask_code(content);
    let mut planner = Planner::new();
    let mut cut = 0usize;
    let mut i = 0usize;
    while i < masked.len() {
        while cuts
            .get(cut)
            .is_some_and(|position| position.is_some_and(|position| position <= i))
        {
            planner.cut();
            cut += 1;
        }
        match masked[i] {
            '\n' => {
                let blank = masked.get(i + 1) == Some(&'\n');
                planner.line_break(blank);
                i += 1;
            }
            '*' => {
                let mut end = i + 1;
                while masked.get(end) == Some(&'*') {
                    end += 1;
                }
                let (start, width) = star_run(&masked, i, end);
                if width > 0 {
                    planner.delimiter(
                        "*".repeat(width),
                        masked
                            .get(start + width)
                            .is_some_and(|after| !after.is_whitespace()),
                        start > 0 && !masked[start - 1].is_whitespace(),
                    );
                }
                i = end;
            }
            '~' if masked.get(i + 1) == Some(&'~') => {
                if !escaped(&masked, i) {
                    planner.delimiter("~~".to_string(), true, true);
                }
                i += 2;
            }
            '|' if masked.get(i + 1) == Some(&'|') => {
                if !escaped(&masked, i) {
                    planner.delimiter("||".to_string(), true, true);
                }
                i += 2;
            }
            '_' => {
                // `_` renders as italic here, so it is carried too — but only
                // where pulldown-cmark pairs it: never inside a word.
                if !escaped(&masked, i) {
                    let before = i.checked_sub(1).map(|pos| masked[pos]);
                    let after = masked.get(i + 1).copied();
                    let word = |ch: char| ch.is_alphanumeric() || ch == '_';
                    let intraword = before.is_some_and(word) && after.is_some_and(word);
                    planner.delimiter(
                        "_".to_string(),
                        !intraword && after.is_some_and(|ch| !ch.is_whitespace()),
                        !intraword && before.is_some_and(|ch| !ch.is_whitespace()),
                    );
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    while cut < cuts.len() {
        planner.cut();
        cut += 1;
    }
    planner.plan()
}

/// How a run splits when it opens: `***` opens a `**` and a `*`.
fn run_parts(mark: &str) -> Vec<&'static str> {
    if mark.starts_with('*') {
        let mut parts = vec!["**"; mark.len() / 2];
        if mark.len() % 2 == 1 {
            parts.push("*");
        }
        parts
    } else if mark == "~~" {
        vec!["~~"]
    } else if mark == "||" {
        vec!["||"]
    } else {
        vec!["_"]
    }
}

fn apply_carry(chunks: &[String], plan: &[Vec<&'static str>], max_units: usize) -> Vec<String> {
    let last = chunks.len().saturating_sub(1);
    let mut out = Vec::with_capacity(chunks.len());
    let mut reopen = String::new();
    let mut carrying = true;
    for (index, chunk) in chunks.iter().enumerate() {
        let (body, indicator) = match CHUNK_INDICATOR.find(chunk) {
            Some(found) => (&chunk[..found.start()], &chunk[found.start()..]),
            None => (chunk.as_str(), ""),
        };
        let mut body = format!("{reopen}{body}");
        reopen.clear();
        if carrying && index < last {
            let marks = plan.get(index).map(Vec::as_slice).unwrap_or(&[]);
            let closers: String = marks.iter().rev().copied().collect();
            if utf16_len(&body) + utf16_len(&closers) <= max_units {
                body.push_str(&closers);
                reopen = marks.iter().copied().collect();
            } else {
                carrying = false;
            }
        }
        out.push(format!("{body}{indicator}"));
    }
    out
}

/// *content* with inline code and fenced blocks blanked out, keeping newlines.
fn mask_code(content: &str) -> Vec<char> {
    let mut masked: Vec<char> = content.chars().collect();
    let mut chars_before = 0usize;
    let mut consumed = 0usize;
    for found in RAW_CODE.find_iter(content) {
        chars_before += content[consumed..found.start()].chars().count();
        consumed = found.start();
        for ch in masked
            .iter_mut()
            .skip(chars_before)
            .take(found.as_str().chars().count())
        {
            if *ch != '\n' {
                *ch = ' ';
            }
        }
    }
    masked
}

/// Whether the character at *index* is backslash-escaped.
fn escaped(chars: &[char], index: usize) -> bool {
    let mut backslashes = 0usize;
    let mut cursor = index;
    while cursor > 0 && chars[cursor - 1] == '\\' {
        backslashes += 1;
        cursor -= 1;
    }
    backslashes % 2 == 1
}

/// The real start and width of a `*` run, dropping a first star that is escaped.
fn star_run(chars: &[char], start: usize, end: usize) -> (usize, usize) {
    if escaped(chars, start) {
        if end - start == 1 {
            return (start, 0);
        }
        return (start + 1, end - start - 1);
    }
    (start, end - start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telegram_markdown::to_markdown_v2;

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

    #[test]
    fn bold_split_across_chunks_is_closed_and_reopened() {
        let content = "alpha beta gamma delta\n**bold text spanning the boundary here**\nomega";
        let (chunks, open, carried) = straddling(content, "**", 40);
        // Without the carry the first half cannot parse: the markers escape.
        assert!(
            to_markdown_v2(&chunks[open]).contains("\\*\\*"),
            "{:?}",
            chunks[open]
        );
        assert_eq!(
            carried[open].matches("**").count(),
            2,
            "{:?}",
            carried[open]
        );
        assert!(
            carried[open + 1].starts_with("**"),
            "{:?}",
            carried[open + 1]
        );
        assert!(
            !to_markdown_v2(&carried[open]).contains("\\*"),
            "{:?}",
            carried[open]
        );
    }

    #[test]
    fn spoiler_split_across_chunks_is_closed_and_reopened() {
        let content = "alpha beta gamma delta\n||spoiler text spanning the boundary||\nomega";
        let (_chunks, open, carried) = straddling(content, "||", 40);
        assert_eq!(
            carried[open].matches("||").count(),
            2,
            "{:?}",
            carried[open]
        );
        assert!(
            carried[open + 1].starts_with("||"),
            "{:?}",
            carried[open + 1]
        );
    }

    #[test]
    fn italic_split_across_chunks_is_closed_and_reopened() {
        let content = "alpha beta gamma delta\n_inline italic spanning the boundary_\nomega";
        let (_chunks, open, carried) = straddling(content, "_", 40);
        assert_eq!(carried[open].matches('_').count(), 2, "{:?}", carried[open]);
        assert!(
            carried[open + 1].starts_with('_'),
            "{:?}",
            carried[open + 1]
        );
    }

    #[test]
    fn intraword_underscores_are_literals() {
        let content = "alpha beta gamma delta\nsnake_case_identifier stays put\nomega";
        let chunks = chunk_markdown_message(content, 40);
        assert!(chunks.len() > 1);
        assert_eq!(carry_raw_emphasis(content, &chunks, 4096), chunks);
    }

    #[test]
    fn escaped_and_bullet_stars_are_literals() {
        let escaped = "alpha beta gamma delta\n\\*literal star run that keeps its escape\\*\nomega";
        let chunks = chunk_markdown_message(escaped, 40);
        assert!(chunks.len() > 1);
        assert_eq!(carry_raw_emphasis(escaped, &chunks, 4096), chunks);

        let bullets = "* one item here\n* two item here\n* three item here\n* four item here\n";
        let chunks = chunk_markdown_message(bullets, 40);
        assert!(chunks.len() > 1);
        assert_eq!(carry_raw_emphasis(bullets, &chunks, 4096), chunks);
    }

    #[test]
    fn carried_chunks_stay_within_the_ceiling() {
        let content = format!("**{}**\n", "bold words here ".repeat(400));
        let chunks = chunk_markdown_message(&content, 4096);
        assert!(chunks.len() > 1);
        let carried = carry_raw_emphasis(&content, &chunks, 4096);
        for chunk in &carried {
            assert!(
                utf16_len(chunk) <= 4096,
                "chunk over limit: {}",
                utf16_len(chunk)
            );
        }
    }

    fn units_of(text: &str) -> usize {
        text.encode_utf16().count()
    }

    #[test]
    fn short_text_is_one_chunk() {
        let chunks = chunk_markdown_message("hello", 4096);
        assert_eq!(chunks, vec!["hello"]);
    }

    #[test]
    fn every_chunk_respects_the_ceiling() {
        let text = "word ".repeat(3000);
        let chunks = chunk_markdown_message(&text, 4096);
        assert!(chunks.len() > 1);
        for chunk in &chunks {
            assert!(
                units_of(chunk) <= 4096,
                "chunk over limit: {} units",
                units_of(chunk)
            );
        }
    }

    #[test]
    fn no_content_is_lost() {
        let text = "alpha beta gamma\n\n".repeat(500);
        let chunks = chunk_markdown_message(&text, 1000);
        let joined: String = chunks
            .iter()
            .map(|c| c.split(" (").next().unwrap_or(c).to_string())
            .collect::<Vec<_>>()
            .join("");
        let original: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        let recovered: String = joined.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(recovered.len() >= original.len() - 8);
    }

    #[test]
    fn split_does_not_land_inside_a_fence() {
        let body = "x".repeat(1200);
        let text = format!("intro\n\n```rust\n{body}\n```\n\noutro");
        let chunks = chunk_markdown_message(&text, 400);
        assert!(chunks.len() > 1);
        // Every chunk must have balanced fences.
        for chunk in &chunks {
            let fences = chunk.matches("```").count();
            assert_eq!(fences % 2, 0, "unbalanced fence in chunk: {chunk}");
        }
    }

    #[test]
    fn fence_reopens_with_the_same_language() {
        let body = "let x = 1;\n".repeat(200);
        let text = format!("```rust\n{body}```");
        let chunks = chunk_markdown_message(&text, 500);
        assert!(chunks.len() > 2);
        for chunk in chunks.iter().skip(1) {
            assert!(
                chunk.starts_with("```rust"),
                "continuation should reopen the fence: {}",
                &chunk[..chunk.len().min(40)]
            );
        }
    }

    #[test]
    fn chunked_messages_carry_progress_indicators() {
        let text = "line of prose\n".repeat(400);
        let chunks = chunk_markdown_message(&text, 600);
        assert!(chunks.len() > 1);
        let total = chunks.len();
        assert!(chunks[0].ends_with(&format!("(1/{total})")));
        assert!(chunks[total - 1].ends_with(&format!("({total}/{total})")));
    }

    #[test]
    fn utf16_len_counts_surrogate_pairs() {
        assert_eq!("abc".encode_utf16().count(), 3);
        assert_eq!("中文".encode_utf16().count(), 2);
        assert_eq!("😀".encode_utf16().count(), 2);
    }

    #[test]
    fn table_separator_detection() {
        assert!(is_table_separator(
            &"| --- | --- |".chars().collect::<Vec<_>>()
        ));
        assert!(is_table_separator(&":-|:-:".chars().collect::<Vec<_>>()));
        assert!(!is_table_separator(&"---".chars().collect::<Vec<_>>()));
        assert!(!is_table_separator(
            &"| a | b |".chars().collect::<Vec<_>>()
        ));
    }

    #[test]
    fn table_row_keeps_cells_intact() {
        let table = "| a | b |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |\n";
        let text = format!(
            "{}text{}{}",
            "filler\n".repeat(50),
            table,
            "more\n".repeat(50)
        );
        let chunks = chunk_markdown_message(&text, 300);
        // A row is never cut in half: every chunk's table lines end with '|'.
        for chunk in &chunks {
            for line in chunk.lines() {
                if line.contains('|') && !line.trim().is_empty() {
                    assert!(line.trim_end().ends_with('|'), "table row was cut: {line}");
                }
            }
        }
    }

    #[test]
    fn open_link_is_not_split() {
        let link = "[a very long link label text](https://example.com/x)";
        let text = format!("{}{}", "filler words here\n".repeat(40), link);
        let chunks = chunk_markdown_message(&text, 300);
        for chunk in &chunks {
            let opens = chunk.matches('[').count();
            let closes = chunk.matches(']').count();
            assert_eq!(opens, closes, "unbalanced link brackets: {chunk}");
        }
    }

    #[test]
    fn empty_input_yields_one_empty_chunk() {
        let chunks = chunk_markdown_message("", 4096);
        assert_eq!(chunks, vec![String::new()]);
    }
}
