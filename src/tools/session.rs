use anyhow::{Result, bail};
use serde_json::{Value, json};

use super::{ToolRuntime, parse_args, result_json};
use crate::store::Store;

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SessionSearchArgs {
    /// Search query (FTS5). Omit to browse recent sessions or read one session.
    #[serde(default)]
    pub query: Option<String>,
    /// Read this session's recent messages, or restrict the query to it.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Scroll the conversation around this message id (a search hit).
    #[serde(default)]
    pub around_message_id: Option<String>,
    /// Read messages older than this sequence number in `session_id`.
    #[serde(default)]
    pub before_seq: Option<i64>,
    /// Messages kept on each side of `around_message_id` (default 5, max 20).
    #[serde(default)]
    pub window: Option<usize>,
    /// Max results/messages (default 20, max 100).
    #[serde(default)]
    pub limit: Option<usize>,
}

pub async fn session_search(runtime: &ToolRuntime, args: Value) -> String {
    result_json(session_search_inner(&runtime.store, args).await)
}

async fn session_search_inner(store: &Store, args: Value) -> Result<Value> {
    let args: SessionSearchArgs = parse_args(args).map_err(anyhow::Error::msg)?;
    let limit = args.limit.unwrap_or(20).clamp(1, 100);
    let window = args.window.unwrap_or(5).clamp(1, 20);

    if let (Some(session_id), Some(anchor)) = (
        args.session_id.as_deref(),
        args.around_message_id.as_deref(),
    ) {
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
            "messages": messages.iter().map(message_json).collect::<Vec<_>>(),
        }));
    }

    match (args.query, args.session_id) {
        (Some(query), session_id) => {
            let rows = store.search_messages(&query, limit as i64).await?;
            let mut results = rows
                .into_iter()
                .filter(|row| match &session_id {
                    Some(session_id) => &row.session_id == session_id,
                    None => true,
                })
                .collect::<Vec<_>>();
            results.truncate(limit);
            let results = results
                .iter()
                .map(|row| {
                    let (content, content_truncated) = truncate_content(&row.content, 4000);
                    json!({
                        "session_id": row.session_id,
                        "title": row.title,
                        "message_id": row.message_id,
                        "role": row.role,
                        "content": content,
                        "content_truncated": content_truncated,
                        "snippet": row.snippet,
                        "seq": row.seq,
                        "created_at": row.created_at,
                    })
                })
                .collect::<Vec<_>>();
            Ok(json!({
                "mode": "search",
                "results": results,
                "hint": "用 session_search 传 session_id + around_message_id 读取命中消息的上下文",
            }))
        }
        (None, Some(session_id)) => {
            if store.get_session(&session_id).await?.is_none() {
                bail!("会话不存在: {session_id}");
            }
            if let Some(before_seq) = args.before_seq {
                let messages = store
                    .load_messages_before(&session_id, before_seq, limit)
                    .await?;
                return Ok(json!({
                    "mode": "before",
                    "session_id": session_id,
                    "before_seq": before_seq,
                    "messages": messages.iter().map(message_json).collect::<Vec<_>>(),
                }));
            }
            let messages = store.load_messages(&session_id).await?;
            let start = messages.len().saturating_sub(limit);
            let has_more = start > 0;
            let rows = messages[start..]
                .iter()
                .map(message_json)
                .collect::<Vec<_>>();
            Ok(json!({
                "mode": "recent",
                "session_id": session_id,
                "messages": rows,
                "oldest_seq": messages.get(start).map(|message| message.seq),
                "has_more": has_more,
            }))
        }
        (None, None) => {
            let sessions = store
                .list_sessions(limit as i64, false)
                .await?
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

fn message_json(message: &crate::store::MessageRow) -> Value {
    let (content, content_truncated) = truncate_content(&message.content, 4000);
    json!({
        "id": message.id,
        "seq": message.seq,
        "role": message.role,
        "content": content,
        "content_truncated": content_truncated,
        "tool_calls": message.tool_calls,
        "tool_call_id": message.tool_call_id,
        "name": message.name,
        "tool_status": message.tool_status,
        "created_at": message.created_at,
    })
}

fn truncate_content(text: &str, limit: usize) -> (String, bool) {
    if text.chars().count() <= limit {
        return (text.to_string(), false);
    }
    (text.chars().take(limit).collect::<String>(), true)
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
}
