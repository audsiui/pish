use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{ToolRuntime, parse_args, result_json, tool_error};
use crate::memory_bank::{self, clip_chars, single_line};
use crate::tools::skills_manage;

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct MemorySearchArgs {
    /// Search query; must be non-empty after trimming.
    pub query: String,
    /// Maximum results to return (default 5, clamped 1-20).
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct MemoryViewArgs {
    /// Entry name: 1-64 chars, starts with a lowercase letter or digit, then
    /// only lowercase letters, digits, '.', '_' or '-'.
    pub name: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct MemoryListArgs {}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct MemoryManageArgs {
    /// create | edit | patch | append | delete (case-insensitive). create needs
    /// description and content; edit needs content (description optional);
    /// patch needs old_string; append needs content; delete needs only name.
    pub action: String,
    /// Entry name: 1-64 chars, starts with a lowercase letter or digit, then
    /// only lowercase letters, digits, '.', '_' or '-'.
    pub name: String,
    /// Single-line summary, max 200 chars. Required for create; edit replaces
    /// it when non-empty and keeps the existing description when omitted/blank.
    #[serde(default)]
    pub description: Option<String>,
    /// Body content, max 20,000 chars, non-empty. Required for create, edit and
    /// append; append adds a blank line before the new text and checks the
    /// combined size.
    #[serde(default)]
    pub content: Option<String>,
    /// patch only: exact text to replace (outer whitespace is trimmed; must be
    /// non-empty and occur in the current content). Fails if missing; must be
    /// unique unless replace_all=true.
    #[serde(default)]
    pub old_string: Option<String>,
    /// patch only: replacement text; defaults to an empty string, which deletes
    /// the matched text. The resulting content must stay non-empty and <=20,000
    /// chars.
    #[serde(default)]
    pub new_string: Option<String>,
    /// patch only: replace every occurrence of old_string instead of failing
    /// when it matches more than once (default false).
    #[serde(default)]
    pub replace_all: Option<bool>,
}

pub async fn memory_search(runtime: &ToolRuntime, args: Value) -> String {
    let args: MemorySearchArgs = match parse_args(args) {
        Ok(args) => args,
        Err(err) => return tool_error(err),
    };
    let query = args.query.trim();
    if query.is_empty() {
        return tool_error("query 不能为空");
    }
    let limit = args.limit.unwrap_or(5).clamp(1, 20);
    let result = runtime
        .state
        .memory_bank
        .search(
            query,
            limit,
            &runtime.state.config.memory.embedding,
            &runtime.state.config.memory.rerank,
        )
        .await;
    result_json(result.map(|hits| {
        let results = hits
            .into_iter()
            .map(|hit| {
                json!({
                    "name": hit.name,
                    "description": hit.description,
                    "snippet": clip_chars(&single_line(&hit.content), 400),
                    "score": (hit.score * 10_000.0).round() / 10_000.0,
                    "keyword_rank": hit.keyword_rank,
                    "vector_rank": hit.vector_rank,
                    "rerank_score": hit
                        .rerank_score
                        .map(|score| (score * 10_000.0).round() / 10_000.0),
                })
            })
            .collect::<Vec<_>>();
        json!({ "results": results })
    }))
}

pub async fn memory_view(runtime: &ToolRuntime, args: Value) -> String {
    result_json(memory_view_inner(runtime, args).await)
}

async fn memory_view_inner(runtime: &ToolRuntime, args: Value) -> Result<Value> {
    let args: MemoryViewArgs = parse_args(args).map_err(anyhow::Error::msg)?;
    let entry = runtime
        .state
        .memory_bank
        .get(&args.name)
        .await?
        .with_context(|| {
            format!(
                "记忆条目不存在: {}（可用 memory_list() 查看）",
                args.name.trim()
            )
        })?;
    Ok(json!({
        "name": entry.name,
        "description": entry.description,
        "content": entry.content,
        "created_at": entry.created_at,
        "updated_at": entry.updated_at,
    }))
}

pub async fn memory_list(runtime: &ToolRuntime, args: Value) -> String {
    result_json(memory_list_inner(runtime, args).await)
}

async fn memory_list_inner(runtime: &ToolRuntime, args: Value) -> Result<Value> {
    let _args: MemoryListArgs = parse_args(args).map_err(anyhow::Error::msg)?;
    let entries = runtime
        .state
        .memory_bank
        .list()
        .await?
        .into_iter()
        .map(|entry| {
            json!({
                "name": entry.name,
                "description": entry.description,
                "bytes": entry.bytes,
                "updated_at": entry.updated_at,
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({ "entries": entries }))
}

pub async fn memory_manage(runtime: &ToolRuntime, args: Value) -> String {
    result_json(memory_manage_inner(runtime, args).await)
}

async fn memory_manage_inner(runtime: &ToolRuntime, args: Value) -> Result<Value> {
    let args: MemoryManageArgs = parse_args(args).map_err(anyhow::Error::msg)?;
    let action = args.action.trim().to_ascii_lowercase();
    if !matches!(
        action.as_str(),
        "create" | "edit" | "patch" | "append" | "delete"
    ) {
        bail!(
            "未知 action: {}（可用 create / edit / patch / append / delete）",
            args.action.trim()
        );
    }
    let name = skills_manage::validate_name(&args.name)?;
    let bank = &runtime.state.memory_bank;
    match action.as_str() {
        "create" => {
            let description = args
                .description
                .as_deref()
                .context("create 需要 description")?;
            let content = args.content.as_deref().context("create 需要 content")?;
            bank.create(&name, description, content, Some(&runtime.session.id))
                .await?;
        }
        "edit" => {
            let content = args.content.as_deref().context("edit 需要 content")?;
            bank.edit(&name, args.description.as_deref(), content)
                .await?;
        }
        "patch" => {
            let old_string = args
                .old_string
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .context("patch 需要非空的 old_string")?;
            let new_string = args.new_string.as_deref().unwrap_or("");
            bank.patch(
                &name,
                old_string,
                new_string,
                args.replace_all == Some(true),
            )
            .await?;
        }
        "append" => {
            let content = args.content.as_deref().context("append 需要 content")?;
            bank.append(&name, content).await?;
        }
        "delete" => {
            bank.delete(&name).await?;
        }
        _ => unreachable!("action was validated above"),
    }
    memory_bank::spawn_embed(bank, &runtime.state.config.memory.embedding);
    log::info!(
        "记忆库管理: 会话={} 操作={} 名称={}",
        runtime.session.id,
        action,
        name,
    );
    Ok(json!({
        "success": true,
        "action": action,
        "name": name,
    }))
}
