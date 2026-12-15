use serde_json::Value;

use crate::tools::ToolRuntime;

/// Schema-only mirror of the runtime argument struct: the fields are read by
/// `schemars` to build the tool definition, never by this module.
#[expect(dead_code, reason = "schema-only mirror read by schemars")]
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct DelegateTaskArgs {
    /// Tasks to run in parallel, each in its own child conversation. Prefer
    /// this over `goal` when you have more than one independent piece of work.
    #[serde(default)]
    pub tasks: Vec<DelegationTaskArgs>,
    /// Single-task shorthand for `tasks[0].goal`.
    #[serde(default)]
    pub goal: Option<String>,
    /// Single-task shorthand context for `goal`.
    #[serde(default)]
    pub context: Option<String>,
    /// spawn (default), list, result, steer or stop.
    #[serde(default)]
    pub action: Option<String>,
    /// Child id for steer/stop/result, from the spawn response or list.
    #[serde(default)]
    pub subagent_id: Option<String>,
    /// Batch id for action=result, from the spawn response or a result notice.
    #[serde(default)]
    pub delegation_id: Option<String>,
    /// Correction text for steer.
    #[serde(default)]
    pub message: Option<String>,
}

/// Schema-only mirror of one delegated task; its fields are read by `schemars`,
/// never by this module.
#[expect(dead_code, reason = "schema-only mirror read by schemars")]
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct DelegationTaskArgs {
    /// What the child must accomplish, stated as a complete, self-contained
    /// brief: paths, errors, commands and constraints it cannot infer.
    pub goal: String,
    /// Background the child needs but that is not part of the goal.
    #[serde(default)]
    pub context: Option<String>,
}

pub(crate) async fn delegate_task(runtime: &ToolRuntime, args: Value) -> String {
    crate::subagent::dispatch::delegate(runtime, args).await
}
