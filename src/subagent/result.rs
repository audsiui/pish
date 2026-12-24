use crate::paths::PishPaths;
use crate::session::Session;

use super::SubagentResult;

/// Cap each child summary by both the configured static limit and the parent
/// conversation's remaining headroom, and cap the auxiliary detail fields
/// (`error` and `missed_steer`) by a fixed limit.
///
/// A cap that would drop text spills the full summary to disk first: the parent
/// can read the omitted middle with one `read_file`, so truncation costs a tool
/// call instead of losing output.
pub(crate) fn apply_summary_budget(
    results: &mut [SubagentResult],
    parent: &Session,
    paths: &PishPaths,
    context_window: u64,
    max_output_tokens: Option<u32>,
    static_cap: usize,
) {
    apply_summary_budget_shared(
        results,
        parent,
        paths,
        context_window,
        max_output_tokens,
        static_cap,
        results.len(),
    );
}

/// Same budget as `apply_summary_budget`, but the headroom is divided by the
/// whole batch size even when only one incremental notice is formatted now.
/// Every child result therefore keeps the share it would have had in a merged
/// batch notice instead of each early arrival taking the full context budget.
pub(crate) fn apply_summary_budget_shared(
    results: &mut [SubagentResult],
    parent: &Session,
    paths: &PishPaths,
    context_window: u64,
    max_output_tokens: Option<u32>,
    static_cap: usize,
    batch_results: usize,
) {
    let used = (crate::compress::estimate_tokens_rough(&parent.system_prompt())
        .saturating_add(parent.estimated_tokens())) as u64;
    let reserve = max_output_tokens.unwrap_or(0) as u64;
    let headroom = context_window.saturating_sub(used).saturating_sub(reserve);
    // Four characters per token, half the headroom, split across the batch.
    let per_result = (headroom as usize * 4 / 2 / batch_results.max(1)).max(2_000);
    apply_result_cap(results, paths, static_cap.min(per_result));
}

/// Apply the configured static summary cap when the parent session cannot
/// provide a headroom budget (startup-recovery fallback).
pub(crate) fn apply_static_summary_budget(
    results: &mut [SubagentResult],
    paths: &PishPaths,
    static_cap: usize,
) {
    apply_result_cap(results, paths, static_cap);
}

const MAX_DETAIL_CHARS: usize = 4_000;

fn apply_result_cap(results: &mut [SubagentResult], paths: &PishPaths, cap: usize) {
    for result in results.iter_mut() {
        let subagent_id = result.subagent_id.clone();
        apply_detail_cap(
            &mut result.error,
            &mut result.error_full_path,
            paths,
            &subagent_id,
            "error",
        );
        apply_detail_cap(
            &mut result.missed_steer,
            &mut result.missed_steer_full_path,
            paths,
            &subagent_id,
            "missed-steer",
        );
        let Some(summary) = result.summary.clone() else {
            continue;
        };
        if summary.chars().count() <= cap {
            continue;
        }
        result.summary = Some(truncate_summary(&summary, result, paths, cap));
        result.summary_truncated = true;
    }
}

fn apply_detail_cap(
    field: &mut Option<String>,
    full_path: &mut Option<String>,
    paths: &PishPaths,
    subagent_id: &str,
    kind: &str,
) {
    let Some(text) = field.as_deref() else {
        return;
    };
    let total = text.chars().count();
    if total <= MAX_DETAIL_CHARS {
        return;
    }
    let dir = paths.home.join("cache").join("delegation");
    let target = dir.join(format!("subagent-{subagent_id}-{kind}.txt"));
    if std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(&target, text))
        .is_ok()
    {
        let path = target.display().to_string();
        *full_path = Some(path.clone());
        let head: String = text.chars().take(MAX_DETAIL_CHARS).collect();
        *field = Some(format!(
            "{head}... [truncated {} chars]\nFull output saved to: {path} (use read_file/search_files/terminal to read it)",
            total - MAX_DETAIL_CHARS
        ));
    } else {
        log::warn!("写入子代理详情完整输出失败: {kind} {subagent_id}");
        *field = Some(cap_text(text, MAX_DETAIL_CHARS));
    }
}

/// Truncate to `max_chars`, appending a marker with the omitted character count.
pub(crate) fn cap_text(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_string();
    }
    let head = text.chars().take(max_chars).collect::<String>();
    format!("{head}... [truncated {} chars]", total - max_chars)
}

/// Head+tail truncation with the full text stored under `cache/delegation/`.
fn truncate_summary(
    summary: &str,
    result: &mut SubagentResult,
    paths: &PishPaths,
    cap: usize,
) -> String {
    let dir = paths.home.join("cache").join("delegation");
    let target = dir.join(format!("subagent-summary-{}.txt", result.subagent_id));
    let stored = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&target, summary));
    let head_end = head_end(summary, cap);
    let footer = match stored {
        Ok(()) => {
            let path = target.display().to_string();
            let newlines = summary[..head_end].matches('\n').count();
            let offset = if head_end > 0 && summary.as_bytes().get(head_end) == Some(&b'\n') {
                newlines + 2
            } else {
                newlines + 1
            };
            result.summary_full_path = Some(path.clone());
            format!(
                "──────── [SUMMARY TRUNCATED] ────────\nFull subagent output saved to: {path}\nTo read the omitted middle: read_file path=\"{path}\" offset={offset} limit=200\n─────────────────────────────────────"
            )
        }
        Err(err) => {
            log::warn!("写入子代理完整输出失败: {err:#}");
            result.summary_full_path = None;
            "──────── [SUMMARY TRUNCATED] ────────\nFull output could not be stored to disk; the head+tail above is all that was preserved.\n─────────────────────────────────────".to_string()
        }
    };
    let head = &summary[..head_end];
    let tail = &summary[tail_start(summary, cap)..];
    format!(
        "{}\n\n[... middle omitted ...]\n\n{}\n\n{footer}",
        head.trim_end(),
        tail.trim_start()
    )
}

/// Byte index of the last newline inside the head budget, else the budget end.
fn head_end(summary: &str, cap: usize) -> usize {
    let budget = cap * 75 / 100;
    let mut end = summary.len();
    for (count, (index, _)) in summary.char_indices().enumerate() {
        if count == budget {
            end = index;
            break;
        }
    }
    summary[..end]
        .rfind('\n')
        .filter(|position| *position > 0)
        .unwrap_or(end)
}

/// Byte index just past the first newline in the tail budget.
fn tail_start(summary: &str, cap: usize) -> usize {
    let want = cap * 25 / 100;
    let skip = summary.chars().count().saturating_sub(want);
    let mut index = summary.len();
    for (count, (byte, _)) in summary.char_indices().enumerate() {
        if count == skip {
            index = byte;
            break;
        }
    }
    match summary[index..].find('\n') {
        Some(position) => index + position + 1,
        None => index,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(summary: &str) -> SubagentResult {
        SubagentResult {
            task_index: 0,
            subagent_id: "sa-0-test".to_string(),
            session_id: "child".to_string(),
            status: "completed".to_string(),
            exit_reason: "completed".to_string(),
            truncated: false,
            summary: Some(summary.to_string()),
            error: None,
            api_calls: 1,
            duration_seconds: 1.0,
            model: "m".to_string(),
            tokens: Default::default(),
            cost_usd: 0.0,
            summary_truncated: false,
            summary_full_path: None,
            error_full_path: None,
            missed_steer: None,
            missed_steer_full_path: None,
        }
    }

    fn test_paths() -> (PishPaths, std::path::PathBuf) {
        let root =
            std::env::temp_dir().join(format!("pish-subagent-result-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let paths = PishPaths {
            home: root.clone(),
            config: root.join("config.json"),
            db: root.join("state.db"),
            lock: root.join("pish.lock"),
            socket: root.join("pish.sock"),
            logs: root.join("logs"),
            memories: root.join("memories"),
            skills: root.join("skills"),
            attachments: root.join("attachments"),
        };
        (paths, root)
    }

    #[test]
    fn truncation_keeps_head_and_tail_and_spills_the_rest() {
        let (paths, root) = test_paths();
        let full = "line\n".repeat(20_000);
        let mut one = result(&full);
        let text = truncate_summary(&full, &mut one, &paths, 4_000);
        let path = one.summary_full_path.clone().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), full);
        assert!(text.contains("[... middle omitted ...]"));
        assert!(text.contains("read_file"));
        assert!(text.contains("offset="));
        assert!(text.contains("SUMMARY TRUNCATED"));
        assert!(text.len() < full.len());
        // Head and tail survive: the first and last lines are both present.
        assert!(text.starts_with("line"));
        assert!(text.ends_with("─────"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn single_line_summary_offsets_to_line_one() {
        let (paths, root) = test_paths();
        let full = "x".repeat(10_000);
        let mut one = result(&full);
        let text = truncate_summary(&full, &mut one, &paths, 2_000);
        let path = one.summary_full_path.clone().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), full);
        assert_eq!(full.lines().count(), 1);
        assert!(text.contains("offset=1 limit=200"), "{text}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn short_summaries_are_left_alone() {
        let (paths, root) = test_paths();
        let mut results = [result("short")];
        let cap = 2_000;
        // Static cap alone decides: a zero-width window still reserves 2000.
        apply_summary_budget_to_one(&mut results[0], &paths, cap);
        assert_eq!(results[0].summary.as_deref(), Some("short"));
        assert!(!results[0].summary_truncated);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn static_budget_caps_summary_and_detail_fields() {
        let (paths, root) = test_paths();
        let mut results = [result(&"line\n".repeat(10_000))];
        results[0].error = Some("error line\n".repeat(10_000));
        results[0].missed_steer = Some("steer line\n".repeat(10_000));
        apply_static_summary_budget(&mut results, &paths, 2_000);
        assert!(results[0].summary_truncated);
        assert!(
            results[0]
                .summary
                .as_deref()
                .unwrap()
                .contains("[... middle omitted ...]")
        );
        let error = results[0].error.as_deref().unwrap();
        assert!(error.contains("[truncated"), "{error}");
        assert!(error.contains("read_file"), "{error}");
        let error_path = results[0]
            .error_full_path
            .clone()
            .expect("error spill path");
        assert_eq!(
            std::fs::read_to_string(&error_path).unwrap(),
            "error line\n".repeat(10_000)
        );
        let steer = results[0].missed_steer.as_deref().unwrap();
        assert!(steer.contains("[truncated"), "{steer}");
        let steer_path = results[0]
            .missed_steer_full_path
            .clone()
            .expect("steer spill path");
        assert_eq!(
            std::fs::read_to_string(&steer_path).unwrap(),
            "steer line\n".repeat(10_000)
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The per-result branch of `apply_summary_budget` without a `Session`.
    fn apply_summary_budget_to_one(result: &mut SubagentResult, paths: &PishPaths, cap: usize) {
        let Some(summary) = result.summary.clone() else {
            return;
        };
        if summary.chars().count() <= cap {
            return;
        }
        result.summary = Some(truncate_summary(&summary, result, paths, cap));
        result.summary_truncated = true;
    }
}
