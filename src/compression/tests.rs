use super::model::CompressionRequest;
use super::model::PRUNED_MARKER;
use super::*;
use crate::compress;
use crate::turn::TurnEvent;
use chrono::Duration as ChronoDuration;
use chrono::Utc;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use crate::session::{CompressionVerdict, Session};
use crate::turn_loop::test_support::{harness as test_harness, spawn, stop_stream, text_stream};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;

async fn hanging_provider() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        let mut buffer = vec![0u8; 65536];
        let _ = socket.read(&mut buffer).await;
        tokio::time::sleep(Duration::from_secs(30)).await;
    });
    port
}

async fn seed(session: &Arc<Session>, store: &crate::store::Store, role: &str, content: &str) {
    session.push_message(store, role, content).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn few_messages_still_compress() {
    let server = spawn(vec![stop_stream(&text_stream("short summary"))]).await;
    let mut requests = server.requests;
    let harness = test_harness(server.port, |config| {
        config.context_window = 1_000;
        config.compression_threshold = 0.05;
        config.compression_keep_last_messages = 1;
    })
    .await;
    let store = harness.state.sessions.store().clone();
    seed(&harness.session, &store, "user", "hello").await;
    seed(&harness.session, &store, "assistant", &"x".repeat(20_000)).await;
    seed(&harness.session, &store, "assistant", "done").await;

    let (events, _rx) = crate::turn::turn_events();
    let history = harness.session.messages_snapshot();
    let tokens = budget_tokens(
        harness.session.usage_anchor().as_ref(),
        &history,
        &harness.session.system_prompt(),
        0,
    );
    let outcome = maybe_compress(CompressionRequest {
        state: &harness.state,
        session: &harness.session,
        cancel: &CancellationToken::new(),
        phase: CompactionPhase::Manual,
        force: true,
        attempt: 0,
        max_attempts: 3,
        tokens,
        history: &history,
        tool_tokens: 0,
        events: &events,
        turn_id: None,
    })
    .await
    .expect("compress");
    assert!(outcome.compressed, "two messages must still compress");
    assert!(outcome.restated_user, "current user was summarized");
    let request = requests.recv().await.expect("summary request");
    assert!(request.contains("hello"), "{request}");
    let messages = harness.session.messages_snapshot();
    assert!(
        messages.iter().any(|message| message.role == "summary"),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|message| message.role == "user"
            && message
                .content
                .contains("[Active request restated after context compaction]")),
        "the current request must be restated: {messages:?}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subagent_compaction_note_does_not_claim_session_search() {
    let server = spawn(vec![stop_stream(&text_stream("short summary"))]).await;
    let harness = test_harness(server.port, |config| {
        config.context_window = 1_000;
        config.compression_threshold = 0.05;
        config.compression_keep_last_messages = 1;
    })
    .await;
    let store = harness.state.sessions.store().clone();
    let child = harness
        .state
        .sessions
        .create_kind("m", "system".to_string(), "subagent")
        .await
        .unwrap();
    seed(&child, &store, "user", "hello").await;
    seed(&child, &store, "assistant", &"x".repeat(20_000)).await;
    seed(&child, &store, "assistant", "done").await;

    let (events, _rx) = crate::turn::turn_events();
    let history = child.messages_snapshot();
    let tokens = budget_tokens(
        child.usage_anchor().as_ref(),
        &history,
        &child.system_prompt(),
        0,
    );
    let outcome = maybe_compress(CompressionRequest {
        state: &harness.state,
        session: &child,
        cancel: &CancellationToken::new(),
        phase: CompactionPhase::Manual,
        force: true,
        attempt: 0,
        max_attempts: 3,
        tokens,
        history: &history,
        tool_tokens: 0,
        events: &events,
        turn_id: None,
    })
    .await
    .expect("compress");
    assert!(
        outcome.compressed,
        "subagent messages must compress: {outcome:?}"
    );
    let summary = child
        .messages_snapshot()
        .into_iter()
        .find(|message| message.role == "summary")
        .expect("subagent summary");
    assert!(summary.content.contains("archived"), "{}", summary.content);
    assert!(
        !summary.content.contains("session_search"),
        "subagent summary must not advertise session_search: {}",
        summary.content
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_compaction_updates_the_previous_summary() {
    let server = spawn(vec![
        stop_stream(&text_stream("## Goal\nfirst checkpoint")),
        stop_stream(&text_stream("## Goal\nsecond checkpoint")),
    ])
    .await;
    let mut requests = server.requests;
    let harness = test_harness(server.port, |config| {
        config.context_window = 100_000;
        config.compression_threshold = 0.05;
        config.compression_keep_last_messages = 1;
    })
    .await;
    let store = harness.state.sessions.store().clone();
    seed(&harness.session, &store, "user", "first request").await;
    seed(&harness.session, &store, "assistant", &"x".repeat(20_000)).await;
    seed(&harness.session, &store, "assistant", "first answer").await;

    let (events, _rx) = crate::turn::turn_events();
    let history = harness.session.messages_snapshot();
    let tokens = budget_tokens(
        harness.session.usage_anchor().as_ref(),
        &history,
        &harness.session.system_prompt(),
        0,
    );
    let first = maybe_compress(CompressionRequest {
        state: &harness.state,
        session: &harness.session,
        cancel: &CancellationToken::new(),
        phase: CompactionPhase::Manual,
        force: true,
        attempt: 0,
        max_attempts: 3,
        tokens,
        history: &history,
        tool_tokens: 0,
        events: &events,
        turn_id: None,
    })
    .await
    .expect("first compression");
    assert!(first.compressed, "first pass must commit");
    let first_request = requests.recv().await.expect("first summary request");
    assert!(
        first_request.contains("TURNS TO SUMMARIZE:"),
        "{first_request}"
    );
    assert!(
        first_request.contains("## Completed Actions"),
        "{first_request}"
    );
    assert!(
        !first_request.contains("previous summary"),
        "a first compaction has no previous summary to preserve: {first_request}"
    );
    assert!(
        first_request.contains("starting at 1"),
        "first compaction must number actions from 1: {first_request}"
    );
    assert!(
        first_request.contains("Target ~"),
        "the summary request must carry a token target: {first_request}"
    );

    seed(&harness.session, &store, "user", "second request").await;
    seed(&harness.session, &store, "assistant", &"y".repeat(20_000)).await;
    seed(&harness.session, &store, "assistant", "second answer").await;
    let history = harness.session.messages_snapshot();
    let tokens = budget_tokens(
        harness.session.usage_anchor().as_ref(),
        &history,
        &harness.session.system_prompt(),
        0,
    );
    let second = maybe_compress(CompressionRequest {
        state: &harness.state,
        session: &harness.session,
        cancel: &CancellationToken::new(),
        phase: CompactionPhase::Manual,
        force: true,
        attempt: 0,
        max_attempts: 3,
        tokens,
        history: &history,
        tool_tokens: 0,
        events: &events,
        turn_id: None,
    })
    .await
    .expect("second compression");
    assert!(second.compressed, "second pass must commit: {second:?}");
    let second_request = requests.recv().await.expect("second summary request");
    assert!(
        second_request.contains("PREVIOUS SUMMARY:"),
        "{second_request}"
    );
    assert!(
        second_request.contains("NEW TURNS TO INCORPORATE:"),
        "{second_request}"
    );
    assert!(
        second_request.contains("first checkpoint"),
        "the previous checkpoint must be carried forward: {second_request}"
    );
    assert!(
        second_request
            .contains("Preserve all still-relevant information from the previous summary"),
        "{second_request}"
    );
    assert!(
        second_request.contains("continue numbered actions"),
        "{second_request}"
    );
    let summaries: Vec<_> = harness
        .session
        .messages_snapshot()
        .into_iter()
        .filter(|message| message.role == "summary")
        .collect();
    assert_eq!(summaries.len(), 1, "{summaries:?}");
    assert!(summaries[0].content.contains("second checkpoint"));
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_compaction_bypasses_threshold() {
    let server = spawn(vec![stop_stream(&text_stream("short summary"))]).await;
    let mut requests = server.requests;
    let harness = test_harness(server.port, |config| {
        // 128K window => 64K threshold; the seeded history stays under it
        // but is larger than the 10K-token tail budget, so it compresses.
        config.context_window = 128_000;
        config.compression_threshold = 0.5;
        config.compression_keep_last_messages = 1;
    })
    .await;
    let store = harness.state.sessions.store().clone();
    seed(&harness.session, &store, "user", "hello").await;
    seed(&harness.session, &store, "assistant", &"x".repeat(120_000)).await;
    seed(&harness.session, &store, "assistant", "done").await;

    let (events, _rx) = crate::turn::turn_events();
    let cancel = CancellationToken::new();

    let history = harness.session.messages_snapshot();
    let tokens = budget_tokens(
        harness.session.usage_anchor().as_ref(),
        &history,
        &harness.session.system_prompt(),
        0,
    );
    let unforced = maybe_compress(CompressionRequest {
        state: &harness.state,
        session: &harness.session,
        cancel: &cancel,
        phase: CompactionPhase::Manual,
        force: false,
        attempt: 0,
        max_attempts: 3,
        tokens,
        history: &history,
        tool_tokens: 0,
        events: &events,
        turn_id: None,
    })
    .await
    .expect("skip");
    assert!(
        !unforced.compressed,
        "auto compaction below the threshold must stay a no-op"
    );
    assert!(
        requests.try_recv().is_err(),
        "a threshold skip must not call the provider"
    );

    let history = harness.session.messages_snapshot();
    let tokens = budget_tokens(
        harness.session.usage_anchor().as_ref(),
        &history,
        &harness.session.system_prompt(),
        0,
    );
    let forced = maybe_compress(CompressionRequest {
        state: &harness.state,
        session: &harness.session,
        cancel: &cancel,
        phase: CompactionPhase::Manual,
        force: true,
        attempt: 0,
        max_attempts: 3,
        tokens,
        history: &history,
        tool_tokens: 0,
        events: &events,
        turn_id: None,
    })
    .await
    .expect("compress");
    assert!(
        forced.compressed,
        "manual compaction must ignore the threshold"
    );
    requests.recv().await.expect("summary request");
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn current_request_is_restated_after_mid_turn_split() {
    let server = spawn(vec![stop_stream(&text_stream("summary"))]).await;
    let harness = test_harness(server.port, |config| {
        config.context_window = 2_000;
        config.compression_threshold = 0.05;
        config.compression_keep_last_messages = 20;
    })
    .await;
    let store = harness.state.sessions.store().clone();
    seed(&harness.session, &store, "user", "first request").await;
    seed(&harness.session, &store, "assistant", "ack").await;
    seed(&harness.session, &store, "user", "current request").await;
    for index in 0..23 {
        let role = if index % 2 == 0 { "assistant" } else { "tool" };
        let mut content = "z".repeat(6_000);
        content.push_str(&format!("-{index}"));
        seed(&harness.session, &store, role, &content).await;
    }

    let (events, _rx) = crate::turn::turn_events();
    let history = harness.session.messages_snapshot();
    let tokens = budget_tokens(
        harness.session.usage_anchor().as_ref(),
        &history,
        &harness.session.system_prompt(),
        0,
    );
    let outcome = maybe_compress(CompressionRequest {
        state: &harness.state,
        session: &harness.session,
        cancel: &CancellationToken::new(),
        phase: CompactionPhase::PostTool,
        force: true,
        attempt: 0,
        max_attempts: 3,
        tokens,
        history: &history,
        tool_tokens: 0,
        events: &events,
        turn_id: None,
    })
    .await
    .expect("compress");
    assert!(outcome.compressed);
    let messages = harness.session.messages_snapshot();
    assert!(
        messages.iter().any(|message| message.role == "summary"),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|message| message.role == "user"
            && message.content.contains("current request")
            && message
                .content
                .contains("[Active request restated after context compaction]")),
        "current user must survive the split: {messages:?}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn would_grow_is_refused_without_db_change() {
    let server = spawn(vec![stop_stream(&text_stream(&"g".repeat(40_000)))]).await;
    let harness = test_harness(server.port, |config| {
        config.context_window = 1_000;
        config.compression_threshold = 0.05;
        config.compression_keep_last_messages = 1;
    })
    .await;
    let store = harness.state.sessions.store().clone();
    seed(&harness.session, &store, "user", "hi").await;
    seed(&harness.session, &store, "assistant", &"x".repeat(20_000)).await;
    let before = harness.session.messages_snapshot();

    let (events, mut rx) = crate::turn::turn_events();
    let history = harness.session.messages_snapshot();
    let tokens = budget_tokens(
        harness.session.usage_anchor().as_ref(),
        &history,
        &harness.session.system_prompt(),
        0,
    );
    let outcome = maybe_compress(CompressionRequest {
        state: &harness.state,
        session: &harness.session,
        cancel: &CancellationToken::new(),
        phase: CompactionPhase::PreApi,
        force: true,
        attempt: 0,
        max_attempts: 3,
        tokens,
        history: &history,
        tool_tokens: 0,
        events: &events,
        turn_id: Some("turn-1"),
    })
    .await
    .expect("no error");
    assert!(!outcome.compressed);
    let after = harness.session.messages_snapshot();
    assert_eq!(before.len(), after.len(), "history must not change");
    assert_eq!(
        store
            .load_messages(&harness.session.id)
            .await
            .unwrap()
            .len(),
        before.len()
    );
    let (ineffective, pending, error) = harness.session.compression_quality_state();
    assert_eq!(ineffective, 1);
    assert!(!pending);
    assert!(
        error
            .as_deref()
            .is_some_and(|error| error.contains("would grow")),
        "{error:?}"
    );
    let mut saw_noop = false;
    while let Ok(event) = rx.try_recv() {
        if matches!(event, TurnEvent::Compaction { status, .. } if status == "noop") {
            saw_noop = true;
        }
    }
    assert!(saw_noop);
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_summary_does_not_set_cooldown() {
    let server = spawn(Vec::new()).await;
    let mut requests = server.requests;
    let harness = test_harness(server.port, |config| {
        config.context_window = 1_000;
        config.compression_threshold = 0.05;
        config.compression_keep_last_messages = 1;
    })
    .await;
    let store = harness.state.sessions.store().clone();
    seed(&harness.session, &store, "user", "hello").await;
    seed(&harness.session, &store, "assistant", &"x".repeat(20_000)).await;
    harness
        .session
        .set_compression_state(&store, 2, Some(Utc::now() + ChronoDuration::seconds(60)))
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();

    let (events, _rx) = crate::turn::turn_events();
    let history = harness.session.messages_snapshot();
    let tokens = budget_tokens(
        harness.session.usage_anchor().as_ref(),
        &history,
        &harness.session.system_prompt(),
        0,
    );
    let outcome = maybe_compress(CompressionRequest {
        state: &harness.state,
        session: &harness.session,
        cancel: &cancel,
        phase: CompactionPhase::Manual,
        force: true,
        attempt: 0,
        max_attempts: 3,
        tokens,
        history: &history,
        tool_tokens: 0,
        events: &events,
        turn_id: None,
    })
    .await
    .expect("cancelled summary is not an error");
    assert!(outcome.cancelled);
    let (failures, cooldown) = harness.session.compression_state();
    assert_eq!(failures, 0, "a cancellation is not a failure");
    assert!(cooldown.is_none());
    assert!(
        requests.try_recv().is_err(),
        "a pre-cancelled request never reaches the provider"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn max_compression_attempts_is_enforced() {
    let server = spawn(Vec::new()).await;
    let mut requests = server.requests;
    let harness = test_harness(server.port, |config| {
        config.context_window = 1_000;
        config.compression_threshold = 0.05;
        config.compression_keep_last_messages = 1;
    })
    .await;
    let store = harness.state.sessions.store().clone();
    seed(&harness.session, &store, "user", "hello").await;
    seed(&harness.session, &store, "assistant", &"x".repeat(20_000)).await;

    let (events, mut rx) = crate::turn::turn_events();
    let history = harness.session.messages_snapshot();
    let tokens = budget_tokens(
        harness.session.usage_anchor().as_ref(),
        &history,
        &harness.session.system_prompt(),
        0,
    );
    let outcome = maybe_compress(CompressionRequest {
        state: &harness.state,
        session: &harness.session,
        cancel: &CancellationToken::new(),
        phase: CompactionPhase::PreApi,
        force: false,
        attempt: 3,
        max_attempts: 3,
        tokens,
        history: &history,
        tool_tokens: 0,
        events: &events,
        turn_id: Some("turn-1"),
    })
    .await
    .expect("skipped");
    assert!(!outcome.compressed);
    assert!(requests.try_recv().is_err());
    let mut saw_limit = false;
    while let Ok(event) = rx.try_recv() {
        if matches!(event, TurnEvent::Compaction { status, .. } if status == "limit") {
            saw_limit = true;
        }
    }
    assert!(saw_limit);
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn floor_exceeds_threshold_skips_provider() {
    let server = spawn(Vec::new()).await;
    let mut requests = server.requests;
    let harness = test_harness(server.port, |config| {
        config.context_window = 1_000;
        config.compression_threshold = 0.05;
        config.compression_keep_last_messages = 1;
    })
    .await;
    let store = harness.state.sessions.store().clone();
    seed(&harness.session, &store, "user", "hello").await;
    seed(&harness.session, &store, "assistant", &"x".repeat(20_000)).await;

    let (events, mut rx) = crate::turn::turn_events();
    let history = harness.session.messages_snapshot();
    let tokens = budget_tokens(
        harness.session.usage_anchor().as_ref(),
        &history,
        &harness.session.system_prompt(),
        0,
    );
    let outcome = maybe_compress(CompressionRequest {
        state: &harness.state,
        session: &harness.session,
        cancel: &CancellationToken::new(),
        phase: CompactionPhase::PreApi,
        force: false,
        attempt: 0,
        max_attempts: 3,
        tokens,
        history: &history,
        tool_tokens: 10_000,
        events: &events,
        turn_id: Some("turn-1"),
    })
    .await
    .expect("skipped");
    assert!(!outcome.compressed);
    assert!(requests.try_recv().is_err());
    let (failures, cooldown) = harness.session.compression_state();
    assert_eq!(failures, 0);
    assert!(cooldown.is_some(), "floor installs a cooldown");
    let (ineffective, pending, error) = harness.session.compression_quality_state();
    assert_eq!(ineffective, 1);
    assert!(pending);
    assert!(
        error
            .as_deref()
            .is_some_and(|error| error.contains("floor")),
        "{error:?}"
    );
    let mut saw_floor = false;
    while let Ok(event) = rx.try_recv() {
        if matches!(event, TurnEvent::Compaction { status, .. } if status == "floor") {
            saw_floor = true;
        }
    }
    assert!(saw_floor);
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ineffective_verdict_uses_real_prompt_tokens() {
    let server = spawn(Vec::new()).await;
    let harness = test_harness(server.port, |_| {}).await;
    let store = harness.state.sessions.store().clone();
    harness
        .session
        .set_compression_quality(&store, 0, true, None)
        .await
        .unwrap();
    let first = harness
        .session
        .apply_compression_verdict(&store, 60, 50)
        .await
        .unwrap();
    assert_eq!(first, CompressionVerdict::Ineffective { count: 1 });
    let (_, cooldown) = harness.session.compression_state();
    assert!(cooldown.is_none(), "one verdict is not yet a cooldown");
    harness
        .session
        .set_compression_quality(&store, 1, true, None)
        .await
        .unwrap();
    let second = harness
        .session
        .apply_compression_verdict(&store, 60, 50)
        .await
        .unwrap();
    assert_eq!(second, CompressionVerdict::Ineffective { count: 2 });
    let (failures, cooldown) = harness.session.compression_state();
    assert_eq!(failures, 0);
    assert!(cooldown.is_some(), "two verdicts install a cooldown");
    harness.cleanup();
}

async fn seed_tool_round(
    session: &Arc<Session>,
    store: &crate::store::Store,
    call_id: &str,
    content: &str,
    status: &str,
) -> String {
    let calls = format!(
        "[{{\"id\":\"{call_id}\",\"type\":\"function\",\"function\":{{\"name\":\"read_file\",\"arguments\":\"{{}}\"}}}}]"
    );
    session
        .push_message_full(store, "assistant", "", Some(&calls), None, None)
        .await
        .unwrap();
    session
        .push_message_meta(
            store,
            "tool",
            content,
            None,
            Some(call_id),
            Some("read_file"),
            crate::store::MessageMeta {
                tool_status: Some(status.to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .id
}

async fn prune_fixture(harness: &crate::turn_loop::test_support::Harness) -> String {
    let store = harness.state.sessions.store().clone();
    seed(&harness.session, &store, "user", "first request").await;
    seed(&harness.session, &store, "assistant", "ack").await;
    let mut tool = String::from("UNIQUEPREFIX ");
    tool.push_str(&"x".repeat(80_000));
    let tool_id = seed_tool_round(&harness.session, &store, "call-old", &tool, "ok").await;
    for index in 0..5 {
        seed_tool_round(
            &harness.session,
            &store,
            &format!("call-recent-{index}"),
            &format!("small-{index}"),
            "ok",
        )
        .await;
    }
    seed(&harness.session, &store, "user", "next request").await;
    seed(&harness.session, &store, "assistant", "done").await;
    tool_id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_compact_returns_immediately() {
    let server = spawn(vec![stop_stream(&text_stream("summary"))]).await;
    let harness = test_harness(server.port, |config| {
        config.context_window = 200_000;
        config.compression_threshold = 0.10;
        config.compression_keep_last_messages = 1;
    })
    .await;
    let store = harness.state.sessions.store().clone();
    seed(&harness.session, &store, "user", "please summarize").await;
    seed(&harness.session, &store, "assistant", &"x".repeat(100_000)).await;
    seed(&harness.session, &store, "assistant", "tail").await;
    let (events, mut rx) = crate::turn::turn_events();
    let started = std::time::Instant::now();
    let turn_id = start_compaction(harness.state.clone(), harness.session.clone(), events)
        .await
        .expect("start");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "start_compaction must not wait for the provider"
    );
    assert!(turn_id.starts_with("compact-"));
    assert_eq!(
        harness.session.active_turn_id().as_deref(),
        Some(turn_id.as_str())
    );
    let terminal = tokio::time::timeout(Duration::from_secs(15), async {
        while let Ok(event) = rx.recv().await {
            if let TurnEvent::Compaction { status, .. } = event
                && matches!(
                    status.as_str(),
                    "completed"
                        | "failed"
                        | "cancelled"
                        | "timeout"
                        | "noop"
                        | "limit"
                        | "floor"
                        | "cooldown"
                )
            {
                return Some(status);
            }
        }
        None
    })
    .await
    .ok()
    .flatten();
    assert_eq!(terminal.as_deref(), Some("completed"));
    for _ in 0..100 {
        if !harness.session.is_busy() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_compact_timeout_cancels_and_emits_timeout() {
    let port = hanging_provider().await;
    let harness = test_harness(port, |config| {
        config.context_window = 200_000;
        config.compression_threshold = 0.10;
        config.compression_keep_last_messages = 1;
        config.compression_timeout_seconds = 1;
    })
    .await;
    let store = harness.state.sessions.store().clone();
    seed(&harness.session, &store, "user", "hello").await;
    seed(&harness.session, &store, "assistant", &"x".repeat(100_000)).await;
    seed(&harness.session, &store, "assistant", "tail").await;
    let (events, mut rx) = crate::turn::turn_events();
    start_compaction(harness.state.clone(), harness.session.clone(), events)
        .await
        .expect("start");
    let status = tokio::time::timeout(Duration::from_secs(4), async {
        while let Ok(event) = rx.recv().await {
            if let TurnEvent::Compaction { status, .. } = event
                && status == "timeout"
            {
                return true;
            }
        }
        false
    })
    .await;
    assert_eq!(status.ok(), Some(true), "timeout event missing");
    let (failures, _) = harness.session.compression_state();
    assert_eq!(failures, 0, "a timeout is not a provider failure");
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_compact_cancel_emits_cancelled_without_cooldown() {
    let port = hanging_provider().await;
    let harness = test_harness(port, |config| {
        config.context_window = 200_000;
        config.compression_threshold = 0.10;
        config.compression_keep_last_messages = 1;
        config.compression_timeout_seconds = 10;
    })
    .await;
    let store = harness.state.sessions.store().clone();
    seed(&harness.session, &store, "user", "hello").await;
    seed(&harness.session, &store, "assistant", &"x".repeat(100_000)).await;
    seed(&harness.session, &store, "assistant", "tail").await;
    let (events, mut rx) = crate::turn::turn_events();
    let turn_id = start_compaction(harness.state.clone(), harness.session.clone(), events)
        .await
        .expect("start");
    let _ = harness.session.interrupt(Some(&turn_id));
    let status = tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(event) = rx.recv().await {
            if let TurnEvent::Compaction { status, .. } = event
                && status == "cancelled"
            {
                return true;
            }
        }
        false
    })
    .await;
    assert_eq!(status.ok(), Some(true), "cancelled event missing");
    let (failures, cooldown) = harness.session.compression_state();
    assert_eq!(failures, 0);
    assert!(cooldown.is_none(), "cancellation must not set a cooldown");
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automatic_compaction_timeout_continues_without_compression() {
    let port = hanging_provider().await;
    let harness = test_harness(port, |config| {
        config.context_window = 200_000;
        config.compression_threshold = 0.10;
        config.compression_keep_last_messages = 1;
        config.compression_timeout_seconds = 1;
    })
    .await;
    let store = harness.state.sessions.store().clone();
    seed(&harness.session, &store, "user", "hello").await;
    seed(&harness.session, &store, "assistant", &"x".repeat(100_000)).await;
    seed(&harness.session, &store, "assistant", "tail").await;
    let (events, mut rx) = crate::turn::turn_events();
    let history = harness.session.messages_snapshot();
    let tokens = budget_tokens(
        harness.session.usage_anchor().as_ref(),
        &history,
        &harness.session.system_prompt(),
        0,
    );
    let cancel = CancellationToken::new();
    let outcome = maybe_compress(CompressionRequest {
        state: &harness.state,
        session: &harness.session,
        cancel: &cancel,
        phase: CompactionPhase::PreApi,
        force: false,
        attempt: 0,
        max_attempts: 3,
        tokens,
        history: &history,
        tool_tokens: 0,
        events: &events,
        turn_id: Some("turn-timeout"),
    })
    .await
    .expect("a timeout must not fail the turn");
    assert!(outcome.timed_out);
    assert!(!outcome.compressed);
    assert_eq!(outcome.after_tokens, tokens);

    // The ladder keeps the next round from waiting the deadline again.
    let (failures, cooldown) = harness.session.compression_state();
    assert_eq!(failures, 1);
    assert!(cooldown.is_some(), "timeout must arm the cooldown");

    let mut saw_timeout = false;
    while let Ok(event) = rx.try_recv() {
        if matches!(event, TurnEvent::Compaction { ref status, .. } if status == "timeout") {
            saw_timeout = true;
        }
    }
    assert!(saw_timeout, "timeout event missing");
    harness.cleanup();
}

#[test]
fn summary_source_only_preserves_an_existing_summary() {
    let first = super::compress::summary_source(None, "TURNS", 1234);
    assert!(first.starts_with("TURNS TO SUMMARIZE:"), "{first}");
    assert!(!first.contains("previous summary"), "{first}");
    assert!(first.contains("starting at 1"), "{first}");
    assert!(first.contains("Target ~1234 tokens"), "{first}");

    let follow_up = super::compress::summary_source(Some("OLD"), "NEW", 1234);
    assert!(
        follow_up.starts_with("PREVIOUS SUMMARY:\nOLD\n\nNEW TURNS TO INCORPORATE:\nNEW"),
        "{follow_up}"
    );
    assert!(
        follow_up.contains("Preserve all still-relevant information from the previous summary"),
        "{follow_up}"
    );
    assert!(
        follow_up.contains("continue numbered actions"),
        "{follow_up}"
    );
    assert!(follow_up.contains("Target ~1234 tokens"), "{follow_up}");
}

#[test]
fn another_pass_requires_five_percent_progress_and_over_threshold() {
    // Over the trigger with a meaningful cut: worth another summary.
    assert!(warrants_another_pass(100_000, 60_000, 34_000));
    // Under the trigger: done.
    assert!(!warrants_another_pass(100_000, 30_000, 34_000));
    // Over the trigger but only a 1% cut: a second pass would burn tokens.
    assert!(!warrants_another_pass(100_000, 99_000, 34_000));
    assert!(!warrants_another_pass(0, 0, 34_000));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn usable_window_tracks_the_requested_output() {
    let server = spawn(Vec::new()).await;
    let harness = test_harness(server.port, |config| {
        config.context_window = 100_000;
        config.max_output_tokens = Some(16_384);
        config.compression_threshold = 0.5;
    })
    .await;
    // A turn's own request may reserve more output than the config names
    // (a truncation retry raises max_tokens for the next round).
    assert_eq!(window_budget(&harness.state, None), 100_000);
    assert_eq!(window_budget(&harness.state, Some(16_384)), 83_616);
    assert_eq!(window_budget(&harness.state, Some(32_768)), 67_232);
    assert!(threshold_tokens(&harness.state) < window_budget(&harness.state, Some(16_384)));
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pruning_is_deterministic_across_runs() {
    let server = spawn(Vec::new()).await;
    let harness = test_harness(server.port, |config| {
        config.context_window = 10_000;
        config.compression_threshold = 0.05;
        config.compression_keep_last_messages = 2;
    })
    .await;
    prune_fixture(&harness).await;
    let (events, _rx) = crate::turn::turn_events();
    let first = maybe_prune(
        &harness.state,
        &harness.session,
        &CancellationToken::new(),
        CompactionPhase::PreApi,
        budget_tokens(
            harness.session.usage_anchor().as_ref(),
            &harness.session.messages_snapshot(),
            &harness.session.system_prompt(),
            0,
        ),
        &harness.session.messages_snapshot(),
        &events,
        None,
    )
    .await
    .unwrap();
    let second = maybe_prune(
        &harness.state,
        &harness.session,
        &CancellationToken::new(),
        CompactionPhase::PostTool,
        budget_tokens(
            harness.session.usage_anchor().as_ref(),
            &harness.session.messages_snapshot(),
            &harness.session.system_prompt(),
            0,
        ),
        &harness.session.messages_snapshot(),
        &events,
        None,
    )
    .await
    .unwrap();
    assert_eq!(first.pruned, 1);
    assert_eq!(second.pruned, 0, "a second pass finds nothing to prune");
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prune_archives_old_tool_output_before_compaction_threshold() {
    let server = spawn(Vec::new()).await;
    let harness = test_harness(server.port, |config| {
        config.context_window = 1_000_000;
        config.compression_threshold = 0.5;
        config.compression_keep_last_messages = 2;
    })
    .await;
    let tool_id = prune_fixture(&harness).await;
    let (events, _rx) = crate::turn::turn_events();
    let history = harness.session.messages_snapshot();
    let tokens = budget_tokens(
        harness.session.usage_anchor().as_ref(),
        &history,
        &harness.session.system_prompt(),
        0,
    );
    assert!(
        tokens < threshold_tokens(&harness.state),
        "fixture must sit well below the compaction trigger"
    );
    let outcome = maybe_prune(
        &harness.state,
        &harness.session,
        &CancellationToken::new(),
        CompactionPhase::PreApi,
        tokens,
        &history,
        &events,
        None,
    )
    .await
    .unwrap();
    assert_eq!(outcome.pruned, 1, "{outcome:?}");
    let tool = harness
        .session
        .messages_snapshot()
        .into_iter()
        .find(|message| message.id == tool_id)
        .unwrap();
    assert!(tool.content.starts_with(PRUNED_MARKER), "{}", tool.content);
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prune_commits_progress_even_when_prompt_stays_over_threshold() {
    let server = spawn(Vec::new()).await;
    let harness = test_harness(server.port, |config| {
        config.context_window = 2_000;
        config.compression_threshold = 0.05;
        config.compression_keep_last_messages = 2;
    })
    .await;
    let store = harness.state.sessions.store().clone();
    let tool_id = prune_fixture(&harness).await;
    // A large non-tool message keeps the prompt above the threshold even after
    // the old tool result is archived.
    seed(&harness.session, &store, "user", "huge context").await;
    seed(&harness.session, &store, "assistant", &"y".repeat(100_000)).await;
    let before = harness.session.messages_snapshot();
    let tokens = budget_tokens(
        harness.session.usage_anchor().as_ref(),
        &before,
        &harness.session.system_prompt(),
        0,
    );
    let threshold = threshold_tokens(&harness.state);
    assert!(tokens > threshold);
    let (events, _rx) = crate::turn::turn_events();
    let outcome = maybe_prune(
        &harness.state,
        &harness.session,
        &CancellationToken::new(),
        CompactionPhase::PreApi,
        tokens,
        &before,
        &events,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        outcome.pruned, 1,
        "partial pruning must still commit: {outcome:?}"
    );
    assert!(
        tokens.saturating_sub(outcome.reclaimed_tokens) > threshold,
        "the prompt remains over threshold; compaction still has work to do"
    );
    let after = harness.session.messages_snapshot();
    let tool = after.iter().find(|message| message.id == tool_id).unwrap();
    assert!(tool.content.starts_with(PRUNED_MARKER), "{}", tool.content);
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prune_protects_errors_and_recent_rounds() {
    let server = spawn(Vec::new()).await;
    let harness = test_harness(server.port, |config| {
        config.context_window = 1_000_000;
        config.compression_threshold = 0.5;
        config.compression_keep_last_messages = 2;
    })
    .await;
    let store = harness.state.sessions.store().clone();
    seed(&harness.session, &store, "user", "investigate").await;
    let error_content = format!("{{\"error\":\"boom {}\"}}", "e".repeat(80_000));
    let error_id = seed_tool_round(
        &harness.session,
        &store,
        "call-error",
        &error_content,
        "error",
    )
    .await;
    let mut old_ok = String::from("OLDOK ");
    old_ok.push_str(&"a".repeat(80_000));
    let old_ok_id = seed_tool_round(&harness.session, &store, "call-old-ok", &old_ok, "ok").await;
    for index in 0..4 {
        seed_tool_round(
            &harness.session,
            &store,
            &format!("call-recent-{index}"),
            &format!("small-{index}"),
            "ok",
        )
        .await;
    }
    let recent_content = format!("RECENT {}", "r".repeat(80_000));
    let recent_id = seed_tool_round(
        &harness.session,
        &store,
        "call-recent-big",
        &recent_content,
        "ok",
    )
    .await;
    let history = harness.session.messages_snapshot();
    let tokens = budget_tokens(
        harness.session.usage_anchor().as_ref(),
        &history,
        &harness.session.system_prompt(),
        0,
    );
    let (events, _rx) = crate::turn::turn_events();
    let outcome = maybe_prune(
        &harness.state,
        &harness.session,
        &CancellationToken::new(),
        CompactionPhase::PreApi,
        tokens,
        &history,
        &events,
        None,
    )
    .await
    .unwrap();
    assert_eq!(outcome.pruned, 1, "{outcome:?}");
    let after = harness.session.messages_snapshot();
    let by_id = |id: &str| {
        after
            .iter()
            .find(|message| message.id == id)
            .expect("seeded row")
            .clone()
    };
    assert_eq!(
        by_id(&error_id).content,
        error_content,
        "errors stay verbatim"
    );
    assert_eq!(
        by_id(&recent_id).content,
        recent_content,
        "recent rounds stay verbatim"
    );
    assert!(
        by_id(&old_ok_id).content.starts_with(PRUNED_MARKER),
        "the old successful result is archived"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prune_updates_rough_tokens_and_clears_anchor() {
    let server = spawn(Vec::new()).await;
    let harness = test_harness(server.port, |config| {
        config.context_window = 10_000;
        config.compression_threshold = 0.05;
        config.compression_keep_last_messages = 2;
    })
    .await;
    let tool_id = prune_fixture(&harness).await;
    let anchor = UsageAnchor {
        prompt_tokens: 900,
        completion_tokens: 10,
        base_len: 1,
        base_last_id: "first".to_string(),
        base_last_seq: 1,
        revision: ANCHOR_REVISION,
        system_prompt_hash: system_prompt_hash(&harness.session.system_prompt()),
        tool_tokens: 0,
        hint_tokens: 0,
    };
    harness
        .session
        .set_usage_anchor(harness.state.sessions.store(), &anchor)
        .await
        .unwrap();
    assert!(harness.session.usage_anchor().is_some());
    let estimated_before = harness.session.estimated_tokens();
    let (events, _rx) = crate::turn::turn_events();
    let outcome = maybe_prune(
        &harness.state,
        &harness.session,
        &CancellationToken::new(),
        CompactionPhase::PreApi,
        budget_tokens(
            None,
            &harness.session.messages_snapshot(),
            &harness.session.system_prompt(),
            0,
        ),
        &harness.session.messages_snapshot(),
        &events,
        None,
    )
    .await
    .unwrap();
    assert_eq!(outcome.pruned, 1, "{outcome:?}");
    assert!(
        harness.session.usage_anchor().is_none(),
        "pruning the prompt invalidates the provider anchor"
    );
    let messages = harness.session.messages_snapshot();
    let tool = messages
        .iter()
        .find(|message| message.id == tool_id)
        .unwrap();
    let expected =
        compress::estimate_message_rough("tool", &tool.content, tool.tool_calls.as_deref()) as i64;
    assert_eq!(
        tool.rough_text_tokens,
        Some(expected),
        "the cached rough count must follow the stub"
    );
    assert!(
        harness.session.estimated_tokens() < estimated_before,
        "the session accounts for the reclaimed size"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prune_archives_original_and_updates_fts() {
    let server = spawn(Vec::new()).await;
    let harness = test_harness(server.port, |config| {
        config.context_window = 10_000;
        config.compression_threshold = 0.05;
        config.compression_keep_last_messages = 2;
    })
    .await;
    let tool_id = prune_fixture(&harness).await;
    let anchor = UsageAnchor {
        prompt_tokens: 900,
        completion_tokens: 10,
        base_len: 1,
        base_last_id: "first".to_string(),
        base_last_seq: 1,
        revision: ANCHOR_REVISION,
        system_prompt_hash: system_prompt_hash(&harness.session.system_prompt()),
        tool_tokens: 0,
        hint_tokens: 0,
    };
    harness
        .session
        .set_usage_anchor(harness.state.sessions.store(), &anchor)
        .await
        .unwrap();
    let (events, _rx) = crate::turn::turn_events();
    let outcome = maybe_prune(
        &harness.state,
        &harness.session,
        &CancellationToken::new(),
        CompactionPhase::PreApi,
        budget_tokens(
            harness.session.usage_anchor().as_ref(),
            &harness.session.messages_snapshot(),
            &harness.session.system_prompt(),
            0,
        ),
        &harness.session.messages_snapshot(),
        &events,
        None,
    )
    .await
    .unwrap();
    assert_eq!(outcome.pruned, 1, "{outcome:?}");
    assert!(harness.session.usage_anchor().is_none());
    let tool = harness
        .session
        .messages_snapshot()
        .into_iter()
        .find(|message| message.id == tool_id)
        .expect("the pruned tool row");
    let expected =
        compress::estimate_message_rough("tool", &tool.content, tool.tool_calls.as_deref()) as i64;
    assert_eq!(tool.rough_text_tokens, Some(expected));
    assert!(outcome.reclaimed_tokens >= compress::PRUNE_MIN_RECLAIM_TOKENS);
    let messages = harness.session.messages_snapshot();
    let tool = messages
        .iter()
        .find(|message| message.id == tool_id)
        .unwrap();
    assert!(tool.content.starts_with(PRUNED_MARKER), "{}", tool.content);
    let archive = harness
        .state
        .paths
        .attachments
        .join(&harness.session.id)
        .join("pruned")
        .join(format!("{tool_id}.txt"));
    let archived = std::fs::read_to_string(&archive).unwrap();
    assert!(archived.contains("UNIQUEPREFIX"));
    assert!(archived.len() > 80_000);
    let hits = harness
        .state
        .sessions
        .store()
        .search_messages("UNIQUEPREFIX", 10, crate::store::SearchOptions::default())
        .await
        .unwrap();
    assert!(
        hits.iter().any(|hit| hit.message_id == tool_id),
        "FTS sees the pruned stub preview: {hits:?}"
    );
    harness.cleanup();
}
