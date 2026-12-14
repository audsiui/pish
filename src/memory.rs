use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::bail;

use crate::paths::{self, PishPaths};

/// Memory files are read-modify-write; serialize all writers in this process.
static MEMORY_LOCK: Mutex<()> = Mutex::new(());

pub const MEMORY_CHAR_LIMIT: usize = 2200;
pub const USER_CHAR_LIMIT: usize = 1375;
/// Entries echoed back on an over-budget failure, so the model can consolidate.
const LISTED_ENTRIES: usize = 20;
const LISTED_ENTRY_CHARS: usize = 500;
const AMBIGUOUS_PREVIEW_CHARS: usize = 80;
const ENTRY_DELIMITER: &str = "\n§\n";

/// A memory write failure. `kind` is the machine-readable class a caller (and
/// the model) can act on; `current_entries`/`closest_entries` carry the context
/// the fix needs, so the model never has to guess at the store.
#[derive(Debug)]
pub struct MemoryError {
    pub message: String,
    pub kind: &'static str,
    pub current_entries: Option<Vec<String>>,
    pub closest_entries: Option<Vec<String>>,
}

impl MemoryError {
    fn new(kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind,
            current_entries: None,
            closest_entries: None,
        }
    }
}

impl std::fmt::Display for MemoryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for MemoryError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryTarget {
    Memory,
    User,
}

impl MemoryTarget {
    pub fn parse(value: &str) -> anyhow::Result<Self> {
        match value {
            "memory" | "agent" => Ok(Self::Memory),
            "user" => Ok(Self::User),
            other => bail!("未知 target: {other}（可用 memory / user）"),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::User => "user",
        }
    }

    pub fn filename(self) -> &'static str {
        match self {
            Self::Memory => "MEMORY.md",
            Self::User => "USER.md",
        }
    }

    pub fn char_limit(self) -> usize {
        match self {
            Self::Memory => MEMORY_CHAR_LIMIT,
            Self::User => USER_CHAR_LIMIT,
        }
    }
}

/// One parsed `/memory ...` subcommand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryCommand<'a> {
    Add {
        target: MemoryTarget,
        content: &'a str,
    },
    Remove {
        target: MemoryTarget,
        content: &'a str,
    },
}

/// Parse the argument of `/memory [add|remove|user] <text>` for chat entries.
pub fn parse_command_argument(arg: &str) -> anyhow::Result<MemoryCommand<'_>> {
    let arg = arg.trim();
    if arg.is_empty() || arg == "user" || arg == "add" || arg == "remove" {
        bail!("缺少记忆内容");
    }
    let (target, rest) = match arg.strip_prefix("user ") {
        Some(rest) => (MemoryTarget::User, rest.trim()),
        None => (MemoryTarget::Memory, arg),
    };
    if rest.is_empty() || rest == "add" || rest == "remove" {
        bail!("缺少记忆内容");
    }
    if let Some(content) = rest.strip_prefix("remove ") {
        let content = content.trim();
        if content.is_empty() {
            bail!("缺少要删除的记忆内容");
        }
        return Ok(MemoryCommand::Remove { target, content });
    }
    if let Some(content) = rest.strip_prefix("add ") {
        let content = content.trim();
        if content.is_empty() {
            bail!("缺少记忆内容");
        }
        return Ok(MemoryCommand::Add { target, content });
    }
    Ok(MemoryCommand::Add {
        target,
        content: rest,
    })
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct MemoryOperation {
    /// One of: add, patch, remove.
    pub action: String,
    /// Text to add, or the replacement text for patch.
    #[serde(default)]
    pub content: Option<String>,
    /// Existing text to locate for patch/remove.
    #[serde(default)]
    pub old_text: Option<String>,
}

/// Current memory text, with a UTF-8 BOM and a missing file both treated as
/// "nothing stored yet".
pub fn read(paths: &PishPaths, target: MemoryTarget) -> Result<String, MemoryError> {
    read_entries(paths, target).map(|(raw, _)| raw)
}

/// `/memory` without arguments: a one-line health header (usage against the
/// hard limit, entry count) followed by the stored text.
pub fn overview(paths: &PishPaths, target: MemoryTarget) -> Result<String, MemoryError> {
    // Measure the same view the hard-limit check uses: entries trimmed, blanks
    // dropped and duplicates removed. A hand-edited file can differ from it.
    let (raw, entries) = read_entries(paths, target)?;
    let count = entries.join(ENTRY_DELIMITER).chars().count();
    let limit = target.char_limit();
    let percent = (count.saturating_mul(100) / limit.max(1)).min(100);
    let label = match target {
        MemoryTarget::Memory => "MEMORY",
        MemoryTarget::User => "USER",
    };
    let header = format!(
        "== {label} {count}/{limit} chars ({percent}%), {} 条 ==",
        entries.len()
    );
    let body = raw.trim();
    if body.is_empty() {
        return Ok(format!("{header}\n（空）"));
    }
    Ok(format!("{header}\n{body}"))
}

/// Existing entries whose text overlaps `contents`, as previews for a warning.
/// Conservative on purpose: a normalized containment in either direction, with
/// entries identical to the just-added text and text too short to be meaningful
/// filtered out. Typography-only variants still warn because the store dedupes
/// on exact text only. Read-only.
pub fn similar_entries(
    paths: &PishPaths,
    target: MemoryTarget,
    contents: &[String],
) -> Result<Vec<String>, MemoryError> {
    /// A shorter needle matches too much to be a useful warning.
    const MIN_NEEDLE_CHARS: usize = 16;
    /// A short existing entry would be "contained" by everything.
    const MIN_HAYSTACK_CHARS: usize = 8;
    const MAX_SIMILAR: usize = 3;

    // Entries written by this call: warning about the text that was just stored
    // is noise, and an exact duplicate is not a near-duplicate. Compare raw
    // trimmed text, not the normalized form — a typography-only variant is
    // still stored as a second entry, so it must still warn.
    let added: Vec<&str> = contents.iter().map(|content| content.trim()).collect();
    let (_, entries) = read_entries(paths, target)?;
    let mut previews: Vec<String> = Vec::new();
    for content in contents {
        let needle = normalize_for_match(content);
        if needle.chars().count() < MIN_NEEDLE_CHARS {
            continue;
        }
        for entry in &entries {
            let haystack = normalize_for_match(entry);
            if added.contains(&entry.as_str()) || haystack.chars().count() < MIN_HAYSTACK_CHARS {
                continue;
            }
            if !(haystack.contains(&needle) || needle.contains(&haystack)) {
                continue;
            }
            let preview = clip(entry.as_str(), LISTED_ENTRY_CHARS);
            if previews.iter().any(|seen| seen == &preview) {
                continue;
            }
            if previews.len() == MAX_SIMILAR {
                return Ok(previews);
            }
            previews.push(preview);
        }
    }
    Ok(previews)
}

/// Append one entry. Re-appending an entry that already exists is a no-op, so a
/// repeated save never duplicates.
pub fn append(
    paths: &PishPaths,
    target: MemoryTarget,
    content: &str,
) -> Result<String, MemoryError> {
    let content = content.trim();
    if content.is_empty() {
        return Err(MemoryError::new("missing_content", "content 不能为空"));
    }
    with_memory_lock(paths, target, || {
        let (raw, mut entries) = read_entries(paths, target)?;
        if entries.iter().any(|entry| entry == content) {
            return Ok(entries.join(ENTRY_DELIMITER));
        }
        let current = entries.join(ENTRY_DELIMITER).chars().count();
        let before = entries.clone();
        entries.push(content.to_string());
        // Drift first: a file carrying an oversized entry is the real obstacle,
        // and rewriting it would drop text the model cannot see.
        guard_drift(paths, target, &raw, &before, &entries)?;
        let total = entries.join(ENTRY_DELIMITER).chars().count();
        if total > target.char_limit() {
            let existing = &entries[..entries.len().saturating_sub(1)];
            return Err(add_overflow_error(
                target,
                existing,
                current,
                total,
                content.chars().count(),
            ));
        }
        write_entries(paths, target, &entries)?;
        Ok(entries.join(ENTRY_DELIMITER))
    })
}

/// Apply a batch of add/patch/remove operations as one atomic edit. The char
/// limit is enforced only on the final result, so a batch may remove entries
/// and grow elsewhere in the same call.
pub fn apply_operations(
    paths: &PishPaths,
    target: MemoryTarget,
    operations: &[MemoryOperation],
) -> Result<String, MemoryError> {
    if operations.is_empty() {
        return Err(MemoryError::new("invalid_args", "operations 不能为空"));
    }
    with_memory_lock(paths, target, || {
        let (raw, before) = read_entries(paths, target)?;
        let mut working = before.clone();
        for (index, operation) in operations.iter().enumerate() {
            let label = format!("Operation {} ({})", index + 1, operation.action);
            match operation.action.as_str() {
                "add" => {
                    let content = operation.content.as_deref().map(str::trim).unwrap_or("");
                    if content.is_empty() {
                        return Err(MemoryError::new(
                            "missing_content",
                            format!("{label}: content is required."),
                        ));
                    }
                    if !working.iter().any(|entry| entry == content) {
                        working.push(content.to_string());
                    }
                }
                "patch" => {
                    let old = operation.old_text.as_deref().map(str::trim).unwrap_or("");
                    if old.is_empty() {
                        return Err(MemoryError::new(
                            "missing_old_text",
                            format!("{label}: old_text is required."),
                        ));
                    }
                    let Some(new_text) = operation.content.as_deref() else {
                        return Err(MemoryError::new(
                            "missing_content",
                            format!(
                                "{label}: content is required — the replacement text for the old_text span."
                            ),
                        ));
                    };
                    let index = match find_unique_match(&working, old) {
                        Ok(index) => index,
                        Err(err) => return Err(prefixed(err, &label)),
                    };
                    let entry = working[index].clone();
                    let count = span_occurrences(&entry, old);
                    if count > 1 {
                        return Err(MemoryError {
                            kind: "ambiguous_span",
                            message: format!(
                                "{label}: '{old}' appears {count} times in the matched entry, and patch edits one span. Include more surrounding text so old_text occurs once."
                            ),
                            current_entries: None,
                            closest_entries: None,
                        });
                    }
                    let patched = match count {
                        1 => entry.replacen(old, new_text, 1),
                        _ => match replace_folded(&entry, old, new_text) {
                            Some(patched) => patched,
                            None => {
                                return Err(MemoryError::new(
                                    "no_match",
                                    format!("{label}: No entry matched '{old}'."),
                                ));
                            }
                        },
                    };
                    if patched == entry {
                        return Err(MemoryError::new(
                            "noop",
                            format!(
                                "{label}: Patch is a no-op: '{old}' -> '{new_text}' leaves the entry unchanged."
                            ),
                        ));
                    }
                    working[index] = patched;
                }
                "remove" => {
                    let old = operation.old_text.as_deref().map(str::trim).unwrap_or("");
                    if old.is_empty() {
                        return Err(MemoryError::new(
                            "missing_old_text",
                            format!("{label}: old_text is required."),
                        ));
                    }
                    let index = match find_unique_match(&working, old) {
                        Ok(index) => index,
                        Err(err) => return Err(prefixed(err, &label)),
                    };
                    working.remove(index);
                }
                other => {
                    return Err(MemoryError::new(
                        "invalid_args",
                        format!("{label}: unknown action. Use add, patch, or remove. ({other})"),
                    ));
                }
            }
        }

        let single_remove = operations.len() == 1 && operations[0].action == "remove";
        if !before.is_empty() && working.is_empty() && !single_remove {
            return Err(MemoryError::new(
                "would_empty",
                format!(
                    "Refusing to empty {}: this batch would remove every entry from a previously non-empty store. Keep at least one entry — merge overlapping entries into a shorter one instead of removing the last one. To delete the final entry deliberately, remove it alone in a one-item batch.",
                    target.filename()
                ),
            ));
        }
        // A remove-only batch or a duplicate add never grows the store, so a cap
        // lowered after the fact cannot block cleanup.
        guard_drift(paths, target, &raw, &before, &working)?;
        let grows = !(operations
            .iter()
            .all(|operation| operation.action == "remove")
            || (operations.len() == 1 && working == before));
        if grows {
            check_budget(target, &working)?;
        }
        write_entries(paths, target, &working)?;
        Ok(working.join(ENTRY_DELIMITER))
    })
}

fn prefixed(err: MemoryError, label: &str) -> MemoryError {
    MemoryError {
        message: format!("{label}: {}", err.message),
        kind: err.kind,
        current_entries: err.current_entries,
        closest_entries: err.closest_entries,
    }
}

/// Raw file contents plus the parsed entries: `Some` text is what a later
/// rewrite is compared against for drift.
fn read_entries(
    paths: &PishPaths,
    target: MemoryTarget,
) -> Result<(String, Vec<String>), MemoryError> {
    let path = path(paths, target);
    let raw = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => {
            return Err(MemoryError::new(
                "read_failed",
                format!(
                    "Refusing to write {}: the file exists on disk but could not be read ({err}). Treating an unreadable file as empty and saving would wipe existing memory, so nothing was changed.",
                    target.filename()
                ),
            ));
        }
    };
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw).to_string();
    let mut seen = HashSet::new();
    let entries = raw
        .split(ENTRY_DELIMITER)
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .filter(|entry| seen.insert(entry.to_string()))
        .map(ToString::to_string)
        .collect();
    Ok((raw, entries))
}

fn write_entries(
    paths: &PishPaths,
    target: MemoryTarget,
    entries: &[String],
) -> Result<(), MemoryError> {
    let path = path(paths, target);
    let text = entries.join(ENTRY_DELIMITER);
    paths::write_private(&path, text.as_bytes())
        .map_err(|err| MemoryError::new("io", format!("写入记忆失败 {}: {err:#}", path.display())))
}

/// Typography a model re-types differently from the stored entry: every
/// quote/backtick becomes `'`, every dash/minus `-`, an over-escaped newline a
/// space, and runs of whitespace one space.
fn normalize_for_match(text: &str) -> String {
    let folded = fold_chars(text).replace("\\n", " ");
    folded.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn fold_chars(text: &str) -> String {
    text.chars()
        .map(|ch| match ch {
            '"' | '`' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}' | '\u{201c}'
            | '\u{201d}' | '\u{201e}' | '\u{201f}' => '\'',
            '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2015}'
            | '\u{2212}' => '-',
            other => other,
        })
        .collect()
}

fn substring_matches(entries: &[String], old_text: &str) -> Vec<usize> {
    let exact = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.contains(old_text))
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    if !exact.is_empty() {
        return exact;
    }
    let needle = normalize_for_match(old_text);
    if !needle.chars().any(|ch| ch.is_alphanumeric()) {
        // Punctuation or space alone would select an arbitrary whole entry.
        return Vec::new();
    }
    entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| normalize_for_match(entry).contains(&needle))
        .map(|(index, _)| index)
        .collect()
}

/// Unique entry selected by `old_text`: a whole-entry exact match wins, then a
/// byte-exact substring, then a typography-folded substring.
fn find_unique_match(entries: &[String], old_text: &str) -> Result<usize, MemoryError> {
    let matches = match entries.iter().position(|entry| entry == old_text) {
        Some(index) => vec![index],
        None => substring_matches(entries, old_text),
    };
    let distinct = matches
        .iter()
        .map(|index| entries[*index].as_str())
        .collect::<HashSet<_>>();
    if distinct.len() > 1 {
        let previews = matches
            .iter()
            .take(5)
            .map(|index| clip(entries[*index].as_str(), AMBIGUOUS_PREVIEW_CHARS))
            .collect::<Vec<_>>();
        return Err(MemoryError {
            kind: "ambiguous",
            message: format!("Multiple entries matched '{old_text}'. Be more specific."),
            current_entries: None,
            closest_entries: Some(previews),
        });
    }
    match matches.first() {
        Some(index) => Ok(*index),
        None => Err(no_match_error(entries, old_text)),
    }
}

fn no_match_error(entries: &[String], old_text: &str) -> MemoryError {
    let closest = closest_entries(entries, old_text, 3);
    let mut message = format!("No entry matched '{old_text}'.");
    if old_text.contains('§') {
        message.push_str(
            " old_text must come from ONE entry ('§' separates entries); use one op per entry.",
        );
    }
    message.push_str(" Retry with old_text copied verbatim from the intended entry");
    message.push_str(if closest.is_empty() {
        "."
    } else {
        " (closest_entries below)."
    });
    MemoryError {
        kind: "no_match",
        message,
        current_entries: None,
        closest_entries: (!closest.is_empty()).then_some(closest),
    }
}

/// Entries sharing the most words with `old_text`: a paraphrased or stale
/// `old_text` usually still shares most of them.
fn closest_entries(entries: &[String], old_text: &str, limit: usize) -> Vec<String> {
    let needle = words(old_text);
    if needle.is_empty() {
        return Vec::new();
    }
    let mut scored = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let shared = needle.intersection(&words(entry)).count();
            let score = shared as f64 / needle.len() as f64;
            (score >= 0.3).then_some((score, index))
        })
        .collect::<Vec<_>>();
    scored.sort_by(|left, right| {
        right
            .0
            .partial_cmp(&left.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(left.1.cmp(&right.1))
    });
    scored
        .into_iter()
        .take(limit)
        .map(|(_, index)| clip(entries[index].as_str(), LISTED_ENTRY_CHARS))
        .collect()
}

fn words(text: &str) -> HashSet<String> {
    text.split(|ch: char| !ch.is_alphanumeric() && ch != '_')
        .filter(|word| !word.is_empty())
        .map(|word| word.to_lowercase())
        .collect()
}

/// Occurrences of `span` in `text`, overlapping ones included: `00` occurs twice
/// in `1000`.
fn span_occurrences(text: &str, span: &str) -> usize {
    let haystack = text.as_bytes();
    let needle = span.as_bytes();
    if needle.is_empty() || needle.len() > haystack.len() {
        return 0;
    }
    (0..=haystack.len() - needle.len())
        .filter(|start| &haystack[*start..*start + needle.len()] == needle)
        .count()
}

/// Normalized text plus, for each normalized char, the raw char range it came
/// from. Lets a typography-folded span be spliced back into the stored text.
fn normalize_with_map(text: &str) -> (String, Vec<(usize, usize)>) {
    let chars = text.chars().collect::<Vec<_>>();
    let mut normalized = String::new();
    let mut map: Vec<(usize, usize)> = Vec::new();
    let mut pending_space: Option<(usize, usize)> = None;
    let mut index = 0;
    while index < chars.len() {
        let start = index;
        let ch = chars[index];
        index += 1;
        let replacement = if ch == '\\' && index < chars.len() && chars[index] == 'n' {
            index += 1;
            ' '
        } else {
            match ch {
                '"' | '`' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}' | '\u{201c}'
                | '\u{201d}' | '\u{201e}' | '\u{201f}' => '\'',
                '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2015}'
                | '\u{2212}' => '-',
                other => other,
            }
        };
        if replacement.is_whitespace() {
            match pending_space.as_mut() {
                Some(span) => span.1 = index,
                None => pending_space = Some((start, index)),
            }
            continue;
        }
        if let Some((space_start, space_end)) = pending_space.take()
            && !normalized.is_empty()
        {
            normalized.push(' ');
            map.push((space_start, space_end));
        }
        normalized.push(replacement);
        map.push((start, index));
    }
    (normalized, map)
}

fn replace_folded(entry: &str, span: &str, replacement: &str) -> Option<String> {
    let needle = normalize_for_match(span);
    if needle.is_empty() {
        return None;
    }
    let (normalized, map) = normalize_with_map(entry);
    let start = normalized.find(&needle)?;
    let start_chars = normalized[..start].chars().count();
    let end_chars = start_chars + needle.chars().count();
    let raw_start = map.get(start_chars)?.0;
    let raw_end = map.get(end_chars.checked_sub(1)?)?.1;
    let raw = entry.chars().collect::<Vec<_>>();
    if raw_end > raw.len() {
        return None;
    }
    let mut patched = raw[..raw_start].iter().collect::<String>();
    patched.push_str(replacement);
    patched.extend(raw[raw_end..].iter());
    Some(patched)
}

fn clip(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let head: String = text.chars().take(limit).collect();
    format!("{head}...")
}

fn list_entries(entries: &[String]) -> Vec<String> {
    let mut listed = entries
        .iter()
        .take(LISTED_ENTRIES)
        .map(|entry| clip(entry.as_str(), LISTED_ENTRY_CHARS))
        .collect::<Vec<_>>();
    if entries.len() > LISTED_ENTRIES {
        listed.push("...".to_string());
    }
    listed
}

/// One entry over budget: the model has not consolidated yet, so the live
/// entries come back with it (its own snapshot may predate other sessions).
fn add_overflow_error(
    target: MemoryTarget,
    existing: &[String],
    current: usize,
    total: usize,
    added: usize,
) -> MemoryError {
    let limit = target.char_limit();
    let over = total.saturating_sub(limit);
    MemoryError {
        message: format!(
            "Memory at {current}/{limit} chars; adding this entry ({added} chars) would exceed the limit by {over} chars. Retry as ONE 'operations' batch that removes or shortens (patch) stale entries from current_entries below to free at least {over} chars AND adds this entry — the limit is checked only on the batch result. If this is an exact detail rather than an every-session rule, save it with memory_ref_manage first, then remove or shorten the core entry."
        ),
        kind: "over_budget",
        current_entries: Some(list_entries(existing)),
        closest_entries: None,
    }
}

/// The final size is the only budget check, so one batch can free room and add.
fn check_budget(target: MemoryTarget, entries: &[String]) -> Result<(), MemoryError> {
    let limit = target.char_limit();
    let total = entries.join(ENTRY_DELIMITER).chars().count();
    if total <= limit {
        return Ok(());
    }
    let over = total - limit;
    Err(MemoryError {
        message: format!(
            "Applying all operations would put memory at {total}/{limit} chars, {over} over the limit. Add removes or shortening patches of other stale entries to the same batch, then retry — no operation was applied (the batch is all-or-nothing) and the limit is checked only on the batch result. If a detail belongs in a ref, save it with memory_ref_manage first, then shorten or remove the core entry."
        ),
        kind: "over_budget",
        current_entries: Some(list_entries(entries)),
        closest_entries: None,
    })
}

/// A single entry longer than the whole-file limit means the file was written
/// outside the tool (appended free text) or the limit was lowered: rewriting it
/// would silently drop content, so snapshot first and refuse unless the write
/// only deletes.
fn guard_drift(
    paths: &PishPaths,
    target: MemoryTarget,
    raw: &str,
    before: &[String],
    after: &[String],
) -> Result<(), MemoryError> {
    let limit = target.char_limit();
    if !before.iter().any(|entry| entry.chars().count() > limit) {
        return Ok(());
    }
    let after_set = after.iter().collect::<HashSet<&String>>();
    let pure_deletion = after_set.iter().all(|entry| before.contains(entry));
    if !pure_deletion {
        let backup = backup_raw(&path(paths, target), raw)?;
        return Err(MemoryError {
            message: format!(
                "Refusing to write {}: it contains an entry longer than the {limit}-char whole-file limit, which usually means free text was appended outside the memory tool or the limit was lowered. That content would be lost by rewriting the file. A snapshot was saved to {} — consolidate it into normal entries, then retry. Nothing was changed.",
                target.filename(),
                backup.display()
            ),
            kind: "drift",
            current_entries: Some(list_entries(before)),
            closest_entries: None,
        });
    }
    let drops_oversized = before
        .iter()
        .any(|entry| entry.chars().count() > limit && !after_set.contains(entry));
    if drops_oversized {
        backup_raw(&path(paths, target), raw)?;
    }
    Ok(())
}

/// `<FILE>.bak.<unix_ts>[.<n>]`, created exclusively so two snapshots in the
/// same second never overwrite each other.
fn backup_raw(path: &Path, raw: &str) -> Result<PathBuf, MemoryError> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    for attempt in 0..100 {
        let candidate = backup_path(path, stamp, attempt);
        let mut file = match OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&candidate)
        {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(MemoryError::new(
                    "backup_failed",
                    format!(
                        "无法备份记忆文件 {}（{err}）；为避免丢失内容，本次写入已取消。",
                        candidate.display()
                    ),
                ));
            }
        };
        paths::restrict_path(&candidate);
        file.write_all(raw.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|err| {
                MemoryError::new(
                    "backup_failed",
                    format!(
                        "备份记忆文件失败 {}（{err}）；为避免丢失内容，本次写入已取消。",
                        candidate.display()
                    ),
                )
            })?;
        log::info!("记忆文件已备份: {}", candidate.display());
        return Ok(candidate);
    }
    Err(MemoryError::new(
        "backup_failed",
        format!("{} 的备份文件过多，本次写入已取消。", path.display()),
    ))
}

fn backup_path(path: &Path, stamp: u64, attempt: usize) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push(format!(".bak.{stamp}"));
    if attempt > 0 {
        name.push(format!(".{attempt}"));
    }
    path.with_file_name(name)
}

fn with_memory_lock<T>(
    paths: &PishPaths,
    target: MemoryTarget,
    action: impl FnOnce() -> Result<T, MemoryError>,
) -> Result<T, MemoryError> {
    let _guard = MEMORY_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let memory_path = path(paths, target);
    std::fs::create_dir_all(&paths.memories).map_err(|err| {
        MemoryError::new(
            "io",
            format!("创建记忆目录失败 {}: {err}", paths.memories.display()),
        )
    })?;
    paths::restrict_dir(&paths.memories);
    let lock_path = memory_path.with_extension("md.lock");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|err| {
            MemoryError::new(
                "io",
                format!("打开记忆锁失败 {}: {err}", lock_path.display()),
            )
        })?;
    paths::restrict_path(&lock_path);
    lock.lock().map_err(|err| {
        MemoryError::new("io", format!("锁定记忆失败 {}: {err}", lock_path.display()))
    })?;
    let result = action();
    let _ = lock.unlock();
    result
}

fn path(paths: &PishPaths, target: MemoryTarget) -> PathBuf {
    paths.memories.join(target.filename())
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn test_paths(root: &Path) -> PishPaths {
        PishPaths {
            home: root.to_path_buf(),
            config: root.join("config.json"),
            db: root.join("state.db"),
            lock: root.join("pish.lock"),
            socket: root.join("pish.sock"),
            logs: root.join("logs"),
            memories: root.join("memories"),
            skills: root.join("skills"),
            attachments: root.join("attachments"),
        }
    }

    fn setup(name: &str) -> (std::path::PathBuf, PishPaths) {
        let root = std::env::temp_dir().join(format!("pish-memory-{name}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let paths = test_paths(&root);
        paths.ensure().unwrap();
        (root, paths)
    }

    fn op(action: &str, content: Option<&str>, old_text: Option<&str>) -> MemoryOperation {
        MemoryOperation {
            action: action.to_string(),
            content: content.map(ToString::to_string),
            old_text: old_text.map(ToString::to_string),
        }
    }

    #[test]
    fn concurrent_appends_do_not_drop_entries() {
        let (_root, paths) = setup("concurrent");
        let mut handles = Vec::new();
        for index in 0..20 {
            let paths = paths.clone();
            handles.push(std::thread::spawn(move || {
                append(&paths, MemoryTarget::Memory, &format!("entry-{index}")).unwrap();
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }

        let text = read(&paths, MemoryTarget::Memory).unwrap();
        let entries = text.split("\n§\n").collect::<Vec<_>>();
        assert_eq!(entries.len(), 20, "{text}");
        for index in 0..20 {
            assert!(text.contains(&format!("entry-{index}")), "{text}");
        }
    }

    #[test]
    fn add_is_idempotent() {
        let (_root, paths) = setup("idempotent");
        let operations = [op("add", Some("kernel: ntfs-3g"), None)];
        apply_operations(&paths, MemoryTarget::Memory, &operations).unwrap();
        apply_operations(&paths, MemoryTarget::Memory, &operations).unwrap();

        let text = read(&paths, MemoryTarget::Memory).unwrap();
        assert_eq!(text, "kernel: ntfs-3g", "{text}");
        assert_eq!(text.matches("ntfs-3g").count(), 1, "{text}");
    }

    #[test]
    fn remove_is_unique_and_reports_candidates() {
        let (_root, paths) = setup("ambiguous");
        std::fs::write(
            path(&paths, MemoryTarget::Memory),
            "alpha x note\n§\nbeta x note",
        )
        .unwrap();

        let err = apply_operations(
            &paths,
            MemoryTarget::Memory,
            &[op("remove", None, Some("x"))],
        )
        .unwrap_err();
        assert_eq!(err.kind, "ambiguous", "{err:?}");
        assert!(err.closest_entries.is_some_and(|list| !list.is_empty()));
        assert_eq!(
            read(&paths, MemoryTarget::Memory).unwrap(),
            "alpha x note\n§\nbeta x note",
            "a failed batch must not touch the file"
        );

        let err = apply_operations(
            &paths,
            MemoryTarget::Memory,
            &[op("remove", None, Some("gamma"))],
        )
        .unwrap_err();
        assert_eq!(err.kind, "no_match", "{err:?}");

        apply_operations(
            &paths,
            MemoryTarget::Memory,
            &[op("remove", None, Some("beta"))],
        )
        .unwrap();
        assert_eq!(read(&paths, MemoryTarget::Memory).unwrap(), "alpha x note");
    }

    #[test]
    fn patch_folds_typography() {
        let (_root, paths) = setup("typography");
        std::fs::write(
            path(&paths, MemoryTarget::Memory),
            "User\u{2019}s editor is \u{201c}nvim\u{201d}",
        )
        .unwrap();

        let text = apply_operations(
            &paths,
            MemoryTarget::Memory,
            &[op(
                "patch",
                Some("User's editor is \"emacs\""),
                Some("User's editor is \"nvim\""),
            )],
        )
        .unwrap();
        assert_eq!(text, "User's editor is \"emacs\"", "{text}");
        assert_eq!(
            read(&paths, MemoryTarget::Memory).unwrap(),
            "User's editor is \"emacs\""
        );
    }

    #[test]
    fn patch_keeps_the_rest_of_the_entry() {
        let (_root, paths) = setup("patch-span");
        std::fs::write(
            path(&paths, MemoryTarget::Memory),
            "deploys use make ship --target prod",
        )
        .unwrap();
        let text = apply_operations(
            &paths,
            MemoryTarget::Memory,
            &[op(
                "patch",
                Some("make ship --target staging"),
                Some("make ship --target prod"),
            )],
        )
        .unwrap();
        assert_eq!(text, "deploys use make ship --target staging", "{text}");
    }

    #[test]
    fn memory_limits_reject_growth_but_allow_shrinking() {
        let (_root, paths) = setup("limit");
        let too_big = "x".repeat(MEMORY_CHAR_LIMIT + 1);
        assert!(append(&paths, MemoryTarget::Memory, &too_big).is_err());

        let existing = format!(
            "{}\n§\nkeep",
            "y".repeat(MEMORY_CHAR_LIMIT - "\n§\nkeep".len())
        );
        std::fs::write(path(&paths, MemoryTarget::Memory), &existing).unwrap();
        let err = append(&paths, MemoryTarget::Memory, "another").unwrap_err();
        assert_eq!(err.kind, "over_budget", "{err:?}");
        assert!(err.message.contains("would exceed the limit by"), "{err:?}");

        apply_operations(
            &paths,
            MemoryTarget::Memory,
            &[op("remove", None, Some("keep"))],
        )
        .unwrap();
        assert_eq!(
            read(&paths, MemoryTarget::Memory).unwrap().chars().count(),
            MEMORY_CHAR_LIMIT - "\n§\nkeep".len()
        );
    }

    #[test]
    fn batch_operations_are_atomic_and_checked_on_final_size() {
        let (_root, paths) = setup("batch");
        let keep = format!(
            "kernel-note-{}",
            "y".repeat(MEMORY_CHAR_LIMIT - 20 - "kernel-note-".len())
        );
        std::fs::write(
            path(&paths, MemoryTarget::Memory),
            format!("older-entry\n§\n{keep}"),
        )
        .unwrap();

        let add = op("add", Some(&"x".repeat(10)), None);
        let err =
            apply_operations(&paths, MemoryTarget::Memory, std::slice::from_ref(&add)).unwrap_err();
        assert_eq!(err.kind, "over_budget", "单条 add 超出上限时必须失败");
        assert!(
            read(&paths, MemoryTarget::Memory)
                .unwrap()
                .contains("older-entry"),
            "失败的批量操作不能落盘"
        );

        let text = apply_operations(
            &paths,
            MemoryTarget::Memory,
            &[op("remove", None, Some("older-entry")), add],
        )
        .unwrap();
        assert!(!text.contains("older-entry"));
        assert!(text.contains(&"x".repeat(10)));
        assert!(text.ends_with(&"x".repeat(10)), "{text}");

        let text = apply_operations(
            &paths,
            MemoryTarget::Memory,
            &[op("patch", Some("kernel-renamed"), Some("kernel-note-"))],
        )
        .unwrap();
        assert!(text.starts_with("kernel-renamed"), "{text}");
        assert!(text.contains(&"x".repeat(10)), "{text}");
    }

    #[test]
    fn batch_can_remove_and_add_at_limit() {
        let (_root, paths) = setup("batch-limit");
        let filled = "a".repeat(MEMORY_CHAR_LIMIT);
        std::fs::write(path(&paths, MemoryTarget::Memory), &filled).unwrap();

        let text = apply_operations(
            &paths,
            MemoryTarget::Memory,
            &[
                op("remove", None, Some("a")),
                op("add", Some("fresh fact"), None),
            ],
        )
        .unwrap();
        assert_eq!(text, "fresh fact");
        assert_eq!(read(&paths, MemoryTarget::Memory).unwrap(), "fresh fact");
    }

    #[test]
    fn batch_refuses_to_empty_store() {
        let (_root, paths) = setup("would-empty");
        std::fs::write(path(&paths, MemoryTarget::Memory), "one\n§\ntwo").unwrap();

        let err = apply_operations(
            &paths,
            MemoryTarget::Memory,
            &[
                op("remove", None, Some("one")),
                op("remove", None, Some("two")),
            ],
        )
        .unwrap_err();
        assert_eq!(err.kind, "would_empty", "{err:?}");
        assert_eq!(read(&paths, MemoryTarget::Memory).unwrap(), "one\n§\ntwo");
    }

    #[test]
    fn read_strips_bom_and_dedupes() {
        let (_root, paths) = setup("bom");
        std::fs::write(
            path(&paths, MemoryTarget::Memory),
            "\u{feff}first\n§\nfirst\n§\n\n§\n  second  ",
        )
        .unwrap();
        let (_, entries) = read_entries(&paths, MemoryTarget::Memory).unwrap();
        assert_eq!(entries, vec!["first".to_string(), "second".to_string()]);
        assert_eq!(
            read(&paths, MemoryTarget::Memory).unwrap(),
            "first\n§\nfirst\n§\n\n§\n  second  "
        );
    }

    #[test]
    fn oversized_entry_is_backed_up_before_rewrite() {
        let (_root, paths) = setup("oversized");
        let glued = "g".repeat(MEMORY_CHAR_LIMIT + 50);
        std::fs::write(path(&paths, MemoryTarget::Memory), &glued).unwrap();

        let err = apply_operations(
            &paths,
            MemoryTarget::Memory,
            &[op("add", Some("normal entry"), None)],
        )
        .unwrap_err();
        assert_eq!(err.kind, "drift", "{err:?}");
        assert!(
            err.closest_entries.is_none() && err.current_entries.is_some(),
            "{err:?}"
        );
        assert_eq!(
            read(&paths, MemoryTarget::Memory).unwrap(),
            glued,
            "a drifted file must not be rewritten"
        );
        let backups = std::fs::read_dir(&paths.memories)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains(".bak."))
            .count();
        assert_eq!(backups, 1, "exactly one snapshot must exist");
    }

    #[test]
    fn memory_command_does_not_treat_target_as_content() {
        assert!(parse_command_argument("").is_err());
        assert!(parse_command_argument("user").is_err());
        assert!(parse_command_argument("add").is_err());
        assert!(parse_command_argument("remove").is_err());
        assert!(parse_command_argument("user remove").is_err());
        assert_eq!(
            parse_command_argument("user likes tea").unwrap(),
            MemoryCommand::Add {
                target: MemoryTarget::User,
                content: "likes tea"
            }
        );
        assert_eq!(
            parse_command_argument("add note").unwrap(),
            MemoryCommand::Add {
                target: MemoryTarget::Memory,
                content: "note"
            }
        );
        assert_eq!(
            parse_command_argument("plain note").unwrap(),
            MemoryCommand::Add {
                target: MemoryTarget::Memory,
                content: "plain note"
            }
        );
        assert_eq!(
            parse_command_argument("remove note").unwrap(),
            MemoryCommand::Remove {
                target: MemoryTarget::Memory,
                content: "note"
            }
        );
        assert_eq!(
            parse_command_argument("user remove likes tea").unwrap(),
            MemoryCommand::Remove {
                target: MemoryTarget::User,
                content: "likes tea"
            }
        );
        assert_eq!(
            parse_command_argument("user add likes tea").unwrap(),
            MemoryCommand::Add {
                target: MemoryTarget::User,
                content: "likes tea"
            }
        );
    }

    #[test]
    fn overview_reports_usage_and_entries() {
        let (_root, paths) = setup("overview");
        std::fs::write(path(&paths, MemoryTarget::Memory), "alpha\n§\nbeta").unwrap();
        assert_eq!(
            overview(&paths, MemoryTarget::Memory).unwrap(),
            "== MEMORY 12/2200 chars (0%), 2 条 ==\nalpha\n§\nbeta"
        );
        assert_eq!(
            overview(&paths, MemoryTarget::User).unwrap(),
            "== USER 0/1375 chars (0%), 0 条 ==\n（空）"
        );
    }

    #[test]
    fn similar_entries_flags_overlap_only() {
        let (_root, paths) = setup("similar");
        let vim = "User prefers vim for Rust development";
        let terse = "用户希望所有回复都保持简洁";
        // Only typography differs, so the store will hold both (it dedupes on
        // exact text) and the second write must still warn.
        let quoted = "User's editor is \u{201c}nvim\u{201d}";
        let straight = "User's editor is \"nvim\"";
        std::fs::write(
            path(&paths, MemoryTarget::User),
            format!("{vim}\n§\n{terse}\n§\n{quoted}"),
        )
        .unwrap();

        let similar =
            |text: &str| similar_entries(&paths, MemoryTarget::User, &[text.to_string()]).unwrap();
        assert_eq!(similar("User prefers vim"), vec![vim.to_string()]);
        assert_eq!(
            similar("用户希望所有回复都保持简洁，不要长篇解释"),
            vec![terse.to_string()]
        );
        assert_eq!(similar(straight), vec![quoted.to_string()]);
        // Unrelated, exact duplicate, and text too short to judge: no warning.
        assert!(similar("User prefers tea over coffee").is_empty());
        assert!(similar(vim).is_empty());
        assert!(similar("vim").is_empty());
        // Read-only: the store is unchanged.
        assert_eq!(
            read(&paths, MemoryTarget::User).unwrap(),
            format!("{vim}\n§\n{terse}\n§\n{quoted}")
        );
    }

    #[test]
    fn overview_measures_canonical_entries() {
        let (_root, paths) = setup("overview-canonical");
        std::fs::write(
            path(&paths, MemoryTarget::Memory),
            "  alpha  \n§\nbeta\n§\nalpha",
        )
        .unwrap();
        // Padded and duplicated entries collapse in the write path, so the
        // header must report 12 chars / 2 entries, not the raw 22 / 3.
        let out = overview(&paths, MemoryTarget::Memory).unwrap();
        assert!(
            out.starts_with("== MEMORY 12/2200 chars (0%), 2 条 ==\n"),
            "{out}"
        );
    }
}
