use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

use super::{ToolRuntime, parse_args, result_json};
use crate::store::{NewTodo, TodoRow};

const STATUSES: [&str; 4] = ["pending", "in_progress", "completed", "cancelled"];
const MAX_TODO_ITEMS: usize = 256;
const MAX_TODO_CONTENT_CHARS: usize = 4000;
const INJECTION_HEADER: &str = "[Current task list]";
const MAX_INJECTION_CHARS: usize = 4000;
const INJECTION_TRUNCATION_MARKER: &str = "\n… (truncated)";
const MAX_INJECTION_DEPTH: usize = 8;

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct TodoItem {
    /// Stable id. In merge mode required (items without an id are ignored with a
    /// notice); in replace mode optional (missing ids are auto-generated and
    /// repaired, reported in notice).
    #[serde(default)]
    pub id: Option<String>,
    /// Task text; required and non-empty for new items, optional when merge
    /// updates an existing id. Over 4000 chars is rejected with an error.
    #[serde(default)]
    pub content: Option<String>,
    /// One of: pending, in_progress, completed, cancelled (default pending).
    /// Unknown values are coerced to pending with a notice in replace mode and
    /// ignored with a notice in merge mode. Only one in_progress is kept: in
    /// merge mode the item activated in this call wins (last activation wins),
    /// otherwise the first one is kept; the rest become pending with a notice.
    #[serde(default)]
    pub status: Option<String>,
    /// Id of the parent task for nested lists. In merge mode an empty string
    /// clears it. References to missing ids are removed and cycles are cut,
    /// reported in notice.
    #[serde(default)]
    pub parent: Option<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct TodoArgs {
    /// Full task list (when merge=false) or only the items to change
    /// (merge=true). Omit to read the current list.
    #[serde(default)]
    pub todos: Option<Vec<TodoItem>>,
    /// true: update existing items by id and append new ones (each new item needs
    /// its own id); false (default): replace the whole list. Lists over 256 items
    /// are truncated and reported in notice; content over 4000 chars is rejected.
    #[serde(default)]
    pub merge: bool,
}

pub async fn todo_list(runtime: &ToolRuntime, args: Value) -> String {
    result_json(todo_inner(runtime, args).await)
}

async fn todo_inner(runtime: &ToolRuntime, args: Value) -> Result<Value> {
    let args: TodoArgs = parse_args(args).map_err(anyhow::Error::msg)?;
    let Some(items) = args.todos else {
        let rows = runtime.store.list_todos(&runtime.session.id).await?;
        return Ok(list_json(&rows, None));
    };

    // Merge reads the current list once, applies every change in memory, then
    // reuses the atomic replace so a failed write cannot leave a partial list.
    let current = if args.merge {
        runtime.store.list_todos(&runtime.session.id).await?
    } else {
        Vec::new()
    };
    let (drafts, notice) = normalize_write(&current, &items, args.merge)?;
    let rows = drafts
        .iter()
        .map(|draft| NewTodo {
            id: Some(draft.id.as_str()),
            content: &draft.content,
            status: draft.status,
            parent: draft.parent.as_deref(),
        })
        .collect::<Vec<_>>();
    let rows = runtime
        .store
        .replace_todos(&runtime.session.id, &rows)
        .await?;
    Ok(list_json(&rows, notice))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TodoDraft {
    id: String,
    content: String,
    status: &'static str,
    parent: Option<String>,
}

fn canonical_status(raw: &str) -> Option<&'static str> {
    let normalized = raw.trim().to_ascii_lowercase();
    STATUSES
        .iter()
        .copied()
        .find(|status| *status == normalized.as_str())
}

/// Reject over-long task text instead of silently persisting a truncated
/// version; the caller can split or shorten it and retry.
fn check_content(content: &str, id: &str) -> Result<String> {
    if content.chars().count() > MAX_TODO_CONTENT_CHARS {
        bail!(
            "todo content 超过 {MAX_TODO_CONTENT_CHARS} 字符（{id}）；请拆分或精简后再写入，不会截断保存"
        );
    }
    Ok(content.to_string())
}

/// Turn a submitted list into the exact rows to persist, repairing what can be
/// repaired instead of failing the call: generated ids, truncated content,
/// coerced statuses, deduplicated ids, a single `in_progress`, and a parent
/// graph without dangling references or cycles.
fn normalize_write(
    current: &[TodoRow],
    submitted: &[TodoItem],
    merge: bool,
) -> Result<(Vec<TodoDraft>, Option<String>)> {
    let mut notices: Vec<String> = Vec::new();
    let mut merge_winner: Option<String> = None;

    let mut drafts = if merge {
        let mut drafts = current
            .iter()
            .map(|row| TodoDraft {
                id: row.id.clone(),
                content: row.content.clone(),
                status: canonical_status(&row.status).unwrap_or("pending"),
                parent: row.parent.clone(),
            })
            .collect::<Vec<_>>();
        let mut ignored = 0usize;
        for (index, item) in submitted.iter().enumerate() {
            let Some(id) = item
                .id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
            else {
                ignored += 1;
                continue;
            };
            let existing = drafts.iter().position(|draft| draft.id == id);
            let Some(existing) = existing else {
                let draft = new_draft(item, id, index + 1, &mut notices)?;
                if draft.status == "in_progress" {
                    merge_winner = Some(draft.id.clone());
                }
                drafts.push(draft);
                continue;
            };
            let draft = &mut drafts[existing];
            if let Some(content) = item
                .content
                .as_deref()
                .map(str::trim)
                .filter(|content| !content.is_empty())
            {
                draft.content = check_content(content, id)?;
            }
            if let Some(raw) = item.status.as_deref() {
                match canonical_status(raw) {
                    Some(status) => {
                        draft.status = status;
                        if status == "in_progress" {
                            merge_winner = Some(draft.id.clone());
                        }
                    }
                    None => notices.push(format!("未知 status \"{}\" 已忽略：{id}", raw.trim())),
                }
            }
            if let Some(parent) = item.parent.as_deref() {
                let parent = parent.trim();
                draft.parent = (!parent.is_empty()).then(|| parent.to_string());
            }
        }
        if ignored > 0 {
            notices.push(format!("{ignored} 项因缺少 id 被忽略"));
        }
        drafts
    } else {
        // Explicit ids are collected up front so a generated id never collides
        // with one an item declares later in the same list.
        let explicit = submitted
            .iter()
            .filter_map(|item| item.id.as_deref().map(str::trim))
            .filter(|id| !id.is_empty())
            .map(ToString::to_string)
            .collect::<HashSet<_>>();
        let mut assigned: HashSet<String> = HashSet::new();
        let mut drafts = Vec::with_capacity(submitted.len());
        for (index, item) in submitted.iter().enumerate() {
            let id = match item
                .id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
            {
                Some(id) => id.to_string(),
                None => {
                    let mut n = index + 1;
                    loop {
                        let candidate = format!("item{n}");
                        if !explicit.contains(&candidate) && !assigned.contains(&candidate) {
                            break candidate;
                        }
                        n += 1;
                    }
                }
            };
            assigned.insert(id.clone());
            drafts.push(new_draft(item, &id, index + 1, &mut notices)?);
        }

        // Same id twice: the last item wins, at the position it was submitted.
        let mut last_index: HashMap<String, usize> = HashMap::new();
        for (index, draft) in drafts.iter().enumerate() {
            if last_index.insert(draft.id.clone(), index).is_some() {
                notices.push(format!("重复 id \"{}\" 只保留最后一项", draft.id));
            }
        }
        if last_index.len() != drafts.len() {
            drafts = drafts
                .into_iter()
                .enumerate()
                .filter(|(index, draft)| last_index.get(&draft.id) == Some(index))
                .map(|(_, draft)| draft)
                .collect();
        }
        drafts
    };

    if drafts.len() > MAX_TODO_ITEMS {
        let dropped = drafts.len() - MAX_TODO_ITEMS;
        drafts.truncate(MAX_TODO_ITEMS);
        notices.push(format!("超过 {MAX_TODO_ITEMS} 项，已丢弃尾部 {dropped} 项"));
    }

    // One `in_progress` at a time: the item this call activated wins, otherwise
    // the first one already in the list.
    let winner = merge_winner
        .as_deref()
        .filter(|id| {
            drafts
                .iter()
                .any(|draft| draft.id == *id && draft.status == "in_progress")
        })
        .map(ToString::to_string)
        .or_else(|| {
            drafts
                .iter()
                .find(|draft| draft.status == "in_progress")
                .map(|draft| draft.id.clone())
        });
    if let Some(winner) = winner {
        let mut demoted = false;
        for draft in drafts.iter_mut() {
            if draft.status == "in_progress" && draft.id != winner {
                draft.status = "pending";
                demoted = true;
            }
        }
        if demoted {
            notices.push(format!(
                "多个 in_progress，已保留 \"{winner}\"，其余改为 pending"
            ));
        }
    }

    normalize_order(&mut drafts);
    sanitize_parents(&mut drafts, &mut notices);

    let notice = (!notices.is_empty()).then(|| notices.join("；"));
    Ok((drafts, notice))
}

fn new_draft(
    item: &TodoItem,
    id: &str,
    position: usize,
    notices: &mut Vec<String>,
) -> Result<TodoDraft> {
    let Some(content) = item
        .content
        .as_deref()
        .map(str::trim)
        .filter(|content| !content.is_empty())
    else {
        bail!("todo content 不能为空（第 {position} 项）");
    };
    let content = check_content(content, id)?;
    let status = match item.status.as_deref() {
        None => "pending",
        Some(raw) => match canonical_status(raw) {
            Some(status) => status,
            None => {
                notices.push(format!(
                    "未知 status \"{}\" 已改为 pending：{id}",
                    raw.trim()
                ));
                "pending"
            }
        },
    };
    Ok(TodoDraft {
        id: id.to_string(),
        content,
        status,
        parent: item
            .parent
            .as_deref()
            .map(str::trim)
            .filter(|parent| !parent.is_empty())
            .map(ToString::to_string),
    })
}

/// Lift the active step ahead of an earlier pending placeholder. A nested list
/// keeps its authored order: moving a subtask would tear it from its siblings.
fn normalize_order(drafts: &mut Vec<TodoDraft>) {
    if drafts.iter().any(|draft| draft.parent.is_some()) {
        return;
    }
    let Some(active) = drafts
        .iter()
        .position(|draft| draft.status == "in_progress")
    else {
        return;
    };
    let Some(pending) = drafts[..active]
        .iter()
        .position(|draft| draft.status == "pending")
    else {
        return;
    };
    let active = drafts.remove(active);
    drafts.insert(pending, active);
}

/// Drop dangling parent references, then break cycles by clearing the parent of
/// the node a walk returns to. Items with a broken link become roots.
fn sanitize_parents(drafts: &mut [TodoDraft], notices: &mut Vec<String>) {
    let ids = drafts
        .iter()
        .map(|draft| draft.id.clone())
        .collect::<HashSet<_>>();
    let mut dangling: Vec<String> = Vec::new();
    for draft in drafts.iter_mut() {
        if let Some(parent) = draft.parent.clone()
            && !ids.contains(&parent)
        {
            draft.parent = None;
            dangling.push(draft.id.clone());
        }
    }
    if !dangling.is_empty() {
        notices.push(format!("悬空 parent 已移除：{}", dangling.join(", ")));
    }

    let index = drafts
        .iter()
        .enumerate()
        .map(|(index, draft)| (draft.id.clone(), index))
        .collect::<HashMap<_, _>>();
    let mut cut: Vec<String> = Vec::new();
    for start in 0..drafts.len() {
        let mut walked: HashMap<String, usize> = HashMap::new();
        walked.insert(drafts[start].id.clone(), start);
        let mut node = start;
        while let Some(parent) = drafts[node].parent.clone() {
            if let Some(&hit) = walked.get(&parent) {
                drafts[hit].parent = None;
                if !cut.contains(&drafts[hit].id) {
                    cut.push(drafts[hit].id.clone());
                }
                break;
            }
            let Some(&next) = index.get(&parent) else {
                break;
            };
            node = next;
            walked.insert(parent, node);
        }
    }
    if !cut.is_empty() {
        notices.push(format!("parent 环路已剪断：{}", cut.join(", ")));
    }
}

fn item_json(row: &TodoRow) -> Value {
    let mut value = json!({"id": row.id, "content": row.content, "status": row.status});
    if let Some(parent) = &row.parent {
        value["parent"] = json!(parent);
    }
    value
}

fn summary_json(rows: &[TodoRow]) -> Value {
    let count = |status: &str| rows.iter().filter(|row| row.status == status).count();
    json!({
        "total": rows.len(),
        "pending": count("pending"),
        "in_progress": count("in_progress"),
        "completed": count("completed"),
        "cancelled": count("cancelled"),
    })
}

fn list_json(rows: &[TodoRow], notice: Option<String>) -> Value {
    let mut value = json!({
        "todos": rows.iter().map(item_json).collect::<Vec<_>>(),
        "summary": summary_json(rows),
    });
    if let Some(notice) = notice {
        value["notice"] = json!(notice);
    }
    value
}

/// Render the active part of the list for re-injection when the tool result is
/// no longer in the conversation. Finished items are omitted — they only make
/// the model redo work — unless they are ancestors of an active item.
pub(crate) fn format_for_injection(items: &[TodoRow]) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    let ids = items
        .iter()
        .map(|item| item.id.as_str())
        .collect::<HashSet<_>>();
    let mut children: HashMap<&str, Vec<&TodoRow>> = HashMap::new();
    for item in items {
        if let Some(parent) = item.parent.as_deref()
            && ids.contains(parent)
        {
            children.entry(parent).or_default().push(item);
        }
    }

    let mut visited: HashSet<&str> = HashSet::new();
    let mut lines: Vec<String> = Vec::new();
    for item in items {
        let root = item
            .parent
            .as_deref()
            .is_none_or(|parent| !ids.contains(parent));
        if !root {
            continue;
        }
        render_item(item, 0, &children, &mut visited, &mut lines);
    }
    if lines.is_empty() {
        return None;
    }

    let budget = MAX_INJECTION_CHARS.saturating_sub(INJECTION_TRUNCATION_MARKER.chars().count());
    let mut block = String::from(INJECTION_HEADER);
    let mut truncated = false;
    for line in lines {
        if block.chars().count() + 1 + line.chars().count() > budget {
            truncated = true;
            break;
        }
        block.push('\n');
        block.push_str(&line);
    }
    if truncated {
        block.push_str(INJECTION_TRUNCATION_MARKER);
    }
    Some(block)
}

fn render_item<'a>(
    item: &'a TodoRow,
    depth: usize,
    children: &HashMap<&str, Vec<&'a TodoRow>>,
    visited: &mut HashSet<&'a str>,
    lines: &mut Vec<String>,
) -> bool {
    if depth > MAX_INJECTION_DEPTH || !visited.insert(item.id.as_str()) {
        return false;
    }
    let mut child_lines: Vec<String> = Vec::new();
    let mut active_child = false;
    if let Some(kids) = children.get(item.id.as_str()) {
        for kid in kids {
            active_child |= render_item(kid, depth + 1, children, visited, &mut child_lines);
        }
    }
    let active = item.status == "pending" || item.status == "in_progress";
    if !active && !active_child {
        return false;
    }
    let marker = match item.status.as_str() {
        "completed" => "[x]",
        "in_progress" => "[>]",
        "cancelled" => "[~]",
        _ => "[ ]",
    };
    let indent = "  ".repeat(depth);
    lines.push(format!(
        "{indent}- {marker} {}. {} ({})",
        item.id, item.content, item.status
    ));
    lines.extend(child_lines);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(
        id: Option<&str>,
        content: Option<&str>,
        status: Option<&str>,
        parent: Option<&str>,
    ) -> TodoItem {
        TodoItem {
            id: id.map(ToString::to_string),
            content: content.map(ToString::to_string),
            status: status.map(ToString::to_string),
            parent: parent.map(ToString::to_string),
        }
    }

    fn row(id: &str, content: &str, status: &str, parent: Option<&str>) -> TodoRow {
        TodoRow {
            id: id.to_string(),
            session_id: "s".to_string(),
            content: content.to_string(),
            status: status.to_string(),
            parent: parent.map(ToString::to_string),
            created_at: String::new(),
        }
    }

    fn chain_terminates(drafts: &[TodoDraft]) -> bool {
        for draft in drafts {
            let mut seen: HashSet<&str> = HashSet::new();
            let mut cursor = draft;
            while let Some(parent) = cursor.parent.as_deref() {
                if !seen.insert(cursor.id.as_str()) {
                    return false;
                }
                let Some(next) = drafts.iter().find(|candidate| candidate.id == parent) else {
                    return false;
                };
                cursor = next;
            }
        }
        true
    }

    #[test]
    fn replace_assigns_missing_ids_and_rejects_oversized_content() {
        let submitted = vec![item(None, Some("first"), None, None)];
        let (drafts, _) = normalize_write(&[], &submitted, false).unwrap();
        assert_eq!(drafts[0].id, "item1");

        let long = "x".repeat(MAX_TODO_CONTENT_CHARS + 1);
        let submitted = vec![item(None, Some(long.as_str()), None, None)];
        let err = normalize_write(&[], &submitted, false).unwrap_err();
        assert!(err.to_string().contains("4000"), "{err}");
        assert!(err.to_string().contains("不会截断"), "{err}");

        // Merge updates take the same validation path.
        let current = vec![row("a", "short", "pending", None)];
        let submitted = vec![item(Some("a"), Some(long.as_str()), None, None)];
        let err = normalize_write(&current, &submitted, true).unwrap_err();
        assert!(err.to_string().contains("4000"), "{err}");

        let exact = "x".repeat(MAX_TODO_CONTENT_CHARS);
        let submitted = vec![item(None, Some(exact.as_str()), None, None)];
        let (drafts, _) = normalize_write(&[], &submitted, false).unwrap();
        assert_eq!(drafts[0].content.chars().count(), MAX_TODO_CONTENT_CHARS);
    }

    #[test]
    fn replace_coerces_unknown_status_and_dedupes_ids() {
        let submitted = vec![
            item(Some("1"), Some("first"), Some("done"), None),
            item(Some("1"), Some("second"), Some("pending"), None),
        ];
        let (drafts, notice) = normalize_write(&[], &submitted, false).unwrap();

        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].content, "second");
        assert_eq!(drafts[0].status, "pending");
        let notice = notice.expect("coercion and dedupe must be reported");
        assert!(notice.contains("未知"), "{notice}");
        assert!(notice.contains("重复 id"), "{notice}");
    }

    #[test]
    fn merge_updates_only_given_fields() {
        let current = vec![
            row("p", "parent", "pending", None),
            row("a", "X", "pending", Some("p")),
            row("b", "Y", "pending", None),
        ];
        let submitted = vec![item(Some("a"), None, Some("completed"), None)];
        let (drafts, _) = normalize_write(&current, &submitted, true).unwrap();

        let a = drafts.iter().find(|draft| draft.id == "a").unwrap();
        assert_eq!(a.status, "completed");
        assert_eq!(a.content, "X");
        assert_eq!(a.parent.as_deref(), Some("p"));
        let b = drafts.iter().find(|draft| draft.id == "b").unwrap();
        assert_eq!(b.content, "Y");
        assert_eq!(b.status, "pending");
    }

    #[test]
    fn merge_clears_parent_with_empty_string() {
        let current = vec![
            row("p", "parent", "pending", None),
            row("a", "X", "pending", Some("p")),
        ];

        let (drafts, _) =
            normalize_write(&current, &[item(Some("a"), None, None, Some(""))], true).unwrap();
        assert_eq!(
            drafts.iter().find(|draft| draft.id == "a").unwrap().parent,
            None
        );

        let (drafts, _) =
            normalize_write(&current, &[item(Some("a"), None, None, None)], true).unwrap();
        assert_eq!(
            drafts
                .iter()
                .find(|draft| draft.id == "a")
                .unwrap()
                .parent
                .as_deref(),
            Some("p")
        );
    }

    #[test]
    fn merge_appends_new_items_and_ignores_missing_ids() {
        let current = vec![row("a", "X", "pending", None)];
        let submitted = vec![
            item(None, Some("orphan"), None, None),
            item(Some("c"), Some("new"), None, None),
        ];
        let (drafts, notice) = normalize_write(&current, &submitted, true).unwrap();

        assert_eq!(drafts.len(), 2);
        assert_eq!(drafts[1].id, "c");
        assert_eq!(drafts[1].content, "new");
        let notice = notice.expect("ignored items must be reported");
        assert!(notice.contains("1 项"), "{notice}");
        assert!(notice.contains("缺少 id"), "{notice}");
    }

    #[test]
    fn several_in_progress_keep_one() {
        let submitted = vec![
            item(Some("a"), Some("A"), Some("in_progress"), None),
            item(Some("b"), Some("B"), Some("in_progress"), None),
        ];
        let (drafts, notice) = normalize_write(&[], &submitted, false).unwrap();
        assert_eq!(drafts[0].status, "in_progress");
        assert_eq!(drafts[1].status, "pending");
        assert!(notice.unwrap().contains("in_progress"));

        let current = vec![
            row("a", "A", "in_progress", None),
            row("b", "B", "pending", None),
        ];
        let (drafts, _) = normalize_write(
            &current,
            &[item(Some("b"), None, Some("in_progress"), None)],
            true,
        )
        .unwrap();
        // The winner is lifted ahead of the earlier pending placeholder, so
        // assert by id instead of by position.
        let a = drafts.iter().find(|draft| draft.id == "a").unwrap();
        let b = drafts.iter().find(|draft| draft.id == "b").unwrap();
        assert_eq!(a.status, "pending");
        assert_eq!(b.status, "in_progress");
    }

    #[test]
    fn dangling_parent_and_cycles_are_cut() {
        let cycle = vec![
            item(Some("a"), Some("A"), Some("pending"), Some("b")),
            item(Some("b"), Some("B"), Some("pending"), Some("a")),
        ];
        let (drafts, notice) = normalize_write(&[], &cycle, false).unwrap();
        assert!(chain_terminates(&drafts), "{drafts:?}");
        assert!(
            drafts.iter().any(|draft| draft.parent.is_none()),
            "the cycle must be cut: {drafts:?}"
        );
        assert!(notice.unwrap().contains("环路"));

        let dangling = vec![item(Some("a"), Some("A"), Some("pending"), Some("ghost"))];
        let (drafts, notice) = normalize_write(&[], &dangling, false).unwrap();
        assert_eq!(drafts[0].parent, None);
        assert!(notice.unwrap().contains("悬空"));
    }

    #[test]
    fn item_cap_drops_the_tail() {
        let submitted = (0..300)
            .map(|index| {
                item(
                    Some(&format!("id{index}")),
                    Some(&format!("task {index}")),
                    None,
                    None,
                )
            })
            .collect::<Vec<_>>();
        let (drafts, notice) = normalize_write(&[], &submitted, false).unwrap();

        assert_eq!(drafts.len(), MAX_TODO_ITEMS);
        assert_eq!(drafts[MAX_TODO_ITEMS - 1].id, "id255");
        let notice = notice.expect("the dropped tail must be reported");
        assert!(notice.contains("256"), "{notice}");
        assert!(notice.contains("44"), "{notice}");
    }

    #[test]
    fn injection_renders_active_items_with_nesting() {
        let items = vec![
            row("1", "parent", "pending", None),
            row("2", "child", "in_progress", Some("1")),
            row("3", "done", "completed", None),
        ];
        let text = format_for_injection(&items).expect("active items must render");

        assert!(text.starts_with(INJECTION_HEADER));
        assert!(text.contains("- [ ] 1. parent (pending)"), "{text}");
        assert!(text.contains("  - [>] 2. child (in_progress)"), "{text}");
        assert!(!text.contains("[x]"), "{text}");

        let finished_ancestor = vec![
            row("1", "parent", "completed", None),
            row("2", "child", "pending", Some("1")),
        ];
        let text = format_for_injection(&finished_ancestor).expect("active child must render");
        assert!(text.contains("- [x] 1. parent (completed)"), "{text}");

        assert!(format_for_injection(&[row("3", "done", "completed", None)]).is_none());
        assert!(format_for_injection(&[]).is_none());
    }

    #[test]
    fn injection_is_capped() {
        let items = (0..300)
            .map(|index| row(&format!("id{index}"), &"x".repeat(200), "pending", None))
            .collect::<Vec<_>>();
        let text = format_for_injection(&items).expect("active items must render");

        assert!(text.chars().count() <= MAX_INJECTION_CHARS);
        assert!(text.ends_with("(truncated)"), "{}", text.len());
    }
}
