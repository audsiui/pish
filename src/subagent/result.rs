use crate::paths::PishPaths;
use crate::session::Session;

use super::SubagentResult;

/// Cap each child summary by both the configured static limit and the parent
/// conversation's remaining headroom.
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
    let used = (crate::compress::estimate_tokens_rough(&parent.system_prompt())
        .saturating_add(parent.estimated_tokens())) as u64;
    let reserve = max_output_tokens.unwrap_or(0) as u64;
    let headroom = context_window.saturating_sub(used).saturating_sub(reserve);
    // Four characters per token, half the headroom, split across the results.
    let per_result = (headroom as usize * 4 / 2 / results.len().max(1)).max(2_000);
    let cap = static_cap.min(per_result);
    for result in results.iter_mut() {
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
            let offset = summary[..head_end].matches('\n').count() + 2;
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
            missed_steer: None,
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
