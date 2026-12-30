use super::tests::test_paths;
use super::*;

#[tokio::test]
async fn paraphrased_query_recovers_through_any_term_retry() {
    let dir = std::env::temp_dir().join(format!("pish-search-any-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    store
        .create_session("s1", "standup", "mock", "system")
        .await
        .unwrap();
    store
        .insert_message(
            "m1",
            "s1",
            NewMessage {
                role: "user",
                content: "Sarah prefers the standup meeting scheduled early on Thursday mornings",
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
        )
        .await
        .unwrap();

    let exact = store
        .search_messages("standup Thursday", 10, SearchOptions::default())
        .await
        .unwrap();
    assert_eq!(exact.len(), 1);

    let paraphrase = store
        .search_messages(
            "when does Sarah like her standup scheduled",
            10,
            SearchOptions::default(),
        )
        .await
        .unwrap();
    assert!(
        paraphrase.iter().any(|hit| hit.message_id == "m1"),
        "a paraphrased query must relax to any term: {paraphrase:?}"
    );

    let explicit = store
        .search_messages("standup NOT Thursday", 10, SearchOptions::default())
        .await
        .unwrap();
    assert!(
        explicit.is_empty(),
        "explicit NOT must not be relaxed into an OR: {explicit:?}"
    );

    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn scoped_search_applies_before_the_limit() {
    let dir = std::env::temp_dir().join(format!("pish-search-scope-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    store
        .create_session("s1", "target", "mock", "system")
        .await
        .unwrap();
    store
        .create_session("s2", "noise", "mock", "system")
        .await
        .unwrap();
    store
        .insert_message(
            "m1",
            "s1",
            NewMessage {
                role: "user",
                content: "scoped-token",
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
        )
        .await
        .unwrap();
    for index in 0..3 {
        store
            .insert_message(
                &format!("n{index}"),
                "s2",
                NewMessage {
                    role: "user",
                    content: "scoped-token scoped-token scoped-token scoped-token",
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                },
            )
            .await
            .unwrap();
    }

    let hits = store
        .search_messages(
            "scoped-token",
            1,
            SearchOptions {
                session_id: Some("s1"),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].message_id, "m1");

    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn sort_newest_and_oldest_follow_created_at() {
    let dir = std::env::temp_dir().join(format!("pish-search-sort-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    for session in ["s1", "s2"] {
        store
            .create_session(session, session, "mock", "system")
            .await
            .unwrap();
    }
    for (message, session) in [("m1", "s1"), ("m2", "s2")] {
        store
            .insert_message(
                message,
                session,
                NewMessage {
                    role: "user",
                    content: "sortable-token",
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                },
            )
            .await
            .unwrap();
    }
    sqlx::query("UPDATE messages SET created_at = '2026-01-01T00:00:00Z' WHERE id = 'm1'")
        .execute(&store.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE messages SET created_at = '2026-02-01T00:00:00Z' WHERE id = 'm2'")
        .execute(&store.pool)
        .await
        .unwrap();

    let newest = store
        .search_messages(
            "sortable-token",
            10,
            SearchOptions {
                sort: SearchSort::Newest,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        newest
            .iter()
            .map(|hit| hit.message_id.as_str())
            .collect::<Vec<_>>(),
        vec!["m2", "m1"]
    );

    let oldest = store
        .search_messages(
            "sortable-token",
            10,
            SearchOptions {
                sort: SearchSort::Oldest,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        oldest
            .iter()
            .map(|hit| hit.message_id.as_str())
            .collect::<Vec<_>>(),
        vec!["m1", "m2"]
    );

    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn punctuation_queries_reach_the_word_index() {
    let dir = std::env::temp_dir().join(format!("pish-search-punct-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    store
        .create_session("s1", "punct", "mock", "system")
        .await
        .unwrap();
    for (id, content) in [("m1", "Rust is good"), ("m2", "v1.2 shipped")] {
        store
            .insert_message(
                id,
                "s1",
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

    // Trailing punctuation must not send the query through the LIKE scan.
    let rust = store
        .search_messages("Rust.", 10, SearchOptions::default())
        .await
        .unwrap();
    assert_eq!(rust.len(), 1, "{rust:?}");
    assert_eq!(rust[0].message_id, "m1");

    let version = store
        .search_messages("v1.2.", 10, SearchOptions::default())
        .await
        .unwrap();
    assert_eq!(version.len(), 1, "{version:?}");
    assert_eq!(version[0].message_id, "m2");

    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn ascii_offset_past_the_exact_page_stays_empty() {
    let dir =
        std::env::temp_dir().join(format!("pish-search-ascii-offset-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    store
        .create_session("s1", "ascii", "mock", "system")
        .await
        .unwrap();
    for (id, content) in [("m1", "alpha beta"), ("m2", "alpha gamma")] {
        store
            .insert_message(
                id,
                "s1",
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

    // Only m1 matches both terms through the exact FTS route.
    let first = store
        .search_messages("alpha beta", 10, SearchOptions::default())
        .await
        .unwrap();
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0].message_id, "m1");

    // The exact route is exhausted. Relaxing to any-term OR at the same offset
    // would surface m2, which the first page never showed.
    let page = store
        .search_messages(
            "alpha beta",
            10,
            SearchOptions {
                offset: 1,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(page.is_empty(), "{page:?}");

    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn cjk_offset_past_the_trigram_page_stays_empty() {
    let dir = std::env::temp_dir().join(format!("pish-search-cjk-offset-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    store
        .create_session("s1", "cjk", "mock", "system")
        .await
        .unwrap();
    // The trigram index excludes tool rows; the LIKE scan does not.
    for (id, role, name) in [("m1", "user", None), ("m2", "tool", Some("shell"))] {
        store
            .insert_message(
                id,
                "s1",
                NewMessage {
                    role,
                    content: "出去散步",
                    tool_calls: None,
                    tool_call_id: None,
                    name,
                },
            )
            .await
            .unwrap();
    }

    let first = store
        .search_messages("出去散步", 10, SearchOptions::default())
        .await
        .unwrap();
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0].message_id, "m1");

    // The page is exhausted on the trigram route; falling back to LIKE
    // here would change ordering and re-surface rows already returned.
    let page = store
        .search_messages(
            "出去散步",
            10,
            SearchOptions {
                offset: 1,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(page.is_empty(), "{page:?}");

    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn like_route_applies_scope_sort_and_offset() {
    let dir = std::env::temp_dir().join(format!("pish-search-like-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    for session in ["s1", "s2"] {
        store
            .create_session(session, session, "mock", "system")
            .await
            .unwrap();
    }
    for (id, session, content) in [
        ("m1", "s1", "今天天气"),
        ("m2", "s1", "天气很好"),
        ("n1", "s2", "天气"),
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
    for (id, created_at) in [
        ("m1", "2026-01-01T00:00:00Z"),
        ("m2", "2026-02-01T00:00:00Z"),
        ("n1", "2026-03-01T00:00:00Z"),
    ] {
        sqlx::query("UPDATE messages SET created_at = ? WHERE id = ?")
            .bind(created_at)
            .bind(id)
            .execute(&store.pool)
            .await
            .unwrap();
    }

    // Two CJK characters: the trigram route is ineligible, so this pins
    // search_like's bind order (scope, Oldest, offset).
    let page = store
        .search_messages(
            "天气",
            1,
            SearchOptions {
                session_id: Some("s1"),
                channel: None,
                sort: SearchSort::Oldest,
                offset: 1,
            },
        )
        .await
        .unwrap();
    assert_eq!(page.len(), 1, "{page:?}");
    assert_eq!(page[0].message_id, "m2");
    assert_eq!(page[0].session_id, "s1");

    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn search_neighbors_come_from_the_same_session() {
    let dir = std::env::temp_dir().join(format!("pish-search-near-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    for session in ["s1", "s2"] {
        store
            .create_session(session, session, "mock", "system")
            .await
            .unwrap();
    }
    let tool_calls = format!("[{{\"arguments\":\"{}\"}}]", "x".repeat(300));
    let long_content = format!("after-tool {}", "y".repeat(1300));
    for (id, role, content, calls, name) in [
        ("m1", "user", "before", None, None),
        ("m2", "user", "hit", None, None),
        ("m3", "assistant", "", Some(tool_calls.as_str()), None),
        ("m4", "tool", long_content.as_str(), None, Some("shell")),
    ] {
        store
            .insert_message(
                id,
                "s1",
                NewMessage {
                    role,
                    content,
                    tool_calls: calls,
                    tool_call_id: None,
                    name,
                },
            )
            .await
            .unwrap();
    }
    // Same seq positions in another session: a missing session filter would
    // pick these rows instead of s1's neighbours.
    for (id, content) in [
        ("n1", "noise-before"),
        ("n2", "noise"),
        ("n3", "noise-after"),
    ] {
        store
            .insert_message(
                id,
                "s2",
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
    for (id, seq) in [("n1", 10), ("n2", 11), ("n3", 12)] {
        sqlx::query("UPDATE messages SET seq = ? WHERE id = ?")
            .bind(seq)
            .bind(id)
            .execute(&store.pool)
            .await
            .unwrap();
    }

    let neighbors = store
        .load_search_neighbors(&["m2".to_string(), "m3".to_string(), "m4".to_string()])
        .await
        .unwrap();
    let hit = neighbors.get("m2").unwrap();
    assert_eq!(hit.before.as_ref().unwrap().id, "m1");
    assert_eq!(hit.before.as_ref().unwrap().content, "before");
    let after = hit.after.as_ref().unwrap();
    assert_eq!(after.id, "m3");
    assert_eq!(after.role, "assistant");
    assert_eq!(after.content, "");
    assert!(after.tool_calls_truncated);
    assert_eq!(after.tool_calls.as_deref().unwrap().len(), 200);

    let tool = neighbors.get("m3").unwrap().after.as_ref().unwrap();
    assert_eq!(tool.id, "m4");
    assert_eq!(tool.name.as_deref(), Some("shell"));
    assert!(tool.content_truncated);
    assert_eq!(tool.content.len(), 1200);

    // m4 is s1's last message; without the session filter s2's n1 (seq 10)
    // would be its after-neighbour.
    let last = neighbors.get("m4").unwrap();
    assert_eq!(last.before.as_ref().unwrap().id, "m3");
    assert!(last.after.is_none());

    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}
