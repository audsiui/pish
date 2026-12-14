use serde_json::{Value, json};

use super::{ToolRuntime, parse_args, tool_error};
use crate::memory::{self, MemoryOperation, MemoryTarget};

/// After this many consecutive failures in one turn, stop asking the model to
/// retry: memory is best-effort and a loop burns the turn.
const MAX_FAILURES_PER_TURN: u32 = 3;

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct MemoryArgs {
    /// memory (agent notes) or user (user profile); defaults to memory.
    #[serde(default)]
    pub target: Option<String>,
    /// Atomic batch; each item is {action, content?, old_text?}.
    pub operations: Vec<MemoryOperation>,
}

pub async fn memory_tool(runtime: &ToolRuntime, args: Value) -> String {
    let args: MemoryArgs = match parse_args(args) {
        Ok(args) => args,
        Err(err) => return tool_error(err),
    };
    let target = match MemoryTarget::parse(args.target.as_deref().unwrap_or("memory")) {
        Ok(target) => target,
        Err(err) => return tool_error(format!("{err:#}")),
    };
    let count = args.operations.len();
    match memory::apply_operations(&runtime.paths, target, &args.operations) {
        Ok(text) => {
            *failures(runtime) = 0;
            let entries = if text.trim().is_empty() {
                0
            } else {
                text.split("\n§\n").count()
            };
            let added = args
                .operations
                .iter()
                .filter(|operation| operation.action == "add")
                .filter_map(|operation| operation.content.as_deref())
                .map(str::trim)
                .filter(|content| !content.is_empty())
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            // A failed overlap read must not turn a successful write into an
            // error: the warning is advisory only.
            let similar =
                memory::similar_entries(&runtime.paths, target, &added).unwrap_or_default();
            let mut result = json!({
                "success": true,
                "done": true,
                "target": target.as_str(),
                "usage": format!("{}/{}", text.chars().count(), target.char_limit()),
                "entry_count": entries,
                "message": format!("Applied {count} operation(s)."),
                "note": if similar.is_empty() {
                    "Write saved. This update is complete — do not repeat it."
                } else {
                    "Write saved, but it overlaps existing entries. If this is the same fact, patch or merge instead of adding another duplicate."
                }
            });
            if !similar.is_empty() {
                result["warning"] = json!(
                    "This add overlaps an existing memory entry. If it records the same fact, patch or merge the existing entry instead of keeping both."
                );
                result["similar_entries"] = json!(similar);
            }
            result.to_string()
        }
        Err(err) => {
            let mut guard = failures(runtime);
            *guard += 1;
            let failed = *guard;
            drop(guard);
            if failed > MAX_FAILURES_PER_TURN {
                return json!({
                    "success": false,
                    "done": true,
                    "error": format!(
                        "Memory consolidation failed {failed} times this turn. Stop retrying memory calls — leave memory unchanged for now and continue with your reply to the user. The fact can be saved in a later turn."
                    )
                })
                .to_string();
            }
            json!({
                "error": err.message,
                "kind": err.kind,
                "current_entries": err.current_entries,
                "closest_entries": err.closest_entries
            })
            .to_string()
        }
    }
}

fn failures(runtime: &ToolRuntime) -> std::sync::MutexGuard<'_, u32> {
    runtime
        .memory_failures
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
