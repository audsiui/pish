use serde_json::Value;

use crate::tools::ToolRuntime;

/// Schema-only mirror of the runtime argument struct: the fields are read by
/// `schemars` to build the tool definition, never by this module.
#[expect(dead_code, reason = "schema-only mirror read by schemars")]
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct DelegateTaskArgs {
    /// spawn: tasks to run in parallel, each with a required non-empty goal
    /// (<=16,000 chars) and optional context (<=32,000 chars). Prefer this over
    /// `goal` when you have more than one independent piece of work. A batch
    /// must fit the available child slots and the per-call/concurrency caps
    /// (each clamped 1-32); larger batches are rejected.
    #[serde(default)]
    pub tasks: Vec<DelegationTaskArgs>,
    /// spawn single-task shorthand for `tasks[0].goal` when `tasks` is empty;
    /// non-empty, <=16,000 chars.
    #[serde(default)]
    pub goal: Option<String>,
    /// spawn: optional context for the `goal` shorthand, <=32,000 chars.
    #[serde(default)]
    pub context: Option<String>,
    /// spawn (default; needs `tasks` or `goal`), list (live children of this
    /// session; no other fields), result (needs exactly one of `delegation_id`
    /// or `subagent_id`; own session's children only), steer (needs
    /// `subagent_id` and a non-empty `message`), or stop (needs `subagent_id`).
    #[serde(default)]
    pub action: Option<String>,
    /// Child id from the spawn response, list or result notice. Required for
    /// steer/stop; use alone for result. Must belong to the current session.
    #[serde(default)]
    pub subagent_id: Option<String>,
    /// Batch id from the spawn response or a result notice for action=result;
    /// mutually exclusive with `subagent_id`; must belong to the current session.
    #[serde(default)]
    pub delegation_id: Option<String>,
    /// steer only: non-empty correction text to queue for the running child.
    #[serde(default)]
    pub message: Option<String>,
}

/// Schema-only mirror of one delegated task; its fields are read by `schemars`,
/// never by this module.
#[expect(dead_code, reason = "schema-only mirror read by schemars")]
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct DelegationTaskArgs {
    /// What the child must accomplish, stated as a complete, self-contained
    /// brief: paths, errors, commands and constraints it cannot infer. Required,
    /// non-empty, <=16,000 chars.
    pub goal: String,
    /// Background the child needs but that is not part of the goal (<=32,000
    /// chars).
    #[serde(default)]
    pub context: Option<String>,
}

pub(crate) async fn delegate_task(runtime: &ToolRuntime, args: Value) -> String {
    crate::subagent::dispatch::delegate(runtime, args).await
}
