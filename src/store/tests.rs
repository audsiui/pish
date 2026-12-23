use super::*;
use crate::paths::PishPaths;
use crate::usage::TokenUsage;
use chrono::SecondsFormat;
use chrono::Utc;
use std::time::Duration;

use std::path::Path;

#[tokio::test]
async fn load_messages_latest_returns_tail_oldest_first() {
    let dir = std::env::temp_dir().join(format!("pish-store-latest-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    store
        .create_session_with_kind_channel("s1", "Latest", "mock", "system", "user", "webui")
        .await
        .unwrap();
    for index in 1..=5 {
        store
            .insert_message(
                &format!("m{index}"),
                "s1",
                NewMessage {
                    role: "user",
                    content: &format!("message {index}"),
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                },
            )
            .await
            .unwrap();
    }
    let latest = store.load_messages_latest("s1", 3).await.unwrap();
    assert_eq!(
        latest
            .iter()
            .map(|row| row.content.as_str())
            .collect::<Vec<_>>(),
        vec!["message 3", "message 4", "message 5"]
    );
    assert_eq!(store.load_messages_latest("s1", 10).await.unwrap().len(), 5);
    assert!(
        store
            .load_messages_latest("s1", 0)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn archive_active_messages_from_soft_deletes_tail_and_restores() {
    let dir = std::env::temp_dir().join(format!("pish-store-archive-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    store
        .create_session_with_kind_channel("s1", "Archive", "mock", "system", "user", "webui")
        .await
        .unwrap();
    for index in 1..=4 {
        store
            .insert_message(
                &format!("m{index}"),
                "s1",
                NewMessage {
                    role: if index % 2 == 0 { "assistant" } else { "user" },
                    content: &format!("message {index}"),
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                },
            )
            .await
            .unwrap();
    }
    let archived = store.archive_active_messages_from("s1", 3).await.unwrap();
    assert_eq!(archived, vec!["m3".to_string(), "m4".to_string()]);
    let active = store.load_messages("s1").await.unwrap();
    assert_eq!(
        active.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        vec!["m1", "m2"]
    );
    // Archived rows stay reachable for search/audit.
    assert!(store.load_message("s1", "m3").await.unwrap().is_some());
    // New rows keep advancing past archived sequences instead of colliding.
    let inserted = store
        .insert_message(
            "m5",
            "s1",
            NewMessage {
                role: "user",
                content: "message 5",
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(inserted.seq, 5);
    store.restore_archived_messages(&archived).await.unwrap();
    let restored = store.load_messages("s1").await.unwrap();
    assert_eq!(
        restored
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        vec!["m1", "m2", "m3", "m4", "m5"]
    );
}

#[tokio::test]
async fn synthetic_view_image_rows_are_hidden_from_previews_and_visibility() {
    let dir = std::env::temp_dir().join(format!("pish-store-synthetic-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    store
        .create_session_with_kind_channel("s1", "Synthetic", "mock", "system", "user", "webui")
        .await
        .unwrap();
    store
        .insert_message_with_meta(
            "real",
            "s1",
            NewMessage {
                role: "user",
                content: "真实消息",
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
            MessageMeta::default(),
        )
        .await
        .unwrap();
    for (id, content, finish_reason) in [
        (
            "synthetic",
            "[image attached: sha256:abc]",
            Some("view_image"),
        ),
        ("legacy", "[image attached: sha256:def]", None),
    ] {
        store
            .insert_message_with_meta(
                id,
                "s1",
                NewMessage {
                    role: "user",
                    content,
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                },
                MessageMeta {
                    finish_reason: finish_reason.map(str::to_string),
                    attachments_json: Some("[]".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    assert_eq!(store.last_message_preview("s1").await.unwrap(), "真实消息");
    let summaries = store
        .list_conversation_summaries(10, 0, "webui")
        .await
        .unwrap();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].preview, "真实消息");

    store
        .create_session_with_kind_channel("s2", "Only synthetic", "mock", "system", "user", "webui")
        .await
        .unwrap();
    let synthetic = store
        .insert_message_with_meta(
            "only-synthetic",
            "s2",
            NewMessage {
                role: "user",
                content: "[image attached]",
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
            MessageMeta {
                finish_reason: Some("view_image".to_string()),
                attachments_json: Some("[]".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(
        store
            .load_history_group_starts("s2", None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !store
            .has_visible_messages_before("s2", synthetic.seq + 1)
            .await
            .unwrap()
    );
    let _ = std::fs::remove_dir_all(dir);
}

pub(super) fn test_paths(dir: &Path) -> PishPaths {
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
async fn delete_session_tree_removes_parent_and_children_atomically() {
    let dir = std::env::temp_dir().join(format!("pish-store-tree-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    store
        .create_session("parent", "Parent", "m", "system")
        .await
        .unwrap();
    store
        .create_session("child", "Child", "m", "system")
        .await
        .unwrap();
    store
        .create_subagent_delegation("delegation", "parent", None)
        .await
        .unwrap();
    store
        .create_subagent_run("subagent", "delegation", "child", 0, "goal")
        .await
        .unwrap();

    store
        .delete_session_tree("parent", &["child".to_string()])
        .await
        .unwrap();

    assert!(store.get_session("parent").await.unwrap().is_none());
    assert!(store.get_session("child").await.unwrap().is_none());
    let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM subagent_runs")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(runs, 0, "the child row cascade must remove its ledger row");
    let delegations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM subagent_delegations")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(delegations, 0);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn archived_messages_stay_searchable_but_leave_active_history() {
    let dir = std::env::temp_dir().join(format!("pish-store-archive-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = test_paths(&dir);
    let store = Store::open(&paths).await.unwrap();
    store
        .create_session("s1", "Archive", "mock", "system")
        .await
        .unwrap();
    for (index, content) in [(0, "old-searchable-token"), (1, "old-second"), (2, "tail")] {
        store
            .insert_message(
                &format!("m{index}"),
                "s1",
                NewMessage {
                    role: if index == 0 { "user" } else { "assistant" },
                    content,
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                },
            )
            .await
            .unwrap();
    }
    store
        .replace_range_with_summary("s1", 1, 3, "summary")
        .await
        .unwrap();

    let active = store.load_messages("s1").await.unwrap();
    assert!(active.iter().any(|message| message.role == "summary"));
    assert_eq!(active.len(), 2, "summary + one tail row");
    let hits = store
        .search_messages("old-searchable-token", 10, SearchOptions::default())
        .await
        .unwrap();
    assert_eq!(hits.len(), 1, "archived rows must remain in FTS");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn session_search_hits_are_readable() {
    let dir = std::env::temp_dir().join(format!("pish-store-scroll-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    store
        .create_session("s1", "Scroll", "mock", "system")
        .await
        .unwrap();
    for index in 0..150 {
        let content = if index == 0 {
            "old-searchable-token first".to_string()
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

    let hits = store
        .search_messages("old-searchable-token", 10, SearchOptions::default())
        .await
        .unwrap();
    assert_eq!(hits.len(), 1, "the oldest row must stay searchable");
    let hit = &hits[0];
    assert_eq!(hit.message_id, "m0");
    assert_eq!(hit.role, "user");
    assert!(hit.content.contains("old-searchable-token"));

    let around = store
        .load_messages_around("s1", &hit.message_id, 5)
        .await
        .unwrap();
    assert_eq!(around.len(), 6, "anchor plus five neighbours");
    assert_eq!(around[0].id, "m0");
    assert_eq!(around[5].id, "m5");
    assert!(
        store
            .load_messages_around("s1", "missing", 5)
            .await
            .unwrap()
            .is_empty()
    );

    let older = store.load_messages_before("s1", 141, 100).await.unwrap();
    assert_eq!(older.len(), 100);
    assert_eq!(older.first().unwrap().seq, 41);
    assert_eq!(older.last().unwrap().seq, 140);
    assert!(older.windows(2).all(|pair| pair[0].seq < pair[1].seq));

    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn telegram_outbox_prunes_old_rows_only() {
    let dir = std::env::temp_dir().join(format!("pish-outbox-prune-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    let delivered = store
        .enqueue_telegram_message(42, "old delivered", "final")
        .await
        .unwrap();
    let abandoned = store
        .enqueue_telegram_message(42, "old abandoned", "final")
        .await
        .unwrap();
    let pending = store
        .enqueue_telegram_message(42, "still pending", "final")
        .await
        .unwrap();
    store
        .mark_telegram_delivered(&delivered.id, Some(1))
        .await
        .unwrap();
    store
        .mark_telegram_abandoned(&abandoned.id, "boom")
        .await
        .unwrap();

    let current = Utc::now();
    let now = current.to_rfc3339_opts(SecondsFormat::Millis, true);
    assert_eq!(store.prune_telegram_outbox(&now).await.unwrap(), 0);

    let old = (current - chrono::Duration::days(40)).to_rfc3339_opts(SecondsFormat::Millis, true);
    sqlx::query("UPDATE telegram_outbox SET delivered_at = ? WHERE id = ?")
        .bind(&old)
        .bind(&delivered.id)
        .execute(&store.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE telegram_outbox SET updated_at = ? WHERE id = ?")
        .bind(&old)
        .bind(&abandoned.id)
        .execute(&store.pool)
        .await
        .unwrap();

    assert_eq!(store.prune_telegram_outbox(&now).await.unwrap(), 2);
    assert!(
        store
            .get_telegram_message(&pending.id)
            .await
            .unwrap()
            .is_some(),
        "pending rows must survive a prune"
    );

    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn replace_todos_is_atomic_and_returns_full_list() {
    let dir = std::env::temp_dir().join(format!("pish-todos-v2-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    store
        .create_session("s1", "todos", "mock", "system")
        .await
        .unwrap();

    let rows = store
        .replace_todos(
            "s1",
            &[
                NewTodo {
                    id: Some("t1"),
                    content: "设计",
                    status: "in_progress",
                    parent: None,
                },
                NewTodo {
                    id: Some("t2"),
                    content: "实现",
                    status: "pending",
                    parent: Some("t1"),
                },
            ],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, "t1");
    assert_eq!(rows[0].status, "in_progress");
    assert!(rows[0].parent.is_none());
    assert_eq!(rows[1].id, "t2");
    assert_eq!(rows[1].parent.as_deref(), Some("t1"));

    let cleared = store.replace_todos("s1", &[]).await.unwrap();
    assert!(cleared.is_empty());
    assert!(store.list_todos("s1").await.unwrap().is_empty());

    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn steer_delivery_closes_admission_atomically() {
    let dir = std::env::temp_dir().join(format!("pish-store-steer-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = test_paths(&dir);
    let store = Store::open(&paths).await.unwrap();
    store
        .create_session("s1", "Steer", "mock", "system")
        .await
        .unwrap();
    let (admission, _) = store
        .enqueue_admission(SubmitAdmission {
            id: "a1",
            session_id: "s1",
            submission_id: "sub1",
            text: "steer text",
            origin: None,
            kind: "user",
            delivery: "steer",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    let queued = store.queued_admissions("s1").await.unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].delivery, "steer");
    let recovery = store.recover_turn_runtime().await.unwrap();
    assert_eq!(recovery.queued.len(), 1);
    assert_eq!(recovery.queued[0].id, "a1");
    assert_eq!(recovery.queued[0].delivery, "steer");
    let delivered = store
        .deliver_steer_message(
            "m1",
            Some("cp1"),
            &admission.id,
            "s1",
            "turn-1",
            NewMessage {
                role: "user",
                content: "[Steering instruction]\nsteer text",
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
            MessageMeta {
                finish_reason: Some("steer".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .expect("delivery succeeds");
    assert!(delivered.0.is_some(), "checkpoint row is returned");
    assert_eq!(delivered.1.content, "[Steering instruction]\nsteer text");
    let row = store.get_admission(&admission.id).await.unwrap().unwrap();
    assert_eq!(row.status, "completed");
    assert_eq!(row.exit_reason.as_deref(), Some("steered"));
    assert_eq!(row.turn_id.as_deref(), Some("turn-1"));
    assert_eq!(row.delivery, "steer");
    let messages = store.load_messages("s1").await.unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].content, "[Steering checkpoint]");
    assert_eq!(messages[1].id, "m1");
    // A duplicate delivery cannot insert a second message once the admission
    // is already closed.
    let duplicate = store
        .deliver_steer_message(
            "m2",
            None,
            &admission.id,
            "s1",
            "turn-1",
            NewMessage {
                role: "user",
                content: "duplicate",
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
            MessageMeta::default(),
        )
        .await
        .unwrap();
    assert!(duplicate.is_none());
    assert_eq!(store.load_messages("s1").await.unwrap().len(), 2);
    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn clear_interrupted_clears_the_marker() {
    let dir = std::env::temp_dir().join(format!("pish-store-clear-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = test_paths(&dir);
    let store = Store::open(&paths).await.unwrap();
    store
        .create_session("s1", "Interrupted", "mock", "system")
        .await
        .unwrap();
    let (admission, _) = store
        .enqueue_admission(SubmitAdmission {
            id: "a1",
            session_id: "s1",
            submission_id: "sub1",
            text: "hello",
            origin: None,
            kind: "user",
            delivery: "queue",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    store
        .mark_admission_started(&admission.id, "turn-1")
        .await
        .unwrap();
    let report = store.recover_turn_runtime().await.unwrap();
    assert_eq!(report.paused_sessions, vec!["s1".to_string()]);
    let row = store.get_session("s1").await.unwrap().unwrap();
    assert!(row.interrupted_at.is_some());
    assert_eq!(row.queue_paused, 1);
    assert_eq!(store.resolve_unknown("s1").await.unwrap(), 1);
    let resolved = store.get_session("s1").await.unwrap().unwrap();
    assert_eq!(resolved.queue_paused, 0);
    assert!(
        resolved.interrupted_at.is_none(),
        "resolving the pause must clear interrupted_at"
    );
    store.clear_interrupted("s1").await.unwrap();
    assert!(
        store
            .get_session("s1")
            .await
            .unwrap()
            .unwrap()
            .interrupted_at
            .is_none()
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn fts_usage_and_recovery() {
    let dir = std::env::temp_dir().join(format!("pish-store-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = test_paths(&dir);
    let store = Store::open(&paths).await.unwrap();
    store
        .create_session("s1", "Search Test", "mock", "system")
        .await
        .unwrap();
    store
        .insert_message(
            "m1",
            "s1",
            NewMessage {
                role: "user",
                content: "unique-token alpha",
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
        )
        .await
        .unwrap();

    let hits = store
        .search_messages("unique-token", 10, SearchOptions::default())
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].session_id, "s1");
    assert!(hits[0].snippet.contains("unique-token"));

    store
        .add_usage("s1", &TokenUsage::new(3, 4), 0.5)
        .await
        .unwrap();
    let totals = store.usage_totals().await.unwrap();
    assert_eq!(totals.prompt_tokens, 3);
    assert_eq!(totals.completion_tokens, 4);
    assert_eq!(totals.total_tokens, 7);
    assert!((totals.estimated_cost_usd - 0.5).abs() < 1e-9);
    assert_eq!(store.session_count().await.unwrap(), 1);

    let (admission, _) = store
        .enqueue_admission(SubmitAdmission {
            id: "a1",
            session_id: "s1",
            submission_id: "sub1",
            text: "hello",
            origin: None,
            kind: "user",
            delivery: "queue",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    store
        .mark_admission_started(&admission.id, "turn-1")
        .await
        .unwrap();
    let report = store.recover_turn_runtime().await.unwrap();
    assert_eq!(report.paused_sessions, vec!["s1".to_string()]);
    let row = store.get_session("s1").await.unwrap().unwrap();
    assert!(row.active_turn.is_none());
    assert!(row.interrupted_at.is_some());
    let messages = store.load_messages("s1").await.unwrap();
    assert!(
        messages.iter().any(|message| {
            message.role == "user"
                && message.content == crate::store::RECOVERY_NOTICE
                && message.content.contains("结果可能不完整")
                && message.finish_reason.as_deref() == Some("recovery_notice")
        }),
        "recovery notice should be a visible user message marked recovery_notice: {messages:?}"
    );

    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn admission_queue_is_idempotent_and_survives_recovery() {
    let dir = std::env::temp_dir().join(format!("pish-admission-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    store
        .create_session("s1", "admission", "mock", "system")
        .await
        .unwrap();
    let totals = store.usage_totals().await.unwrap();
    assert_eq!(totals.total_tokens, 0);
    assert_eq!(totals.estimated_cost_usd, 0.0);

    let submit = |id: &'static str, submission: &'static str, text: &'static str| SubmitAdmission {
        id,
        session_id: "s1",
        submission_id: submission,
        text,
        origin: None,
        kind: "user",
        delivery: "queue",
        images_json: "[]",
        files_json: None,
    };

    let (first, created) = store
        .enqueue_admission(submit("a1", "sub1", "one"))
        .await
        .unwrap();
    assert!(created);
    assert_eq!(first.status, AdmissionStatus::Queued.as_str());
    let (duplicate, created) = store
        .enqueue_admission(submit("a2", "sub1", "dup"))
        .await
        .unwrap();
    assert!(!created, "same submission_id must be idempotent");
    assert_eq!(duplicate.id, "a1");

    store.mark_admission_started("a1", "turn-1").await.unwrap();
    assert_eq!(
        store.get_admission("a1").await.unwrap().unwrap().status,
        AdmissionStatus::Started.as_str()
    );
    store
        .enqueue_admission(submit("a3", "sub2", "two"))
        .await
        .unwrap();
    assert_eq!(store.queued_admissions("s1").await.unwrap().len(), 1);

    let report = store.recover_turn_runtime().await.unwrap();
    assert_eq!(report.paused_sessions, vec!["s1".to_string()]);
    assert_eq!(report.queued.len(), 1, "queued admissions are retained");
    assert_eq!(
        store.get_admission("a1").await.unwrap().unwrap().status,
        AdmissionStatus::Unknown.as_str()
    );
    assert_eq!(store.resolve_unknown("s1").await.unwrap(), 1);
    assert_eq!(
        store.get_admission("a1").await.unwrap().unwrap().status,
        AdmissionStatus::Interrupted.as_str()
    );
    let resolved = store.get_session("s1").await.unwrap().unwrap();
    assert_eq!(resolved.queue_paused, 0);
    assert!(resolved.interrupted_at.is_none());
    assert_eq!(
        store
            .cancel_queued_admissions("s1", "session deleted")
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        store.get_admission("a3").await.unwrap().unwrap().status,
        AdmissionStatus::Cancelled.as_str()
    );
    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn turn_lease_is_exclusive_refreshable_and_expires() {
    let dir = std::env::temp_dir().join(format!("pish-lease-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    store
        .create_session("s1", "lease", "mock", "system")
        .await
        .unwrap();
    let ttl = Duration::from_secs(300);

    let lease_a = store
        .acquire_turn_lease("s1", "a", ttl)
        .await
        .unwrap()
        .expect("first acquire wins");
    assert_eq!(lease_a.generation, 1);
    assert!(!lease_a.expires_at.is_empty());
    assert!(
        store
            .acquire_turn_lease("s1", "b", ttl)
            .await
            .unwrap()
            .is_none(),
        "a live lease blocks another holder"
    );
    assert!(store.refresh_turn_lease(&lease_a, ttl).await.unwrap());
    let mut stale = lease_a.clone();
    stale.generation = 99;
    assert!(!store.refresh_turn_lease(&stale, ttl).await.unwrap());

    let expiring = store
        .acquire_turn_lease("s1", "a", Duration::from_secs(0))
        .await
        .unwrap()
        .expect("same holder re-acquires");
    assert_eq!(expiring.holder, "a");
    let lease_b = store
        .acquire_turn_lease("s1", "b", ttl)
        .await
        .unwrap()
        .expect("an expired lease is stealable");
    assert_eq!(lease_b.generation, 2, "generation advances on takeover");
    store.release_turn_lease(&lease_b).await.unwrap();
    let lease_c = store
        .acquire_turn_lease("s1", "c", ttl)
        .await
        .unwrap()
        .expect("released lease is free");
    assert_eq!(lease_c.generation, 1);
    store.clear_turn_lease("s1").await.unwrap();
    assert!(
        store
            .acquire_turn_lease("s1", "d", ttl)
            .await
            .unwrap()
            .is_some()
    );
    store.clear_all_turn_leases().await.unwrap();
    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn concurrent_insert_seq_is_unique() {
    let dir = std::env::temp_dir().join(format!("pish-seq-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    store
        .create_session("s1", "race", "mock", "system")
        .await
        .unwrap();

    let mut handles = Vec::new();
    for i in 0..100 {
        let store = store.clone();
        handles.push(tokio::spawn(async move {
            store
                .insert_message(
                    &format!("m{i}"),
                    "s1",
                    NewMessage {
                        role: "user",
                        content: "x",
                        tool_calls: None,
                        tool_call_id: None,
                        name: None,
                    },
                )
                .await
                .unwrap()
                .seq
        }));
    }
    let mut seqs = Vec::new();
    for handle in handles {
        seqs.push(handle.await.unwrap());
    }
    seqs.sort_unstable();
    assert_eq!(seqs, (1_i64..=100).collect::<Vec<_>>());

    let duplicate = sqlx::query(
        "INSERT INTO messages (id, session_id, role, content, seq, created_at)
         VALUES ('dup', 's1', 'user', 'x', 1, 'now')",
    )
    .execute(&store.pool)
    .await;
    assert!(duplicate.is_err(), "unique(session_id, seq) 未生效");

    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn chinese_search_uses_trigram_and_like() {
    let dir = std::env::temp_dir().join(format!("pish-cjk-search-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    store
        .create_session("s1", "cn", "mock", "system")
        .await
        .unwrap();
    store
        .insert_message(
            "m1",
            "s1",
            NewMessage {
                role: "user",
                content: "今天天气很好，我们出去散步吧",
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
        )
        .await
        .unwrap();

    let direct = store
        .search_trigram(
            &search_query::compile("出去散步").trigram,
            10,
            SearchOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(direct.len(), 1, "trigram 索引应命中中文 user 消息");
    assert!(direct[0].snippet.contains("散步"));

    let short = store
        .search_messages("天气", 10, SearchOptions::default())
        .await
        .unwrap();
    assert_eq!(short.len(), 1, "2 字中文应走 LIKE");
    assert!(short[0].snippet.contains("天气"));

    let long = store
        .search_messages("出去散步", 10, SearchOptions::default())
        .await
        .unwrap();
    assert_eq!(long.len(), 1, ">=3 字中文应走 trigram");
    assert!(long[0].snippet.contains("散步"));

    let phrase = store
        .search_messages("天气很好", 10, SearchOptions::default())
        .await
        .unwrap();
    assert_eq!(phrase.len(), 1);

    store
        .insert_message(
            "m2",
            "s1",
            NewMessage {
                role: "tool",
                content: "工具输出里有独特中文词",
                tool_calls: None,
                tool_call_id: Some("call-1"),
                name: Some("terminal"),
            },
        )
        .await
        .unwrap();
    let tool_hit = store
        .search_messages("独特中文词", 10, SearchOptions::default())
        .await
        .unwrap();
    assert_eq!(tool_hit.len(), 1, "trigram 排除 tool 行时应回退 LIKE");

    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn compression_summaries_are_counted() {
    let dir = std::env::temp_dir().join(format!("pish-store-compression-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    store
        .create_session("s1", "Compressed", "mock", "system")
        .await
        .unwrap();
    for index in 0..3 {
        let content = format!("row {index}");
        store
            .insert_message(
                &format!("m{index}"),
                "s1",
                NewMessage {
                    role: if index == 0 { "user" } else { "assistant" },
                    content: &content,
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                },
            )
            .await
            .unwrap();
    }
    assert_eq!(store.count_compression_summaries("s1").await.unwrap(), 0);
    store
        .replace_range_with_summary("s1", 1, 3, "first")
        .await
        .unwrap();
    assert_eq!(store.count_compression_summaries("s1").await.unwrap(), 1);
    store
        .replace_range_with_summary("s1", 1, 3, "second")
        .await
        .unwrap();
    assert_eq!(store.count_compression_summaries("s1").await.unwrap(), 2);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pool_keeps_full_durability_and_allows_concurrent_reads() {
    let dir = std::env::temp_dir().join(format!("pish-store-pool-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();

    // sqlx applies the connect options to every pooled connection.
    let synchronous: i64 = sqlx::query_scalar("PRAGMA synchronous")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(synchronous, 2, "PRAGMA synchronous must remain FULL");
    let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(
        foreign_keys, 1,
        "foreign keys must be on for every connection"
    );

    store
        .create_session("s1", "Pool", "mock", "system")
        .await
        .unwrap();
    for index in 0..10 {
        let content = format!("seed {index}");
        store
            .insert_message(
                &format!("seed{index}"),
                "s1",
                NewMessage {
                    role: "assistant",
                    content: &content,
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                },
            )
            .await
            .unwrap();
    }

    let writer = {
        let store = store.clone();
        tokio::spawn(async move {
            for index in 0..50 {
                let content = format!("write {index}");
                store
                    .insert_message(
                        &format!("write{index}"),
                        "s1",
                        NewMessage {
                            role: "assistant",
                            content: &content,
                            tool_calls: None,
                            tool_call_id: None,
                            name: None,
                        },
                    )
                    .await
                    .unwrap();
            }
        })
    };
    let mut readers = Vec::new();
    for _ in 0..4 {
        let store = store.clone();
        readers.push(tokio::spawn(async move {
            for _ in 0..25 {
                let rows = store.load_messages("s1").await.unwrap();
                assert!(!rows.is_empty(), "reads must see committed rows");
            }
        }));
    }
    writer.await.unwrap();
    for reader in readers {
        reader.await.unwrap();
    }

    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_admissions_and_leases_do_not_surface_busy_snapshot() {
    let dir = std::env::temp_dir().join(format!("pish-store-race-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    store
        .create_session("s1", "Race", "mock", "system")
        .await
        .unwrap();

    let (first, second) = tokio::join!(
        async {
            store
                .enqueue_admission(SubmitAdmission {
                    id: "a1",
                    session_id: "s1",
                    submission_id: "sub1",
                    text: "one",
                    origin: None,
                    kind: "user",
                    delivery: "queue",
                    images_json: "[]",
                    files_json: None,
                })
                .await
        },
        async {
            store
                .enqueue_admission(SubmitAdmission {
                    id: "a2",
                    session_id: "s1",
                    submission_id: "sub2",
                    text: "two",
                    origin: None,
                    kind: "user",
                    delivery: "queue",
                    images_json: "[]",
                    files_json: None,
                })
                .await
        },
    );
    first.unwrap();
    second.unwrap();

    let ttl = Duration::from_secs(60);
    let (lease1, lease2) = tokio::join!(
        async { store.acquire_turn_lease("s1", "holder-1", ttl).await },
        async { store.acquire_turn_lease("s1", "holder-2", ttl).await },
    );
    let lease1 = lease1.unwrap();
    let lease2 = lease2.unwrap();
    assert!(
        lease1.is_some() != lease2.is_some(),
        "exactly one concurrent writer must win the lease"
    );

    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn finalize_turn_tx_commits_terminal_state_and_guards_active_turn() {
    let dir = std::env::temp_dir().join(format!("pish-store-finalize-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    store
        .create_session("s1", "Finish", "mock", "system")
        .await
        .unwrap();
    let (admission, _) = store
        .enqueue_admission(SubmitAdmission {
            id: "a1",
            session_id: "s1",
            submission_id: "sub1",
            text: "hi",
            origin: None,
            kind: "user",
            delivery: "queue",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    store
        .mark_admission_started(&admission.id, "turn-1")
        .await
        .unwrap();
    store.set_active_turn("s1", Some("turn-1")).await.unwrap();
    store
        .finalize_turn_tx(
            "s1",
            "turn-1",
            Some("a1"),
            Some(AdmissionStatus::Failed),
            "lease_busy",
            Some("busy"),
        )
        .await
        .unwrap();
    let row = store.get_admission("a1").await.unwrap().unwrap();
    assert_eq!(row.status, "failed");
    assert_eq!(row.exit_reason.as_deref(), Some("lease_busy"));
    assert_eq!(row.error.as_deref(), Some("busy"));
    let session = store.get_session("s1").await.unwrap().unwrap();
    assert_eq!(session.last_exit_reason.as_deref(), Some("lease_busy"));
    assert_eq!(session.last_error.as_deref(), Some("busy"));
    assert!(session.active_turn.is_none());

    // A stale finalize must not clear a newer turn's marker.
    store.set_active_turn("s1", Some("turn-2")).await.unwrap();
    store
        .finalize_turn_tx("s1", "turn-1", None, None, "failed", None)
        .await
        .unwrap();
    let session = store.get_session("s1").await.unwrap().unwrap();
    assert_eq!(session.active_turn.as_deref(), Some("turn-2"));
    assert_eq!(
        session.last_exit_reason.as_deref(),
        Some("lease_busy"),
        "a stale finalize must not overwrite the newer turn's session exit"
    );

    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn clear_turn_lease_for_turn_matches_holder_suffix() {
    let dir = std::env::temp_dir().join(format!("pish-store-lease-owner-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    store
        .create_session("s1", "Lease", "mock", "system")
        .await
        .unwrap();
    let ttl = Duration::from_secs(300);
    assert!(
        store
            .acquire_turn_lease("s1", "instance-a:turn-1", ttl)
            .await
            .unwrap()
            .is_some()
    );
    // Another turn's cleanup must leave this lease alone.
    store
        .clear_turn_lease_for_turn("s1", "turn-2")
        .await
        .unwrap();
    assert!(
        store
            .acquire_turn_lease("s1", "instance-b:turn-2", ttl)
            .await
            .unwrap()
            .is_none()
    );
    store
        .clear_turn_lease_for_turn("s1", "turn-1")
        .await
        .unwrap();
    assert!(
        store
            .acquire_turn_lease("s1", "instance-b:turn-2", ttl)
            .await
            .unwrap()
            .is_some()
    );
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn recovery_clears_stale_active_turn_without_started_admission() {
    let dir = std::env::temp_dir().join(format!(
        "pish-store-recover-active-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    store
        .create_session("s1", "Stale", "mock", "system")
        .await
        .unwrap();
    store
        .set_active_turn("s1", Some("ghost-turn"))
        .await
        .unwrap();
    let report = store.recover_turn_runtime().await.unwrap();
    assert!(report.paused_sessions.is_empty());
    let session = store.get_session("s1").await.unwrap().unwrap();
    assert!(session.active_turn.is_none());
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn compaction_restate_keeps_files_json_in_same_transaction() {
    let dir = std::env::temp_dir().join(format!("pish-store-restate-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&test_paths(&dir)).await.unwrap();
    store
        .create_session("s1", "Restate", "mock", "system")
        .await
        .unwrap();
    store
        .insert_message(
            "m1",
            "s1",
            NewMessage {
                role: "user",
                content: "old",
                tool_calls: None,
                tool_call_id: None,
                name: None,
            },
        )
        .await
        .unwrap();
    store
        .replace_range_with_summary_and_restate(
            "s1",
            1,
            2,
            "summary body",
            Some((
                "[Active request restated after context compaction]\nlatest",
                None,
                Some("[{\"name\":\"a.txt\"}]"),
            )),
        )
        .await
        .unwrap();
    let rows = store.load_messages("s1").await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].role, "summary");
    assert_eq!(rows[1].role, "user");
    assert!(rows[1].content.contains("latest"));
    assert_eq!(
        rows[1].files_json.as_deref(),
        Some("[{\"name\":\"a.txt\"}]")
    );
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}
