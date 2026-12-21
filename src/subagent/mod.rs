pub(crate) mod delivery;
pub(crate) mod dispatch;
pub(crate) mod prompt;
pub(crate) mod recovery;
pub(crate) mod registry;
pub(crate) mod result;
pub(crate) mod run;

#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};

/// Tools a child may not use. Delegation would recurse, clarify/send_file need
/// a live surface the child does not have, and memory, cron, session deletion
/// and skill management write past the child's task.
pub(crate) const BLOCKED_TOOLS: [&str; 11] = [
    "delegate_task",
    "clarify",
    "memory",
    "memory_search",
    "memory_view",
    "memory_list",
    "memory_manage",
    "cronjob_manage",
    "send_file",
    "session_delete",
    "skill_manage",
];

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct DelegationTask {
    pub goal: String,
    #[serde(default)]
    pub context: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct DelegationArgs {
    #[serde(default)]
    pub tasks: Vec<DelegationTask>,
    #[serde(default)]
    pub goal: Option<String>,
    #[serde(default)]
    pub context: Option<String>,
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub subagent_id: Option<String>,
    #[serde(default)]
    pub delegation_id: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub(crate) struct SubagentTokens {
    pub input: u64,
    pub output: u64,
    #[serde(default)]
    pub cached: u64,
}

/// What one child reports back. Persisted as `subagent_runs.result_json`, so the
/// restart recovery and `action=result` paths can read the full result; recovery
/// re-applies the summary budget before formatting the notice.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SubagentResult {
    pub task_index: usize,
    pub subagent_id: String,
    pub session_id: String,
    /// `completed`, `failed`, `interrupted`, `timeout` or `unknown`.
    pub status: String,
    pub exit_reason: String,
    pub truncated: bool,
    pub summary: Option<String>,
    pub error: Option<String>,
    pub api_calls: u32,
    pub duration_seconds: f64,
    pub model: String,
    pub tokens: SubagentTokens,
    pub cost_usd: f64,
    pub summary_truncated: bool,
    pub summary_full_path: Option<String>,
    /// Full `error` text when it exceeded the detail cap and was spilled.
    #[serde(default)]
    pub error_full_path: Option<String>,
    /// Corrections the parent queued but the finished turn never consumed.
    pub missed_steer: Option<String>,
    /// Full `missed_steer` text when it exceeded the detail cap and was spilled.
    #[serde(default)]
    pub missed_steer_full_path: Option<String>,
}
