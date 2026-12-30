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
        from_steer: false,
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
async fn cron_session_keeps_workspace_and_toolsets_after_resume() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let manager = manager(&harness.state, &harness.dir, 8);
    let cron_workspace = harness.dir.join("cron-workspace");
    std::fs::create_dir_all(&cron_workspace).unwrap();
    let toolsets = Some(vec!["memory".to_string()]);

    let session = manager
        .create_cron(
            "m",
            "system".to_string(),
            cron_workspace.clone(),
            toolsets.clone(),
            "cron",
            "webui",
            "job-test",
            "run-test",
        )
        .await
        .unwrap();
    let id = session.id.clone();
    assert_eq!(session.workspace(), cron_workspace);
    assert_eq!(session.toolsets(), toolsets);
    let row = manager.store().get_session(&id).await.unwrap().unwrap();
    assert_eq!(row.kind, "cron");
    assert_eq!(row.channel, "webui");
    assert_eq!(row.cron_job_id.as_deref(), Some("job-test"));
    assert_eq!(row.cron_run_id.as_deref(), Some("run-test"));
    drop(session);
    assert!(
        manager.forget(&id),
        "an idle session can be dropped from cache"
    );

    let resumed = manager.resume(&id).await.unwrap();
    assert_eq!(
        resumed.workspace(),
        cron_workspace,
        "a restored cron session keeps the workspace it ran in"
    );
    assert_eq!(
        resumed.toolsets(),
        toolsets,
        "a restored cron session keeps its tool restriction"
    );
    let definitions = crate::tools::definitions_for(resumed.toolsets().as_deref(), &[]).unwrap();
    assert!(
        !definitions
            .iter()
            .any(|tool| tool.function.name == "terminal"),
        "the restored toolset must still hide terminal"
    );

    // A plain user session inherits the manager defaults after a resume.
    let user = manager.create("m", "system".to_string()).await.unwrap();
    let user_id = user.id.clone();
    drop(user);
    manager.forget(&user_id);
    let resumed = manager.resume(&user_id).await.unwrap();
    assert_eq!(resumed.workspace(), harness.state.config.workspace);
    assert!(
        resumed.toolsets().is_none(),
        "an unrestricted session stays unrestricted"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cache_byte_limit_applies_after_session_growth() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let manager = SessionManager::new_with_limits(
        harness.state.sessions.store().clone(),
        harness.state.config.workspace.clone(),
        harness.dir.join("shell"),
        harness.dir.join("attachments"),
        32,
        1024,
    );

    let session = manager.create("m", "system".to_string()).await.unwrap();
    let id = session.id.clone();
    for index in 0..8 {
        session
            .push_message(manager.store(), "user", &format!("{index:064}"))
            .await
            .unwrap();
    }
    assert!(
        session.estimated_bytes() > 1024,
        "the session outgrew the byte limit: {}",
        session.estimated_bytes()
    );
    assert!(manager.is_cached(&id), "a live session stays cached");
    drop(session);

    manager.enforce_limits();
    assert!(
        !manager.is_cached(&id),
        "a session over the byte limit is evicted once unreferenced"
    );

    let resumed = manager.resume(&id).await.unwrap();
    assert_eq!(resumed.messages_len(), 8);
    assert_eq!(resumed.messages_snapshot()[7].content, format!("{:064}", 7));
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
async fn read_coverage_accumulates_across_pages() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let session = &harness.session;
    let path = harness.dir.join("paged.txt");

    assert!(
        !session.mark_read(&path, 7, 0, 100, 200),
        "half of the file is not a full read"
    );
    assert_eq!(session.read_baseline(&path), Some((7, false)));
    assert!(
        session.mark_read(&path, 7, 100, 200, 200),
        "the second page completes the coverage"
    );
    assert_eq!(session.read_baseline(&path), Some((7, true)));

    // New content invalidates what was read: coverage starts over.
    assert!(!session.mark_read(&path, 8, 0, 50, 200));
    assert!(
        !session
            .read_baseline(&path)
            .is_some_and(|(_, complete)| complete)
    );
    assert!(session.mark_read(&path, 8, 50, 200, 200));
    assert_eq!(session.read_baseline(&path), Some((8, true)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_baseline_survives_partial_read() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let session = &harness.session;
    let path = harness.dir.join("written-then-read.txt");

    session.mark_written(&path, 7);
    assert_eq!(session.read_baseline(&path), Some((7, true)));
    assert!(
        session.mark_read(&path, 7, 0, 10, 100),
        "a partial read of the bytes just written must keep the write baseline"
    );
    assert_eq!(session.read_baseline(&path), Some((7, true)));

    // A different hash still invalidates the baseline.
    assert!(!session.mark_read(&path, 8, 0, 10, 100));
    assert_eq!(session.read_baseline(&path), Some((8, false)));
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
                "webui",
                &format!("job-{index}"),
                &format!("run-{index}"),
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

    let removed = harness.state.prune_cron_sessions(2).await.unwrap();
    assert_eq!(removed, 3);
    let rows = manager
        .list(50, crate::store::SessionListScope::IncludeCron)
        .await
        .unwrap();
    assert_eq!(rows.iter().filter(|row| row.kind == "cron").count(), 2);
    assert!(
        manager
            .list(50, crate::store::SessionListScope::HideCron)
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
    assert!(messages.iter().all(|message| message.is_preset));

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
    assert!(again.iter().all(|message| message.is_preset));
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

    let rows = store
        .list_sessions(50, crate::store::SessionListScope::HideCron)
        .await
        .unwrap();
    assert!(!rows.iter().any(|row| row.kind == "cron"));
    let user_row = rows
        .iter()
        .find(|row| row.id == user)
        .expect("the user session is listed");
    assert!(
        user_row.system_prompt.is_empty(),
        "the summary query must not read the largest column"
    );

    let all = store
        .list_sessions(50, crate::store::SessionListScope::IncludeCron)
        .await
        .unwrap();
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn in_memory_token_total_uses_provider_total() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let session = harness
        .state
        .sessions
        .create("m", "system".to_string())
        .await
        .unwrap();
    let usage = crate::usage::TokenUsage {
        prompt_tokens: 10,
        completion_tokens: 5,
        // Provider-reported total deliberately differs from the breakdown sum.
        total_tokens: 27,
        cached_tokens: 2,
        reasoning_tokens: 1,
    };
    session
        .add_usage(harness.state.sessions.store(), &usage, 0.0)
        .await
        .unwrap();
    let info = session.info();
    assert_eq!(info.prompt_tokens, 10);
    assert_eq!(info.completion_tokens, 5);
    assert_eq!(info.total_tokens, 27);
    let row = harness
        .state
        .sessions
        .store()
        .get_session(&session.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        row.total_tokens, 27,
        "the in-memory snapshot must agree with the persisted ledger total"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forget_refuses_while_another_owner_or_notice_is_pending() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let manager = manager(&harness.state, &harness.dir, 0);

    let session = manager.create("m", "system".to_string()).await.unwrap();
    let id = session.id.clone();
    assert!(
        !manager.forget(&id),
        "an externally referenced session must stay cached"
    );
    session.push_notice(SessionNotice {
        session_id: id.clone(),
        origin: None,
        text: "late notice".to_string(),
        delivery_id: None,
    });
    drop(session);
    assert!(
        !manager.forget(&id),
        "a session with pending notices must stay cached"
    );
    assert!(manager.is_cached(&id));

    let resumed = manager.resume(&id).await.unwrap();
    let _ = resumed.take_notices();
    drop(resumed);
    assert!(
        manager.forget(&id),
        "once unreferenced and idle it can be dropped"
    );
    assert_eq!(manager.cached_len(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prune_skips_sessions_still_owned_or_without_cron_metadata() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let manager = &harness.state.sessions;
    let workspace = harness.state.config.workspace.clone();
    let sleep = || tokio::time::sleep(std::time::Duration::from_millis(20));

    // Simulates a pre-0017 user session that 0017 misclassified as cron:
    // kind is `cron`, but no cron_job_id was ever recorded.
    let legacy = manager
        .create_with_kind(
            "m",
            "system".to_string(),
            workspace.clone(),
            None,
            "cron: user conversation",
            "cron",
        )
        .await
        .unwrap();
    let legacy_id = legacy.id.clone();
    drop(legacy);
    sleep().await;
    let prunable = manager
        .create_cron(
            "m",
            "system".to_string(),
            workspace.clone(),
            None,
            "prunable",
            "webui",
            "job-prunable",
            "run-prunable",
        )
        .await
        .unwrap();
    let prunable_id = prunable.id.clone();
    drop(prunable);
    sleep().await;
    let held = manager
        .create_cron(
            "m",
            "system".to_string(),
            workspace.clone(),
            None,
            "held",
            "webui",
            "job-held",
            "run-held",
        )
        .await
        .unwrap();
    let held_id = held.id.clone();
    sleep().await;
    let newest = manager
        .create_cron(
            "m",
            "system".to_string(),
            workspace,
            None,
            "newest",
            "webui",
            "job-newest",
            "run-newest",
        )
        .await
        .unwrap();
    let newest_id = newest.id.clone();
    drop(newest);

    let removed = harness.state.prune_cron_sessions(1).await.unwrap();
    assert_eq!(removed, 1, "only the eligible cron session is pruned");
    let store = harness.state.sessions.store();
    assert!(
        store.session_exists(&legacy_id).await.unwrap(),
        "an unverifiable legacy cron row must not be deleted by retention"
    );
    assert!(
        store.session_exists(&held_id).await.unwrap(),
        "a cached session with another live owner must be skipped"
    );
    assert!(!store.session_exists(&prunable_id).await.unwrap());
    assert!(store.session_exists(&newest_id).await.unwrap());

    drop(held);
    let removed = harness.state.prune_cron_sessions(1).await.unwrap();
    assert_eq!(removed, 1, "the held session is pruned once released");
    assert!(
        store.session_exists(&newest_id).await.unwrap(),
        "the retained window stays intact"
    );
    assert!(
        store.session_exists(&legacy_id).await.unwrap(),
        "legacy row without cron metadata stays protected"
    );
}
