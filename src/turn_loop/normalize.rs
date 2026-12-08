//! Normalize one assistant turn's tool calls before they are persisted:
//! repair same-name spelling variants, drop identical duplicate calls and make
//! every `tool_call_id` unique.

use std::collections::HashSet;
use std::sync::Arc;

use heck::ToSnakeCase;
use uuid::Uuid;

use super::args;
use crate::provider::ToolCall;
use crate::store::MessageRow;
use crate::tools::ToolCatalog;
use crate::transcript::{ToolCallCache, calls_for};

/// Collect every tool-call id already stored in the session history.
pub(crate) fn taken_ids(history: &[Arc<MessageRow>], cache: &ToolCallCache) -> HashSet<String> {
    let mut ids = HashSet::new();
    for row in history {
        if row.role != "assistant" {
            continue;
        }
        let parsed = calls_for(cache, row);
        if let Ok(calls) = parsed.as_ref() {
            for call in calls {
                let id = call.id.trim();
                if !id.is_empty() {
                    ids.insert(id.to_string());
                }
            }
        }
    }
    ids
}

/// Normalize in place. `used` carries the ids of earlier turns and is extended
/// with this turn's ids, so one pass also prevents cross-turn collisions.
pub(crate) fn normalize(
    calls: &mut Vec<ToolCall>,
    catalog: &ToolCatalog,
    used: &mut HashSet<String>,
) {
    if calls.is_empty() {
        return;
    }
    repair_names(calls, catalog);
    drop_duplicates(calls);
    uniquify_ids(calls, used);
}

fn repair_names(calls: &mut [ToolCall], catalog: &ToolCatalog) {
    for call in calls {
        if catalog.contains(&call.name) {
            continue;
        }
        let Some(repaired) = repair_name(&call.name, catalog) else {
            continue;
        };
        log::info!("工具名自动修复: {} -> {}", call.name, repaired);
        call.name = repaired;
    }
}

/// Only spellings of the SAME name are repaired. A merely similar name can be
/// a different (even opposite) operation, so it is left for validation to
/// report with the available-tool list.
fn repair_name(name: &str, catalog: &ToolCatalog) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let mut candidates = vec![name.to_string(), name.to_lowercase(), name.to_snake_case()];
    let mut frontier = candidates.clone();
    for _ in 0..2 {
        let mut next = Vec::new();
        for candidate in &frontier {
            if let Some(stripped) = strip_tool_suffix(candidate) {
                next.push(stripped.to_string());
                next.push(stripped.to_snake_case());
            }
        }
        candidates.extend(next.iter().cloned());
        frontier = next;
    }
    candidates
        .into_iter()
        .find(|candidate| catalog.contains(candidate))
}

fn strip_tool_suffix(name: &str) -> Option<&str> {
    let lower = name.to_ascii_lowercase();
    for suffix in ["_tool", "-tool", "tool"] {
        if lower.ends_with(suffix) {
            let stripped = name[..name.len() - suffix.len()].trim_end_matches(['_', '-']);
            if !stripped.is_empty() {
                return Some(stripped);
            }
        }
    }
    None
}

fn drop_duplicates(calls: &mut Vec<ToolCall>) {
    if calls.len() < 2 {
        return;
    }
    let mut seen = HashSet::with_capacity(calls.len());
    calls.retain(|call| {
        let key = (
            call.name.clone(),
            args::canonical(&call.arguments).into_owned(),
        );
        if seen.insert(key) {
            true
        } else {
            log::warn!("丢弃同一轮内的重复工具调用: {}", call.name);
            false
        }
    });
}

fn uniquify_ids(calls: &mut [ToolCall], used: &mut HashSet<String>) {
    for (index, call) in calls.iter_mut().enumerate() {
        let base = if call.id.trim().is_empty() {
            format!("call-{index}-{}", Uuid::new_v4())
        } else {
            call.id.trim().to_string()
        };
        if used.insert(base.clone()) {
            call.id = base;
            continue;
        }
        let mut suffix = 2;
        loop {
            let candidate = format!("{base}_d{suffix}");
            if used.insert(candidate.clone()) {
                log::warn!(
                    "重复 tool_call_id {} 已重命名为 {} (tool={})",
                    base,
                    candidate,
                    call.name
                );
                call.id = candidate;
                break;
            }
            suffix += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ToolCall;
    use crate::tools::ToolCatalog;
    use std::collections::HashSet;
    use std::sync::Arc;

    fn call(id: &str, name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            name: name.to_string(),
            arguments: arguments.to_string(),
        }
    }

    fn catalog(names: &[&str]) -> ToolCatalog {
        ToolCatalog::test_catalog(names)
    }

    fn names(calls: &[ToolCall]) -> Vec<&str> {
        calls.iter().map(|call| call.name.as_str()).collect()
    }

    #[test]
    fn repairs_only_same_name_variants() {
        let catalog = catalog(&["read_file", "patch"]);
        let mut calls = vec![
            call("1", "ReadFile", r#"{"path":"1"}"#),
            call("2", "read-file", r#"{"path":"2"}"#),
            call("3", "read file", r#"{"path":"3"}"#),
            call("4", "Patch_tool", r#"{"path":"4"}"#),
            call("5", "search_web", r#"{"path":"5"}"#),
        ];
        normalize(&mut calls, &catalog, &mut HashSet::new());
        assert_eq!(
            names(&calls),
            vec!["read_file", "read_file", "read_file", "patch", "search_web"]
        );
    }

    #[test]
    fn repairs_before_deduplicating() {
        let catalog = catalog(&["read_file"]);
        let mut calls = vec![
            call("a", "ReadFile", r#"{"path":"x"}"#),
            call("b", "read_file", r#"{"path":"x"}"#),
        ];
        normalize(&mut calls, &catalog, &mut HashSet::new());
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "a");
        assert_eq!(calls[0].name, "read_file");
    }

    #[test]
    fn drops_duplicate_arguments_ignoring_key_order() {
        let catalog = catalog(&["read_file"]);
        let mut calls = vec![
            call("a", "read_file", r#"{"path":"x","limit":1}"#),
            call("b", "read_file", r#"{"limit":1,"path":"x"}"#),
        ];
        normalize(&mut calls, &catalog, &mut HashSet::new());
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "a");
    }

    #[test]
    fn keeps_distinct_arguments() {
        let catalog = catalog(&["read_file"]);
        let mut calls = vec![
            call("a", "read_file", r#"{"path":"x"}"#),
            call("b", "read_file", r#"{"path":"y"}"#),
        ];
        normalize(&mut calls, &catalog, &mut HashSet::new());
        assert_eq!(calls.len(), 2);
    }

    #[test]
    fn uniquifies_ids_against_the_turn_and_history() {
        let catalog = catalog(&["read_file"]);
        let mut used = HashSet::from(["dup".to_string()]);
        let mut calls = vec![
            call("dup", "read_file", r#"{"path":"x"}"#),
            call("dup", "read_file", r#"{"path":"y"}"#),
        ];
        normalize(&mut calls, &catalog, &mut used);
        assert_eq!(calls[0].id, "dup_d2");
        assert_eq!(calls[1].id, "dup_d3");
    }

    #[test]
    fn assigns_a_unique_id_to_blank_calls() {
        let catalog = catalog(&["read_file"]);
        let mut calls = vec![call("", "read_file", "{}")];
        normalize(&mut calls, &catalog, &mut HashSet::new());
        assert!(calls[0].id.starts_with("call-0-"));
        assert!(!calls[0].id.ends_with('-'));
    }

    #[test]
    fn collects_ids_from_assistant_history() {
        let row = |id: &str, role: &str, tool_calls: Option<&str>| {
            Arc::new(crate::store::MessageRow {
                id: id.to_string(),
                session_id: "s".to_string(),
                role: role.to_string(),
                content: String::new(),
                tool_calls: tool_calls.map(str::to_string),
                tool_call_id: None,
                name: None,
                seq: 0,
                created_at: String::new(),
                finish_reason: None,
                tool_status: None,
                tool_duration_ms: None,
                attachments_json: None,
                reasoning_content: None,
                reasoning_carrier: None,
                rough_text_tokens: None,
                image_count: 0,
            })
        };
        let history = vec![
            row(
                "m1",
                "assistant",
                Some(r#"[{"id":"old","name":"read_file","arguments":"{}"}]"#),
            ),
            row("m2", "tool", None),
        ];
        let ids = taken_ids(&history, &ToolCallCache::new());
        assert!(ids.contains("old"));
    }
}
