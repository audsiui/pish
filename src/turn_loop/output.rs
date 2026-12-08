//! Recovery helpers for untrusted model output: continuation stitching and
//! runaway-repetition detection.
//!
//! These are pure functions so the turn loop can test them without a provider.

use std::collections::{HashMap, HashSet};

/// Below this overlap a repeated prefix is more likely ordinary phrasing than
/// a re-emitted tail.
const MIN_OVERLAP_CHARS: usize = 8;
const MAX_OVERLAP_CHARS: usize = 4_096;

/// Hermes' conservative repetition thresholds: only long verbatim repeats that
/// cover a majority of the fragment trip the guard.
const MIN_FRAGMENT_CHARS: usize = 400;
const REPEAT_WINDOW_CHARS: usize = 60;
const MIN_REPEAT_COUNT: usize = 5;
const DOMINANCE_PERCENT: usize = 50;
/// The stop path discards a completed answer, so it only aborts at runaway
/// scale; asked-for repeats stay far below this.
pub(crate) const STOP_PATH_MIN_CHARS: usize = 16_000;

pub(crate) const REPETITION_NOTICE: &str =
    "[The reply degenerated into a repetition loop and was interrupted.]";

/// Join a truncated prefix with its continuation, dropping the longest suffix
/// of `prefix` that the model repeated at the start of `suffix`.
pub(crate) fn merge_continuation(prefix: &str, suffix: &str) -> String {
    if prefix.is_empty() {
        return suffix.to_string();
    }
    if suffix.is_empty() {
        return prefix.to_string();
    }
    let overlap = longest_suffix_prefix_overlap(prefix, suffix);
    let mut merged = String::with_capacity(prefix.len() + suffix.len() - overlap);
    merged.push_str(prefix);
    merged.push_str(&suffix[overlap..]);
    merged
}

fn longest_suffix_prefix_overlap(prefix: &str, suffix: &str) -> usize {
    let max = prefix.len().min(suffix.len()).min(MAX_OVERLAP_CHARS);
    if max == 0 {
        return 0;
    }
    // A suffix that is entirely repeated at the boundary is safe to drop even
    // when short; partial overlaps need enough context to avoid stripping a
    // word that merely shares two or three trailing characters.
    if suffix.len() <= max && suffix.chars().count() >= 3 && prefix.ends_with(suffix) {
        return suffix.len();
    }
    if max < MIN_OVERLAP_CHARS {
        return 0;
    }
    let mut best = 0;
    for (end, _) in suffix.char_indices() {
        if end == 0 {
            continue;
        }
        if end > max {
            break;
        }
        if prefix.ends_with(&suffix[..end]) {
            best = end;
        }
    }
    if best >= MIN_OVERLAP_CHARS { best } else { 0 }
}

/// Cheap conservative check for a repetition loop. Returns false for short
/// output, so ordinary prose and code are never judged.
pub(crate) fn is_repetition_dominated(text: &str) -> bool {
    let chars = text.chars().count();
    if chars < MIN_FRAGMENT_CHARS {
        return false;
    }
    line_repetition_dominated(text, chars) || window_count_dominated(text, chars)
}

/// Stricter form for the `stop` path: dominated repeats AND, when the text has
/// line structure, at most half of its non-empty lines are distinct.
pub(crate) fn is_runaway_repetition(text: &str) -> bool {
    if !is_repetition_dominated(text) {
        return false;
    }
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.len() < MIN_REPEAT_COUNT {
        return true;
    }
    let distinct: HashSet<&str> = lines.iter().copied().collect();
    distinct.len() * 2 <= lines.len()
}

fn line_repetition_dominated(text: &str, total_chars: usize) -> bool {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        *counts.entry(line).or_default() += 1;
    }
    counts.into_iter().any(|(line, count)| {
        count >= MIN_REPEAT_COUNT
            && line.chars().count().saturating_mul(count) * 100
                >= total_chars.saturating_mul(DOMINANCE_PERCENT)
    })
}

fn window_count_dominated(text: &str, total_chars: usize) -> bool {
    let boundaries: Vec<usize> = text.char_indices().map(|(index, _)| index).collect();
    if boundaries.len() <= REPEAT_WINDOW_CHARS {
        return false;
    }
    let needed = DOMINANCE_PERCENT
        .saturating_mul(total_chars)
        .div_ceil(100 * REPEAT_WINDOW_CHARS)
        .max(MIN_REPEAT_COUNT);
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for start in 0..boundaries.len() - REPEAT_WINDOW_CHARS {
        let from = boundaries[start];
        let to = boundaries[start + REPEAT_WINDOW_CHARS];
        let window = &text[from..to];
        let count = counts.entry(window).or_default();
        *count += 1;
        if *count >= needed {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlap_is_removed_only_when_meaningful() {
        assert_eq!(
            merge_continuation("the quick brown fox jumps over", "jumps over the dog"),
            "the quick brown fox jumps over the dog"
        );
        assert_eq!(merge_continuation("hello world", "world"), "hello world");
        assert_eq!(merge_continuation("abc", "def"), "abcdef");
        assert_eq!(merge_continuation("", "abc"), "abc");
        assert_eq!(merge_continuation("abc", ""), "abc");
    }

    #[test]
    fn short_repetition_is_not_flagged() {
        assert!(!is_repetition_dominated("ha ".repeat(20).as_str()));
        assert!(!is_runaway_repetition("ha ".repeat(20).as_str()));
    }

    #[test]
    fn line_loop_is_flagged() {
        let text = "same line\n".repeat(40);
        assert!(is_repetition_dominated(&text));
        assert!(is_runaway_repetition(&text));
    }

    #[test]
    fn distinct_batch_rows_are_not_runaway() {
        let mut text = String::new();
        for index in 0..100 {
            text.push_str(&format!("INSERT INTO t VALUES ({index}, 'row-{index}');\n"));
        }
        assert!(!is_runaway_repetition(&text));
    }
}
