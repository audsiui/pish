use crate::store::Store;
use crate::turn::TurnEvents;
use crate::turn::TurnInput;
use std::path::Path;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::*;
use crate::turn_loop::test_support::{harness, spawn};

fn prompt(text: &str, events: &TurnEvents) -> QueuedPrompt {
    QueuedPrompt {
        admission_id: Uuid::new_v4().to_string(),
        turn_id: Uuid::new_v4().to_string(),
        input: TurnInput::text(text),
        kind: PromptKind::User,
        created_at: chrono::Utc::now().to_rfc3339(),
        cancel: CancellationToken::new(),
        events: events.clone(),
    }
}

fn manager(state: &crate::daemon::AppState, dir: &Path, max_sessions: usize) -> SessionManager {
    SessionManager::new_with_limits(
        state.sessions.store().clone(),
        state.config.workspace.clone(),
        dir.join("shell"),
        dir.join("attachments"),
        max_sessions,
        0,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cache_bounds_idle_sessions_and_resume_restores_history() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let manager = manager(&harness.state, &harness.dir, 3);

    let mut ids = Vec::new();
    for index in 0..100 {
        let session = manager
            .create("m", format!("system-{index}"))
            .await
            .unwrap();
        session
            .push_message(manager.store(), "user", &format!("hello-{index}"))
            .await
            .unwrap();
        ids.push(session.id.clone());
        drop(session);
    }
    assert!(
        manager.cached_len() <= 3,
        "cache grew to {} entries",
        manager.cached_len()
    );

    // The first ten sessions were evicted; their transcript comes back
    // from the database on resume, not from memory.
    let resumed = manager.resume(&ids[0]).await.unwrap();
    assert_eq!(resumed.messages_len(), 1);
    assert_eq!(resumed.messages_snapshot()[0].content, "hello-0");
    assert_eq!(resumed.info().last_seq, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn eviction_never_drops_a_running_or_queued_session() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let manager = manager(&harness.state, &harness.dir, 1);

    let busy = manager.create("m", "busy".to_string()).await.unwrap();
    let (events, _rx) = crate::turn::turn_events();
    assert!(matches!(
        busy.begin_or_enqueue(prompt("go", &events), QueuePlacement::Back, 8),
        Ok(StartOutcome::Started(_))
    ));
    assert!(!busy.is_evictable(), "a running turn is not evictable");
    let weak = Arc::downgrade(&busy);
    drop(busy);

    // Creating more sessions forces eviction passes.
    for index in 0..5 {
        let session = manager.create("m", format!("other-{index}")).await.unwrap();
        drop(session);
    }
    assert!(
        weak.upgrade().is_some(),
        "a session with a live turn must stay in the cache"
    );
    assert!(manager.cached_len() <= 2, "busy entry plus the current one");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forget_only_removes_idle_sessions() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let manager = manager(&harness.state, &harness.dir, 0);

    let session = manager.create("m", "idle".to_string()).await.unwrap();
    let id = session.id.clone();
    drop(session);
    assert!(manager.forget(&id));
    assert_eq!(manager.cached_len(), 0);
    assert!(manager.resume(&id).await.is_ok());

    let busy = manager.resume(&id).await.unwrap();
    let (events, _rx) = crate::turn::turn_events();
    assert!(
        busy.begin_or_enqueue(prompt("go", &events), QueuePlacement::Back, 8)
            .is_ok()
    );
    drop(busy);
    assert!(!manager.forget(&id), "a running session is not forgotten");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cron_retention_trims_rows_and_directories() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let manager = manager(&harness.state, &harness.dir, 1);
    let shell_root = harness.dir.join("shell");
    let attachments_root = harness.dir.join("attachments");
    let workspace = harness.state.config.workspace.clone();

    let mut ids = Vec::new();
    for index in 0..5 {
        let session = manager
            .create_cron(
                "m",
                "system".to_string(),
                workspace.clone(),
                None,
                &format!("cron: job-{index}"),
            )
            .await
            .unwrap();
        assert!(session.cron(), "cron kind must survive the DB round-trip");
        std::fs::create_dir_all(shell_root.join(&session.id)).unwrap();
        std::fs::create_dir_all(attachments_root.join(&session.id)).unwrap();
        ids.push(session.id.clone());
        drop(session);
    }
    assert!(
        manager.cached_len() <= 1,
        "idle sessions were evicted ({} left)",
        manager.cached_len()
    );

    let removed = manager.prune_cron_sessions(2).await.unwrap();
    assert_eq!(removed, 3);
    let rows = manager.list(50, true).await.unwrap();
    assert_eq!(rows.iter().filter(|row| row.kind == "cron").count(), 2);
    assert!(
        manager
            .list(50, false)
            .await
            .unwrap()
            .iter()
            .all(|row| row.kind != "cron"),
        "cron rows stay hidden from the default picker"
    );

    let mut survivors = 0;
    for id in &ids {
        if manager.store().session_exists(id).await.unwrap() {
            survivors += 1;
        }
    }
    assert_eq!(survivors, 2);
    let shell_dirs = std::fs::read_dir(&shell_root).unwrap().count();
    let attachment_dirs = std::fs::read_dir(&attachments_root).unwrap().count();
    assert_eq!(shell_dirs, 2);
    assert_eq!(attachment_dirs, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pages_and_token_estimate_never_copy_the_whole_history() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    for index in 0..6 {
        harness
            .session
            .push_message(
                harness.state.sessions.store(),
                "user",
                &format!("message-{index}"),
            )
            .await
            .unwrap();
    }
    let info = harness.session.info();
    assert_eq!(info.last_seq, 6, "info tracks the newest row");

    let (page, total, filtered) = harness.session.page_messages(2, None);
    assert_eq!((page.len(), total, filtered), (2, 6, 6));
    assert_eq!(page[1].content, "message-5");
    let (page, _, filtered) = harness.session.page_messages(10, Some(5));
    assert_eq!(filtered, 4);
    assert_eq!(page.last().unwrap().seq, 4);
    assert!(harness.session.estimated_tokens() > 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_with_preset_writes_the_opening_turns_in_order() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let preset = crate::preset::Preset {
        name: "default".to_string(),
        messages: vec![
            crate::preset::PresetMessage {
                role: "user".to_string(),
                content: "开场用户".to_string(),
                reasoning: None,
            },
            crate::preset::PresetMessage {
                role: "assistant".to_string(),
                content: "开场助手".to_string(),
                reasoning: Some("示例思维链".to_string()),
            },
        ],
    };

    let session = harness
        .state
        .sessions
        .create_with_preset("m", "system".to_string(), Some(&preset))
        .await
        .unwrap();
    let messages = session.messages_snapshot();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, "user");
    assert_eq!(messages[0].content, "开场用户");
    assert_eq!(messages[1].role, "assistant");
    assert_eq!(messages[1].content, "开场助手");
    assert_eq!(messages[1].reasoning_content.as_deref(), Some("示例思维链"));
    assert_eq!(messages[1].reasoning_carrier.as_deref(), Some("all"));

    // The opening must survive a resume: it is ordinary persisted history.
    drop(session);
    let resumed = harness
        .state
        .sessions
        .resume(&messages[0].session_id)
        .await
        .unwrap();
    let again = resumed.messages_snapshot();
    assert_eq!(again.len(), 2);
    assert_eq!(again[1].content, "开场助手");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_rows_omit_the_system_prompt_and_filter_cron() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let store = harness.state.sessions.store().clone();

    let user = haness_create_user(&store).await;
    store
        .create_session_with_kind(
            &Uuid::new_v4().to_string(),
            "cron: x",
            "m",
            "prompt",
            "cron",
        )
        .await
        .unwrap();

    let rows = store.list_sessions(50, false).await.unwrap();
    assert!(!rows.iter().any(|row| row.kind == "cron"));
    let user_row = rows
        .iter()
        .find(|row| row.id == user)
        .expect("the user session is listed");
    assert!(
        user_row.system_prompt.is_empty(),
        "the summary query must not read the largest column"
    );

    let all = store.list_sessions(50, true).await.unwrap();
    assert!(all.iter().any(|row| row.kind == "cron"));
    assert_eq!(all.len(), rows.len() + 1);
}

async fn haness_create_user(store: &Store) -> String {
    let id = Uuid::new_v4().to_string();
    store
        .create_session(&id, "", "m", "a very long system prompt")
        .await
        .unwrap();
    id
}
