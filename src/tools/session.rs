use anyhow::{Result, bail};
use serde_json::{Value, json};

use super::{ToolRuntime, parse_args, result_json, tool_error, tool_ok};
use crate::store::{SearchOptions, SearchSort, SessionListScope, Store};

const DEFAULT_MESSAGE_CHARS: usize = 4_000;
const MAX_MESSAGE_CHARS: usize = 20_000;

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SessionSearchArgs {
    /// Optional search query: plain terms (implicit AND), "quoted phrases",
    /// AND/OR/NOT, prefix*. Multi-term plain queries retry as any-term when the
    /// AND search has no hits. Omit to list sessions or read one session.
    #[serde(default)]
    pub query: Option<String>,
    /// Session id: restricts a search, or selects the session to read when query
    /// is omitted. Search/list exclude cron and subagent sessions;
    /// Telegram/WebUI turns only see sessions in the same channel; single-session
    /// reads reject cron sessions and channel mismatches.
    #[serde(default)]
    pub session_id: Option<String>,
    /// With session_id and no query: read exactly this message (for example a
    /// search hit) instead of a window or list.
    #[serde(default)]
    pub message_id: Option<String>,
    /// With session_id and no query: return messages around this message id (for
    /// example a search hit).
    #[serde(default)]
    pub around_message_id: Option<String>,
    /// With session_id and no query: return messages with seq older than this
    /// value.
    #[serde(default)]
    pub before_seq: Option<i64>,
    /// Messages on each side of `around_message_id` (default 5, clamped 1-20).
    #[serde(default)]
    pub window: Option<usize>,
    /// Search only: hit order, `relevance` (default), `newest`, or `oldest`
    /// (case-insensitive).
    #[serde(default)]
    pub sort: Option<String>,
    /// Search only: hits to skip before applying `limit` (default 0, capped at
    /// 1000).
    #[serde(default)]
    pub offset: Option<usize>,
    /// Max search results/messages/sessions (default 20, clamped 1-100).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Message content: character offset to start reading from (default 0).
    /// Applies to message/session reads; use with message_id to read a long
    /// message page by page.
    #[serde(default)]
    pub content_offset: Option<usize>,
    /// Message content: max characters to return (default 4000, clamped
    /// 1-20000).
    #[serde(default)]
    pub content_limit: Option<usize>,
    /// Message tool_calls JSON: character offset to start reading from
    /// (default 0).
    #[serde(default)]
    pub tool_calls_offset: Option<usize>,
    /// Message tool_calls JSON: max characters to return (default 4000, clamped
    /// 1-20000).
    #[serde(default)]
    pub tool_calls_limit: Option<usize>,
}

#[derive(Debug, Clone, Copy)]
struct PageConfig {
    content_offset: usize,
    content_limit: usize,
    tool_calls_offset: usize,
    tool_calls_limit: usize,
}

impl PageConfig {
    fn from_args(args: &SessionSearchArgs) -> Self {
        Self {
            content_offset: args.content_offset.unwrap_or(0),
            content_limit: args
                .content_limit
                .unwrap_or(DEFAULT_MESSAGE_CHARS)
                .clamp(1, MAX_MESSAGE_CHARS),
            tool_calls_offset: args.tool_calls_offset.unwrap_or(0),
            tool_calls_limit: args
                .tool_calls_limit
                .unwrap_or(DEFAULT_MESSAGE_CHARS)
                .clamp(1, MAX_MESSAGE_CHARS),
        }
    }
}

struct TextPage {
    content: String,
    total_chars: usize,
    offset: usize,
    returned_chars: usize,
    truncated: bool,
    next_offset: Option<usize>,
}

fn page_text(text: &str, offset: usize, limit: usize) -> TextPage {
    let total_chars = text.chars().count();
    let offset = offset.min(total_chars);
    let take = limit.min(total_chars.saturating_sub(offset));
    let content = text.chars().skip(offset).take(take).collect::<String>();
    let truncated = offset + take < total_chars;
    let next_offset = truncated.then_some(offset + take);
    TextPage {
        content,
        total_chars,
        offset,
        returned_chars: take,
        truncated,
        next_offset,
    }
}

pub async fn session_search(runtime: &ToolRuntime, args: Value) -> String {
    let channel = runtime.session.info().channel;
    let restrict = matches!(channel.as_str(), "telegram" | "webui").then_some(channel);
    result_json(session_search_inner_with_channel(&runtime.store, restrict.as_deref(), args).await)
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SessionDeleteArgs {
    /// Exact session id to delete; find it with session_search. Must belong to
    /// the current channel; cron and subagent sessions cannot be deleted.
    pub session_id: String,
}

pub async fn session_delete(runtime: &ToolRuntime, args: Value) -> String {
    let args: SessionDeleteArgs = match parse_args(args) {
        Ok(args) => args,
        Err(err) => return tool_error(err),
    };
    let session_id = args.session_id.trim();
    if session_id.is_empty() {
        return tool_error("session_id 不能为空");
    }
    if runtime.session.is_subagent() {
        return tool_error("子代理不能删除会话");
    }
    if runtime.session.cron() {
        return tool_error("定时任务会话不能删除会话");
    }
    let caller = runtime.session.info();
    let caller_channel = if caller.channel.is_empty() {
        runtime
            .origin
            .as_ref()
            .map(|origin| origin.kind().as_str().to_string())
            .unwrap_or_else(|| "local".to_string())
    } else {
        caller.channel
    };
    let Some(target) = runtime.store.get_session(session_id).await.ok().flatten() else {
        return tool_error("会话不存在");
    };
    if target.kind == "cron" || target.kind == "subagent" || target.channel != caller_channel {
        return tool_error("会话不存在");
    }
    match runtime.state.delete_session(session_id).await {
        Ok(()) => tool_ok(json!({"deleted": true, "session_id": session_id})),
        Err(err) => tool_error(format!("删除失败: {err:#}")),
    }
}

#[cfg(test)]
async fn session_search_inner(store: &Store, args: Value) -> Result<Value> {
    session_search_inner_with_channel(store, None, args).await
}

async fn session_search_inner_with_channel(
    store: &Store,
    restrict_channel: Option<&str>,
    args: Value,
) -> Result<Value> {
    let args: SessionSearchArgs = parse_args(args).map_err(anyhow::Error::msg)?;
    let limit = args.limit.unwrap_or(20).clamp(1, 100);
    let window = args.window.unwrap_or(5).clamp(1, 20);
    let page = PageConfig::from_args(&args);

    let channel_matches = async |session_id: &str| -> Result<bool> {
        if store.session_kind(session_id).await?.as_deref() == Some("cron") {
            return Ok(false);
        }
        match restrict_channel {
            Some(channel) => {
                Ok(store.session_channel(session_id).await?.as_deref() == Some(channel))
            }
            None => Ok(true),
        }
    };

    if let Some(message_id) = args.message_id.as_deref() {
        if args.query.is_some() {
            bail!("message_id 不能与 query 同时使用");
        }
        if args.around_message_id.is_some() || args.before_seq.is_some() {
            bail!("message_id 不能与 around_message_id 或 before_seq 同时使用");
        }
        let Some(session_id) = args.session_id.as_deref() else {
            bail!("message_id 需要 session_id");
        };
        if !channel_matches(session_id).await? {
            bail!("会话不存在: {session_id}");
        }
        let Some(message) = store.load_message(session_id, message_id).await? else {
            bail!("message not found: {message_id}（会话 {session_id} 中没有这条消息）");
        };
        return Ok(json!({
            "mode": "message",
            "session_id": session_id,
            "message_id": message_id,
            "content_offset": page.content_offset,
            "content_limit": page.content_limit,
            "tool_calls_offset": page.tool_calls_offset,
            "tool_calls_limit": page.tool_calls_limit,
            "message": message_json(&message, &page),
        }));
    }

    if let (Some(session_id), Some(anchor)) = (
        args.session_id.as_deref(),
        args.around_message_id.as_deref(),
    ) {
        if !channel_matches(session_id).await? {
            bail!("会话不存在: {session_id}");
        }
        let messages = store
            .load_messages_around(session_id, anchor, window)
            .await?;
        if messages.is_empty() {
            bail!("anchor not found: {anchor}（会话 {session_id} 中没有这条消息）");
        }
        return Ok(json!({
            "mode": "scroll",
            "session_id": session_id,
            "anchor_id": anchor,
            "window": window,
            "content_offset": page.content_offset,
            "content_limit": page.content_limit,
            "tool_calls_offset": page.tool_calls_offset,
            "tool_calls_limit": page.tool_calls_limit,
            "messages": messages.iter().map(|message| message_json(message, &page)).collect::<Vec<_>>(),
        }));
    }

    match (args.query.as_deref(), args.session_id.as_deref()) {
        (Some(query), session_id) => {
            if let Some(session_id) = session_id
                && !channel_matches(session_id).await?
            {
                bail!("会话不存在: {session_id}");
            }
            let sort = parse_sort(args.sort.as_deref())?;
            let offset = args.offset.unwrap_or(0).min(1_000) as i64;
            let rows = store
                .search_messages(
                    query,
                    limit as i64,
                    SearchOptions {
                        session_id,
                        channel: restrict_channel,
                        sort,
                        offset,
                    },
                )
                .await?;
            let anchors = rows
                .iter()
                .map(|row| row.message_id.clone())
                .collect::<Vec<_>>();
            // Context is enrichment, not the search itself: a failure here must
            // not throw away hits that were already fetched.
            let neighbors = match store.load_search_neighbors(&anchors).await {
                Ok(neighbors) => neighbors,
                Err(err) => {
                    log::warn!("搜索邻居加载失败，仅返回命中: {err:#}");
                    Default::default()
                }
            };
            let results = rows
                .iter()
                .map(|row| {
                    let content = page_text(&row.content, 0, DEFAULT_MESSAGE_CHARS);
                    let total_chars = row.content_total_chars.max(0) as usize;
                    let content_truncated = total_chars > DEFAULT_MESSAGE_CHARS;
                    let content_next_offset =
                        content_truncated.then_some(DEFAULT_MESSAGE_CHARS);
                    let context = neighbors.get(&row.message_id);
                    json!({
                        "session_id": row.session_id,
                        "title": row.title,
                        "message_id": row.message_id,
                        "role": row.role,
                        "content": content.content,
                        "content_total_chars": total_chars,
                        "content_offset": content.offset,
                        "content_returned_chars": content.returned_chars,
                        "content_truncated": content_truncated,
                        "content_next_offset": content_next_offset,
                        "snippet": row.snippet,
                        "seq": row.seq,
                        "created_at": row.created_at,
                        "before": context.and_then(|context| context.before.as_ref()).map(preview_json),
                        "after": context.and_then(|context| context.after.as_ref()).map(preview_json),
                    })
                })
                .collect::<Vec<_>>();
            let hint = if results.is_empty() {
                "没有命中：可用 OR、加引号的短语或前缀* 放宽查询；也可用 session_id 浏览会话"
            } else {
                "命中自带 before/after 预览；单条内容被截断时用 session_id + message_id + content_offset=content_next_offset 继续读；要看更长窗口用 session_id + around_message_id"
            };
            Ok(json!({
                "mode": "search",
                "results": results,
                "hint": hint,
            }))
        }
        (None, Some(session_id)) => {
            if store.get_session(session_id).await?.is_none() {
                bail!("会话不存在: {session_id}");
            }
            if !channel_matches(session_id).await? {
                bail!("会话不存在: {session_id}");
            }
            if let Some(before_seq) = args.before_seq {
                let messages = store
                    .load_messages_before(session_id, before_seq, limit)
                    .await?;
                return Ok(json!({
                    "mode": "before",
                    "session_id": session_id,
                    "before_seq": before_seq,
                    "content_offset": page.content_offset,
                    "content_limit": page.content_limit,
                    "tool_calls_offset": page.tool_calls_offset,
                    "tool_calls_limit": page.tool_calls_limit,
                    "messages": messages.iter().map(|message| message_json(message, &page)).collect::<Vec<_>>(),
                }));
            }
            let mut messages = store
                .load_messages_latest(session_id, limit.saturating_add(1))
                .await?;
            let has_more = messages.len() > limit;
            if has_more {
                messages.remove(0);
            }
            let rows = messages
                .iter()
                .map(|message| message_json(message, &page))
                .collect::<Vec<_>>();
            Ok(json!({
                "mode": "recent",
                "session_id": session_id,
                "messages": rows,
                "oldest_seq": messages.first().map(|message| message.seq),
                "has_more": has_more,
                "content_offset": page.content_offset,
                "content_limit": page.content_limit,
                "tool_calls_offset": page.tool_calls_offset,
                "tool_calls_limit": page.tool_calls_limit,
            }))
        }
        (None, None) => {
            let rows = match restrict_channel {
                Some(channel) => {
                    store
                        .list_sessions_for_channel(
                            limit as i64,
                            SessionListScope::HideCron,
                            channel,
                        )
                        .await?
                }
                None => {
                    store
                        .list_sessions(limit as i64, SessionListScope::HideCron)
                        .await?
                }
            };
            let sessions = rows
                .into_iter()
                .map(|row| {
                    json!({
                        "id": row.id,
                        "title": row.title,
                        "updated_at": row.updated_at,
                    })
                })
                .collect::<Vec<_>>();
            Ok(json!({"mode": "sessions", "sessions": sessions}))
        }
    }
}

fn parse_sort(value: Option<&str>) -> Result<SearchSort> {
    let normalized = value.unwrap_or("relevance").trim().to_ascii_lowercase();
    match normalized.as_str() {
        "relevance" => Ok(SearchSort::Relevance),
        "newest" => Ok(SearchSort::Newest),
        "oldest" => Ok(SearchSort::Oldest),
        other => bail!("sort 无效: {other}（支持 relevance/newest/oldest）"),
    }
}

fn preview_json(preview: &crate::store::MessagePreview) -> Value {
    json!({
        "id": &preview.id,
        "role": &preview.role,
        "content": &preview.content,
        "content_truncated": preview.content_truncated,
        "name": &preview.name,
        "tool_calls": &preview.tool_calls,
        "tool_calls_truncated": preview.tool_calls_truncated,
    })
}

fn message_json(message: &crate::store::MessageRow, page: &PageConfig) -> Value {
    let content = page_text(&message.content, page.content_offset, page.content_limit);
    let tool_calls = message
        .tool_calls
        .as_deref()
        .map(|raw| page_text(raw, page.tool_calls_offset, page.tool_calls_limit));
    let tool_calls_truncated = tool_calls.as_ref().is_some_and(|value| value.truncated);
    let tool_calls_total = tool_calls.as_ref().map(|value| value.total_chars);
    let tool_calls_offset = tool_calls.as_ref().map(|value| value.offset);
    let tool_calls_next = tool_calls.as_ref().and_then(|value| value.next_offset);
    json!({
        "id": message.id,
        "seq": message.seq,
        "role": message.role,
        "content": content.content,
        "content_total_chars": content.total_chars,
        "content_offset": content.offset,
        "content_returned_chars": content.returned_chars,
        "content_truncated": content.truncated,
        "content_next_offset": content.next_offset,
        "tool_calls": tool_calls.as_ref().map(|value| value.content.as_str()),
        "tool_calls_total_chars": tool_calls_total,
        "tool_calls_offset": tool_calls_offset,
        "tool_calls_truncated": tool_calls_truncated,
        "tool_calls_next_offset": tool_calls_next,
        "tool_call_id": message.tool_call_id,
        "name": message.name,
        "tool_status": message.tool_status,
        "created_at": message.created_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::PishPaths;
    use crate::store::NewMessage;

    fn test_paths(dir: &std::path::Path) -> PishPaths {
        PishPaths {
            home: dir.to_path_buf(),
            config: dir.join("config.json"),
            db: dir.join("state.db"),
            lock: dir.join("pish.lock"),
            socket: dir.join("pish.sock"),
            logs: dir.join("logs"),
            memories: dir.join("memories"),
            skills: dir.join("skills"),
            attachments: dir.join("attachments"),
        }
    }

    #[tokio::test]
    async fn session_search_finds_messages_and_reads_session() {
        let dir =
            std::env::temp_dir().join(format!("pish-session-search-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&test_paths(&dir)).await.unwrap();
        store
            .create_session("s1", "历史会话", "mock", "system")
            .await
            .unwrap();
        store
            .insert_message(
                "m1",
                "s1",
                NewMessage {
                    role: "user",
                    content: "remember unique-history-token",
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                },
            )
            .await
            .unwrap();

        let hits = session_search_inner(&store, json!({"query": "unique-history-token"}))
            .await
            .unwrap();
        let results = hits["results"].as_array().unwrap();
        assert_eq!(results.len(), 1, "{hits}");
        assert_eq!(results[0]["session_id"], "s1");
        assert!(
            results[0]["snippet"]
                .as_str()
                .unwrap()
                .contains("unique-history-token")
        );

        let read = session_search_inner(&store, json!({"session_id": "s1"}))
            .await
            .unwrap();
        let messages = read["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1, "{read}");
        assert_eq!(messages[0]["seq"], 1);
        assert_eq!(messages[0]["content"], "remember unique-history-token");

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn session_search_hit_scrolls_and_pages_back() {
        let dir =
            std::env::temp_dir().join(format!("pish-session-scroll-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&test_paths(&dir)).await.unwrap();
        store
            .create_session("s1", "回读", "mock", "system")
            .await
            .unwrap();
        for index in 0..30 {
            let content = if index == 0 {
                "scroll-target-token".to_string()
            } else {
                format!("row {index}")
            };
            store
                .insert_message(
                    &format!("m{index}"),
                    "s1",
                    NewMessage {
                        role: if index % 2 == 0 { "user" } else { "assistant" },
                        content: &content,
                        tool_calls: None,
                        tool_call_id: None,
                        name: None,
                    },
                )
                .await
                .unwrap();
        }

        let hits = session_search_inner(&store, json!({"query": "scroll-target-token"}))
            .await
            .unwrap();
        let hit = &hits["results"][0];
        assert_eq!(hit["message_id"], "m0");
        assert_eq!(hit["role"], "user");
        assert_eq!(hit["content_truncated"], false);
        let message_id = hit["message_id"].as_str().unwrap().to_string();

        let scrolled = session_search_inner(
            &store,
            json!({"session_id": "s1", "around_message_id": message_id, "window": 2}),
        )
        .await
        .unwrap();
        assert_eq!(scrolled["mode"], "scroll");
        let messages = scrolled["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3);
        assert!(messages.iter().any(|message| message["id"] == "m0"));
        assert!(messages.iter().any(|message| message["id"] == "m2"));

        let recent = session_search_inner(&store, json!({"session_id": "s1", "limit": 5}))
            .await
            .unwrap();
        assert_eq!(recent["mode"], "recent");
        assert_eq!(recent["has_more"], true);
        assert_eq!(recent["oldest_seq"], 26);
        assert_eq!(recent["messages"].as_array().unwrap().len(), 5);

        let older = session_search_inner(
            &store,
            json!({"session_id": "s1", "before_seq": 26, "limit": 5}),
        )
        .await
        .unwrap();
        assert_eq!(older["mode"], "before");
        let messages = older["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 5);
        assert_eq!(messages[0]["seq"], 21);
        assert_eq!(messages[4]["seq"], 25);

        let missing = session_search_inner(
            &store,
            json!({"session_id": "s1", "around_message_id": "nope"}),
        )
        .await
        .unwrap_err();
        assert!(
            missing.to_string().contains("anchor not found"),
            "{missing}"
        );

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn search_hits_carry_neighbours_and_respect_scope() {
        let dir = std::env::temp_dir().join(format!("pish-session-ctx-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&test_paths(&dir)).await.unwrap();
        for session in ["s1", "s2"] {
            store
                .create_session(session, session, "mock", "system")
                .await
                .unwrap();
        }
        for (id, session, content) in [
            ("m1", "s1", "before"),
            ("m2", "s1", "unique-neighbour-token"),
            ("m3", "s1", "after"),
        ] {
            store
                .insert_message(
                    id,
                    session,
                    NewMessage {
                        role: "user",
                        content,
                        tool_calls: None,
                        tool_call_id: None,
                        name: None,
                    },
                )
                .await
                .unwrap();
        }
        // The noise session outranks s1's single hit, so the scope must apply
        // before the limit rather than after it.
        for index in 0..3 {
            store
                .insert_message(
                    &format!("n{index}"),
                    "s2",
                    NewMessage {
                        role: "user",
                        content: "unique-neighbour-token unique-neighbour-token unique-neighbour-token",
                        tool_calls: None,
                        tool_call_id: None,
                        name: None,
                    },
                )
                .await
                .unwrap();
        }

        let scoped = session_search_inner(
            &store,
            json!({"query": "unique-neighbour-token", "session_id": "s1", "limit": 1}),
        )
        .await
        .unwrap();
        let hit = &scoped["results"][0];
        assert_eq!(hit["message_id"], "m2", "{scoped}");
        assert_eq!(hit["before"]["id"], "m1");
        assert_eq!(hit["before"]["role"], "user");
        assert_eq!(hit["before"]["content"], "before");
        assert_eq!(hit["after"]["id"], "m3");
        assert_eq!(hit["after"]["content"], "after");

        let first = session_search_inner(
            &store,
            json!({"query": "unique-neighbour-token", "session_id": "s1", "sort": "oldest", "offset": 1}),
        )
        .await
        .unwrap();
        assert!(first["results"].as_array().unwrap().is_empty(), "{first}");

        let uppercase = session_search_inner(
            &store,
            json!({"query": "unique-neighbour-token", "session_id": "s1", "sort": "NEWEST"}),
        )
        .await
        .unwrap();
        assert_eq!(
            uppercase["results"].as_array().unwrap().len(),
            1,
            "{uppercase}"
        );

        let empty = session_search_inner(&store, json!({"query": "does-not-exist-anywhere"}))
            .await
            .unwrap();
        assert!(empty["results"].as_array().unwrap().is_empty(), "{empty}");
        assert!(empty["hint"].as_str().unwrap().contains("OR"), "{empty}");

        let invalid = session_search_inner(&store, json!({"query": "x", "sort": "bogus"}))
            .await
            .unwrap_err();
        assert!(invalid.to_string().contains("sort"), "{invalid}");

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn long_message_content_and_tool_calls_page_by_character() {
        let dir = std::env::temp_dir().join(format!("pish-session-page-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&test_paths(&dir)).await.unwrap();
        store
            .create_session("s1", "分页", "mock", "system")
            .await
            .unwrap();
        let content = format!("unique-long-token {} tail-unique", "甲".repeat(4500));
        let tool_calls = format!(
            "{{\"name\":\"write_file\",\"args\":\"{}tool-tail\"}}",
            "a".repeat(4500)
        );
        store
            .insert_message(
                "mlong",
                "s1",
                NewMessage {
                    role: "assistant",
                    content: &content,
                    tool_calls: Some(&tool_calls),
                    tool_call_id: None,
                    name: None,
                },
            )
            .await
            .unwrap();

        let hit = session_search_inner(&store, json!({"query": "unique-long-token"}))
            .await
            .unwrap();
        let row = &hit["results"][0];
        assert_eq!(row["message_id"], "mlong", "{hit}");
        assert_eq!(row["content"].as_str().unwrap().chars().count(), 4000);
        assert_eq!(row["content_truncated"], true);
        assert_eq!(row["content_next_offset"], 4000);
        assert_eq!(
            row["content_total_chars"].as_u64().unwrap() as usize,
            content.chars().count()
        );
        assert!(hit["hint"].as_str().unwrap().contains("content_offset"));

        let first =
            session_search_inner(&store, json!({"session_id": "s1", "message_id": "mlong"}))
                .await
                .unwrap();
        assert_eq!(first["mode"], "message", "{first}");
        let message = &first["message"];
        assert_eq!(message["content"].as_str().unwrap().chars().count(), 4000);
        assert_eq!(message["content_truncated"], true);
        assert_eq!(message["content_next_offset"], 4000);
        assert_eq!(message["tool_calls_truncated"], true);
        assert_eq!(message["tool_calls_offset"], 0);
        assert_eq!(message["tool_calls_next_offset"], 4000);

        let tail = session_search_inner(
            &store,
            json!({"session_id": "s1", "message_id": "mlong", "content_offset": 4000}),
        )
        .await
        .unwrap();
        let text = tail["message"]["content"].as_str().unwrap();
        assert!(text.ends_with(" tail-unique"), "{text}");
        assert_eq!(tail["message"]["content_truncated"], false);
        assert!(tail["message"]["content_next_offset"].is_null());

        let tool_tail = session_search_inner(
            &store,
            json!({"session_id": "s1", "message_id": "mlong", "tool_calls_offset": 4000}),
        )
        .await
        .unwrap();
        let raw = tool_tail["message"]["tool_calls"].as_str().unwrap();
        assert!(raw.ends_with("tool-tail\"}"), "{raw}");
        assert_eq!(tool_tail["message"]["tool_calls_truncated"], false);

        let missing_session = session_search_inner(&store, json!({"message_id": "mlong"}))
            .await
            .unwrap_err();
        assert!(missing_session.to_string().contains("session_id"));

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }
}
