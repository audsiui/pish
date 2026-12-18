use std::collections::HashSet;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::session::ReviewRun;

use super::prompts::{ReviewKind, prompt_for};
use super::run::review_call;
use super::spawn::{ReviewGuard, review_kind, seeded_counters};
use super::summary::{format_review_summary, summarize_action};

use crate::session::{InterruptOutcome, PromptKind, QueuePlacement, StartOutcome};
use crate::turn::{TurnEvent, TurnInput};
use crate::turn_loop::test_support::{
    harness, read_request, server_error, spawn, stop_stream, text_stream, tool_call_stream,
    usage_chunk,
};
use crate::turn_loop::{TurnOptions, TurnStatus};
use crate::webui::protocol::ConversationEvent;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

async fn respond(socket: &mut TcpStream, body: &str) {
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = socket.write_all(response.as_bytes()).await;
    let _ = socket.flush().await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    let _ = socket.shutdown().await;
}

/// First connection is the turn; the second is the review, held until the
/// test releases it so a detached review can be observed mid-flight.
async fn gated_review_server() -> (u16, Arc<Notify>, Arc<Notify>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let started_task = started.clone();
    let release_task = release.clone();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = read_request(&mut socket).await;
        respond(&mut socket, &text_stream("done")).await;
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = read_request(&mut socket).await;
        started_task.notify_one();
        release_task.notified().await;
        respond(&mut socket, &text_stream("review")).await;
    });
    (port, started, release)
}

/// Turn with one tool round (so a skill review is due), then the held
/// review, then the next prompt's turn. Each connection runs in its own
/// task so the next turn can proceed while the review is still held.
async fn queued_review_server() -> (u16, Arc<Notify>, Arc<Notify>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let started_task = started.clone();
    let release_task = release.clone();
    tokio::spawn(async move {
        let mut index = 0usize;
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            index += 1;
            let started = started_task.clone();
            let release = release_task.clone();
            tokio::spawn(async move {
                let _ = read_request(&mut socket).await;
                match index {
                    1 => respond(&mut socket, &tool_call_stream("todo_list", "{}")).await,
                    2 => respond(&mut socket, &text_stream("done")).await,
                    3 => {
                        started.notify_one();
                        release.notified().await;
                        respond(&mut socket, &text_stream("review")).await;
                    }
                    _ => respond(&mut socket, &text_stream("next")).await,
                }
            });
        }
    });
    (port, started, release)
}

/// Sends a usage chunk and then holds the stream open so the review can be
/// cancelled with a known partial usage already observed.
async fn partial_usage_review_server() -> (u16, Arc<Notify>, Arc<Notify>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let started_task = started.clone();
    let release_task = release.clone();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = read_request(&mut socket).await;
        respond(&mut socket, &text_stream("done")).await;
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = read_request(&mut socket).await;
        let chunk = usage_chunk(7, 0, 0, 0);
        let body = format!("data: {chunk}\n\n");
        let _ = socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{body}"
                )
                .as_bytes(),
            )
            .await;
        let _ = socket.flush().await;
        started_task.notify_one();
        release_task.notified().await;
        let _ = socket.shutdown().await;
    });
    (port, started, release)
}

async fn wait_started(started: &Notify) {
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("review never reached the provider");
}

/// First connection is the turn; the second is the review, held until the
/// test releases it. Both request bodies are captured so a test can compare
/// what the provider actually received.
async fn capturing_review_server() -> (u16, Arc<Mutex<Vec<String>>>, Arc<Notify>, Arc<Notify>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let bodies_task = bodies.clone();
    let started_task = started.clone();
    let release_task = release.clone();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let body = read_request(&mut socket).await;
        bodies_task.lock().unwrap().push(body);
        respond(&mut socket, &text_stream("done")).await;
        let (mut socket, _) = listener.accept().await.unwrap();
        let body = read_request(&mut socket).await;
        bodies_task.lock().unwrap().push(body);
        started_task.notify_one();
        release_task.notified().await;
        respond(&mut socket, &text_stream("review")).await;
    });
    (port, bodies, started, release)
}

fn request_json(body: &str) -> serde_json::Value {
    let payload = body.split_once("\r\n\r\n").expect("HTTP head/body").1;
    serde_json::from_str(payload).expect("request JSON")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_is_detached_and_records_usage() {
    let (port, started, release) = gated_review_server().await;
    let harness = harness(port, |config| {
        config.memory.nudge_interval = 1;
        config.skills.creation_nudge_interval = 0;
    })
    .await;
    let (outcome, events) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TurnEvent::Completed { .. })),
        "{events:?}"
    );

    wait_started(&started).await;
    assert!(harness.session.review_running());

    release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
        .await
        .expect("review did not finish");
    assert!(!harness.session.review_running());

    let info = harness.session.info();
    assert_eq!(info.prompt_tokens, 20, "{info:?}");
    assert_eq!(info.completion_tokens, 10, "{info:?}");
    assert_eq!(info.total_tokens, 30, "{info:?}");
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_wire_tools_match_the_session_payload() {
    let harness = harness(0, |_| {}).await;
    let expected =
        crate::daemon::tool_payload_for(&harness.state, harness.session.toolsets().as_deref(), &[]);
    let actual = super::run::review_tool_payload(&harness.state, &harness.session);
    assert!(Arc::ptr_eq(&expected.definitions, &actual.definitions));
    assert!(
        actual
            .definitions
            .iter()
            .any(|tool| tool.function.name == "memory"),
        "the session payload must include the review tools"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_request_reuses_the_parent_tools() {
    let (port, bodies, started, release) = capturing_review_server().await;
    let harness = harness(port, |config| {
        config.memory.nudge_interval = 1;
        config.skills.creation_nudge_interval = 0;
    })
    .await;
    let (outcome, _) = harness
        .run(
            TurnInput {
                origin: Some(crate::channel::ChannelRoute::Telegram { chat_id: 42 }),
                ..TurnInput::text("hello")
            },
            None,
            TurnOptions {
                max_iterations: harness.state.config.max_turn_iterations,
                ..TurnOptions::default()
            },
        )
        .await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");

    wait_started(&started).await;
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
        .await
        .expect("review did not finish");

    let bodies = bodies.lock().unwrap().clone();
    assert_eq!(bodies.len(), 2, "{bodies:?}");
    let turn = request_json(&bodies[0]);
    let review = request_json(&bodies[1]);
    let turn_system = turn["messages"][0]["content"]
        .as_str()
        .expect("the first turn message is a text system prompt");
    assert!(
        turn_system.contains(crate::prompt_text::TELEGRAM_PLATFORM_HINT),
        "the turn request must carry the platform note"
    );
    assert_eq!(turn["tools"], review["tools"], "tool arrays differ");
    let review_system = review["messages"][0]["content"]
        .as_str()
        .expect("the first review message is a text system prompt");
    assert!(
        review_system.contains(crate::prompt_text::TELEGRAM_PLATFORM_HINT),
        "the review request must carry the same platform note"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_prompt_reads_current_memory() {
    let (port, bodies, started, release) = capturing_review_server().await;
    let harness = harness(port, |config| {
        config.memory.nudge_interval = 1;
        config.skills.creation_nudge_interval = 0;
    })
    .await;
    // Written after the session built its prompt: only a review that reads the
    // store when it runs can see this entry.
    std::fs::write(
        harness.state.paths.memories.join("MEMORY.md"),
        "fresh-memory-entry",
    )
    .unwrap();

    let (outcome, _) = harness
        .run(
            TurnInput {
                origin: Some(crate::channel::ChannelRoute::Telegram { chat_id: 42 }),
                ..TurnInput::text("hello")
            },
            None,
            TurnOptions {
                max_iterations: harness.state.config.max_turn_iterations,
                ..TurnOptions::default()
            },
        )
        .await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");

    wait_started(&started).await;
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
        .await
        .expect("review did not finish");

    let bodies = bodies.lock().unwrap().clone();
    assert_eq!(bodies.len(), 2, "{bodies:?}");
    let turn = request_json(&bodies[0]);
    let review = request_json(&bodies[1]);
    let turn_system = turn["messages"][0]["content"]
        .as_str()
        .expect("the first turn message is a text system prompt");
    assert!(
        !turn_system.contains("fresh-memory-entry"),
        "the turn request was built before the memory write"
    );
    let review_system = review["messages"][0]["content"]
        .as_str()
        .expect("the first review message is a text system prompt");
    assert!(
        review_system.contains("fresh-memory-entry"),
        "the review must read memory when it runs, not the session snapshot"
    );
    assert!(
        review_system.contains("MEMORY (your personal notes)"),
        "the review prompt must still carry the memory block"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_records_summary_and_memory_write() {
    let args = serde_json::json!({
        "target": "memory",
        "operations": [{"action": "add", "content": "review-wrote-this"}]
    })
    .to_string();
    let server = spawn(vec![
        stop_stream(&text_stream("done")),
        stop_stream(&tool_call_stream("memory", &args)),
        stop_stream(&text_stream("saved")),
    ])
    .await;
    let harness = harness(server.port, |config| config.memory.nudge_interval = 1).await;
    let (outcome, _) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
        .await
        .expect("review did not finish");

    assert_eq!(
        harness.session.last_review_summary().as_deref(),
        Some("[自审] 记忆 新增 1 条")
    );
    let row = harness
        .state
        .sessions
        .store()
        .get_session(&harness.session.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        row.review_last_summary.as_deref(),
        Some("[自审] 记忆 新增 1 条")
    );
    let memory =
        std::fs::read_to_string(harness.state.paths.memories.join("MEMORY.md")).unwrap_or_default();
    assert!(memory.contains("review-wrote-this"), "{memory:?}");
    let info = harness.session.info();
    assert_eq!(info.prompt_tokens, 30, "{info:?}");
    assert_eq!(info.completion_tokens, 12, "{info:?}");
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn webui_review_pushes_summary_system_message() {
    let args = serde_json::json!({
        "target": "memory",
        "operations": [{"action": "add", "content": "webui-review-summary"}]
    })
    .to_string();
    let server = spawn(vec![
        stop_stream(&text_stream("done")),
        stop_stream(&tool_call_stream("memory", &args)),
        stop_stream(&text_stream("saved")),
    ])
    .await;
    let harness = harness(server.port, |config| {
        config.memory.nudge_interval = 1;
        config.skills.creation_nudge_interval = 0;
    })
    .await;
    let session = harness
        .state
        .sessions
        .create_with_preset_channel("m", "system".to_string(), None, "webui")
        .await
        .unwrap();
    let before = harness
        .state
        .webui
        .subscribe_cursor(&session.id, None, None)
        .0;
    let (outcome, _) = harness.run_on_text(session.clone(), "hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    tokio::time::timeout(Duration::from_secs(5), session.wait_review_done())
        .await
        .expect("review did not finish");
    let (_, replay, gap) = harness.state.webui.subscribe_cursor(
        &session.id,
        Some(before),
        Some(harness.state.webui.epoch()),
    );
    assert!(!gap);
    assert!(
        replay.iter().any(|entry| matches!(
            &entry.event,
            ConversationEvent::SystemMessage { message }
                if message.text.contains("[自审] 记忆 新增 1 条")
        )),
        "{replay:?}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_cancels_detached_review() {
    let (port, started, release) = gated_review_server().await;
    let harness = harness(port, |config| config.memory.nudge_interval = 1).await;
    let (outcome, _) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    wait_started(&started).await;

    let outcome = harness.session.interrupt(None);
    assert!(
        matches!(outcome, InterruptOutcome::ReviewCancelled { .. }),
        "{outcome:?}"
    );
    tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
        .await
        .expect("cancelled review did not stop");
    assert!(!harness.session.review_running());
    assert!(matches!(
        harness.session.interrupt(None),
        InterruptOutcome::NotRunning
    ));
    release.notify_one();
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_cancels_detached_review() {
    let (port, started, release) = gated_review_server().await;
    let harness = harness(port, |config| config.memory.nudge_interval = 1).await;
    let (outcome, _) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    wait_started(&started).await;

    let result = harness.state.sessions.delete(&harness.session.id).await;
    assert!(result.is_ok(), "{result:?}");
    assert!(!harness.session.review_running());
    release.notify_one();
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_shutdown_cancels_detached_review() {
    let (port, started, release) = gated_review_server().await;
    let harness = harness(port, |config| config.memory.nudge_interval = 1).await;
    let (outcome, _) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    wait_started(&started).await;

    harness.state.shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
        .await
        .expect("review did not stop on shutdown");
    assert!(!harness.session.review_running());
    release.notify_one();
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preempt_review_is_bounded_and_idempotent() {
    let (port, started, release) = gated_review_server().await;
    let harness = harness(port, |config| config.memory.nudge_interval = 1).await;
    let (outcome, _) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    wait_started(&started).await;

    assert!(harness.session.preempt_review(Duration::from_secs(2)).await);
    assert!(!harness.session.review_running());
    assert!(harness.session.preempt_review(Duration::from_secs(2)).await);
    release.notify_one();
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_failure_does_not_touch_the_turn() {
    let server = spawn(vec![
        stop_stream(&text_stream("done")),
        server_error(),
        server_error(),
        server_error(),
    ])
    .await;
    let harness = harness(server.port, |config| config.memory.nudge_interval = 1).await;
    let (outcome, events) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TurnEvent::Completed { .. })),
        "{events:?}"
    );
    tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
        .await
        .expect("failed review did not clear");
    assert!(!harness.session.review_running());
    let info = harness.session.info();
    assert_eq!(info.prompt_tokens, 10, "{info:?}");
    assert_eq!(info.completion_tokens, 5, "{info:?}");
    harness.cleanup();
}

#[test]
fn review_guard_clears_the_slot_on_panic() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let server = spawn(Vec::new()).await;
        let harness = harness(server.port, |_| {}).await;
        let run = ReviewRun::new("panic-review".to_string(), CancellationToken::new());
        assert!(harness.session.install_review(run.clone()));
        let session = harness.session.clone();
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            let _guard = ReviewGuard { session, run };
            panic!("boom");
        }));
        assert!(result.is_err());
        assert!(!harness.session.review_running());
        harness.cleanup();
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn foreground_prompt_preempts_review_and_runs() {
    let (port, started, release) = queued_review_server().await;
    let harness = harness(port, |config| {
        config.skills.creation_nudge_interval = 1;
        config.memory.nudge_interval = 10;
    })
    .await;
    let (outcome, _) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    wait_started(&started).await;
    assert!(harness.session.review_running());

    let admission_id = harness.enqueue_admission("next").await;
    let (events, _rx) = crate::turn::turn_events();
    let prompt = crate::session::QueuedPrompt {
        admission_id,
        turn_id: uuid::Uuid::new_v4().to_string(),
        input: crate::turn::TurnInput::text("next"),
        kind: PromptKind::User,
        created_at: chrono::Utc::now().to_rfc3339(),
        cancel: CancellationToken::new(),
        events,
        from_steer: false,
    };
    let first = match harness
        .session
        .begin_or_enqueue(prompt, QueuePlacement::Back, 32)
        .unwrap()
    {
        StartOutcome::Started(prompt) => *prompt,
        StartOutcome::Queued => panic!("prompt should start immediately"),
    };

    crate::daemon::run_queue(harness.state.clone(), harness.session.clone(), first).await;

    // The preempted review left the skill cadence pending, so the next
    // completed turn retries it; wait for that retry to clear.
    tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
        .await
        .expect("retried review did not finish");
    assert!(
        !harness.session.review_running(),
        "review survived a foreground turn"
    );
    let rows = harness.session.messages_snapshot();
    assert!(
        rows.iter()
            .any(|row| row.role == "assistant" && row.content.contains("next")),
        "{rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.content.contains("review")),
        "review output leaked into the transcript: {rows:?}"
    );
    release.notify_one();
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_writes_still_schedule_review() {
    let memory_args = serde_json::json!({
        "target": "memory",
        "operations": [{"action": "patch", "old_text": "definitely-not-present", "content": "x"}]
    })
    .to_string();
    let skill_args = serde_json::json!({
        "action": "create",
        "name": "Bad Name",
        "content": "x"
    })
    .to_string();
    let server = spawn(vec![
        stop_stream(&tool_call_stream("memory", &memory_args)),
        stop_stream(&tool_call_stream("skill_manage", &skill_args)),
        stop_stream(&text_stream("done")),
        stop_stream(&text_stream("review")),
    ])
    .await;
    let harness = harness(server.port, |config| {
        config.memory.nudge_interval = 1;
        config.skills.creation_nudge_interval = 1;
    })
    .await;
    let (outcome, _) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
        .await
        .expect("failed writes must still trigger the review");

    let info = harness.session.info();
    assert_eq!(info.prompt_tokens, 40, "{info:?}");
    assert_eq!(info.completion_tokens, 14, "{info:?}");
    assert_eq!(
        harness.session.review_counters(),
        (0, 0),
        "a completed review must consume the cadence"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mixed_memory_write_and_failure_still_reviews() {
    let success = serde_json::json!({
        "target": "memory",
        "operations": [{"action": "add", "content": "remembered"}]
    })
    .to_string();
    let failure = serde_json::json!({
        "target": "memory",
        "operations": [{"action": "patch", "old_text": "definitely-not-present", "content": "x"}]
    })
    .to_string();
    let server = spawn(vec![
        stop_stream(&tool_call_stream("memory", &success)),
        stop_stream(&tool_call_stream("memory", &failure)),
        stop_stream(&text_stream("done")),
        stop_stream(&text_stream("review")),
    ])
    .await;
    let harness = harness(server.port, |config| config.memory.nudge_interval = 1).await;
    let (outcome, _) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
        .await
        .expect("a failed write after a success must still schedule the review");

    let info = harness.session.info();
    assert_eq!(info.prompt_tokens, 40, "{info:?}");
    assert_eq!(info.completion_tokens, 14, "{info:?}");
    assert_eq!(harness.session.review_counters().0, 0);
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn successful_memory_write_suppresses_review() {
    let args = serde_json::json!({
        "target": "memory",
        "operations": [{"action": "add", "content": "remembered"}]
    })
    .to_string();
    let server = spawn(vec![
        stop_stream(&tool_call_stream("memory", &args)),
        stop_stream(&text_stream("done")),
        stop_stream(&text_stream("review")),
    ])
    .await;
    let harness = harness(server.port, |config| config.memory.nudge_interval = 1).await;
    let (outcome, _) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");

    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !harness.session.review_running(),
        "a successful memory write must satisfy the nudge"
    );
    let info = harness.session.info();
    assert_eq!(info.prompt_tokens, 20, "{info:?}");
    assert_eq!(info.completion_tokens, 7, "{info:?}");
    assert_eq!(harness.session.review_counters().0, 0);
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preempted_review_keeps_its_cadence_pending() {
    let (port, started, release) = gated_review_server().await;
    let harness = harness(port, |config| config.memory.nudge_interval = 1).await;
    let (outcome, _) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    wait_started(&started).await;

    assert!(harness.session.preempt_review(Duration::from_secs(2)).await);
    tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
        .await
        .expect("preempted review did not stop");
    assert!(
        harness.session.review_counters().0 >= 1,
        "a preempted review must leave the cadence due"
    );
    release.notify_one();
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_review_records_partial_usage() {
    let (port, started, release) = partial_usage_review_server().await;
    let harness = harness(port, |config| config.memory.nudge_interval = 1).await;
    let (outcome, _) = harness.run_text("hello").await;
    assert_eq!(outcome.status, TurnStatus::Completed, "{outcome:?}");
    wait_started(&started).await;
    // Let the provider parse the usage chunk before the cancellation.
    tokio::time::sleep(Duration::from_millis(200)).await;

    let outcome = harness.session.interrupt(None);
    assert!(
        matches!(outcome, InterruptOutcome::ReviewCancelled { .. }),
        "{outcome:?}"
    );
    tokio::time::timeout(Duration::from_secs(5), harness.session.wait_review_done())
        .await
        .expect("cancelled review did not stop");

    let info = harness.session.info();
    assert_eq!(info.prompt_tokens, 17, "{info:?}");
    assert_eq!(info.completion_tokens, 5, "{info:?}");
    assert!(harness.session.review_counters().0 >= 1);
    release.notify_one();
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skill_delete_requires_a_view_in_review() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let runtime = harness.runtime();
    let content = "---\nname: del-guard\ndescription: test\n---\n\n# Body\n";
    let created = crate::tools::skills_manage::skill_manage(
        &runtime,
        serde_json::json!({"action": "create", "name": "del-guard", "content": content}),
    )
    .await;
    assert!(created.contains("\"success\":true"), "{created}");

    let mut viewed = HashSet::new();
    let mut viewed_refs = HashSet::new();
    let delete = serde_json::json!({"action": "delete", "name": "del-guard"});
    let refused = review_call(
        &runtime,
        "skill_manage",
        &delete,
        &mut viewed,
        &mut viewed_refs,
    )
    .await;
    assert!(
        refused.contains("Refusing background review delete"),
        "{refused}"
    );

    let view = review_call(
        &runtime,
        "skill_view",
        &serde_json::json!({"name": "del-guard"}),
        &mut viewed,
        &mut viewed_refs,
    )
    .await;
    assert!(!view.contains("\"error\""), "{view}");
    let deleted = review_call(
        &runtime,
        "skill_manage",
        &delete,
        &mut viewed,
        &mut viewed_refs,
    )
    .await;
    assert!(deleted.contains("\"success\":true"), "{deleted}");
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_skill_guard_checks_the_real_target_and_requires_a_complete_read() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let runtime = harness.runtime();
    let content = "---\nname: guard-bypass\ndescription: test\n---\n\n# Body\n";
    let created = crate::tools::skills_manage::skill_manage(
        &runtime,
        json!({"action": "create", "name": "guard-bypass", "content": content}),
    )
    .await;
    assert!(created.contains("\"success\":true"), "{created}");
    let note = "note body";
    let wrote = crate::tools::skills_manage::skill_manage(
        &runtime,
        json!({
            "action": "write_file",
            "name": "guard-bypass",
            "file_path": "references/note.md",
            "file_content": note
        }),
    )
    .await;
    assert!(wrote.contains("\"success\":true"), "{wrote}");
    let large = "a".repeat(100_050);
    let wrote_large = crate::tools::skills_manage::skill_manage(
        &runtime,
        json!({
            "action": "write_file",
            "name": "guard-bypass",
            "file_path": "references/big.md",
            "file_content": large
        }),
    )
    .await;
    assert!(wrote_large.contains("\"success\":true"), "{wrote_large}");

    let mut viewed = HashSet::new();
    let mut viewed_entries = HashSet::new();

    // Viewing a supporting file must not unlock edit/delete of SKILL.md even
    // when the write call names that supporting file in file_path.
    let viewed_note = review_call(
        &runtime,
        "skill_view",
        &json!({"name": "guard-bypass", "file_path": "references/note.md"}),
        &mut viewed,
        &mut viewed_entries,
    )
    .await;
    assert!(!viewed_note.contains("\"error\""), "{viewed_note}");

    let spoofed_edit = json!({
        "action": "edit",
        "name": "guard-bypass",
        "file_path": "references/note.md",
        "content": content
    });
    let refused_edit = review_call(
        &runtime,
        "skill_manage",
        &spoofed_edit,
        &mut viewed,
        &mut viewed_entries,
    )
    .await;
    assert!(
        refused_edit.contains("Refusing background review edit"),
        "{refused_edit}"
    );
    assert!(refused_edit.contains("SKILL.md"), "{refused_edit}");
    assert!(
        refused_edit.contains("offset=next_offset") && refused_edit.contains("truncated=false"),
        "{refused_edit}"
    );

    let spoofed_delete = json!({
        "action": "delete",
        "name": "guard-bypass",
        "file_path": "references/note.md"
    });
    let refused_delete = review_call(
        &runtime,
        "skill_manage",
        &spoofed_delete,
        &mut viewed,
        &mut viewed_entries,
    )
    .await;
    assert!(
        refused_delete.contains("Refusing background review delete"),
        "{refused_delete}"
    );
    assert!(refused_delete.contains("SKILL.md"), "{refused_delete}");

    let patched_note = review_call(
        &runtime,
        "skill_manage",
        &json!({
            "action": "patch",
            "name": "guard-bypass",
            "file_path": "references/note.md",
            "old_string": note,
            "new_string": "updated note"
        }),
        &mut viewed,
        &mut viewed_entries,
    )
    .await;
    assert!(patched_note.contains("\"success\":true"), "{patched_note}");

    // A truncated page is not a complete read and must not satisfy the guard.
    let partial = review_call(
        &runtime,
        "skill_view",
        &json!({"name": "guard-bypass", "file_path": "references/big.md"}),
        &mut viewed,
        &mut viewed_entries,
    )
    .await;
    let parsed: serde_json::Value = serde_json::from_str(&partial).unwrap();
    assert_eq!(parsed["truncated"], true, "{partial}");
    let next = parsed["next_offset"].as_u64().expect("next_offset");
    let patch_big = json!({
        "action": "patch",
        "name": "guard-bypass",
        "file_path": "references/big.md",
        "old_string": "aaaa",
        "new_string": "bbbb",
        "replace_all": true
    });
    let refused_partial = review_call(
        &runtime,
        "skill_manage",
        &patch_big,
        &mut viewed,
        &mut viewed_entries,
    )
    .await;
    assert!(
        refused_partial.contains("Refusing background review patch"),
        "{refused_partial}"
    );
    assert!(
        refused_partial.contains("offset=next_offset")
            && refused_partial.contains("truncated=false"),
        "{refused_partial}"
    );
    let rest = review_call(
        &runtime,
        "skill_view",
        &json!({
            "name": "guard-bypass",
            "file_path": "references/big.md",
            "offset": next
        }),
        &mut viewed,
        &mut viewed_entries,
    )
    .await;
    let parsed: serde_json::Value = serde_json::from_str(&rest).unwrap();
    assert_eq!(parsed["truncated"], false, "{rest}");
    let patched_big = review_call(
        &runtime,
        "skill_manage",
        &patch_big,
        &mut viewed,
        &mut viewed_entries,
    )
    .await;
    assert!(patched_big.contains("\"success\":true"), "{patched_big}");

    // Skill names are trimmed consistently for viewing and managing.
    let viewed_skill = review_call(
        &runtime,
        "skill_view",
        &json!({"name": "  guard-bypass  "}),
        &mut viewed,
        &mut viewed_entries,
    )
    .await;
    assert!(!viewed_skill.contains("\"error\""), "{viewed_skill}");
    let edited = review_call(
        &runtime,
        "skill_manage",
        &json!({"action": "edit", "name": "guard-bypass", "content": content}),
        &mut viewed,
        &mut viewed_entries,
    )
    .await;
    assert!(edited.contains("\"success\":true"), "{edited}");
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_requires_memory_view_before_bank_write() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let runtime = harness.runtime();
    let mut viewed = HashSet::new();
    let mut viewed_entries = HashSet::new();

    let create = json!({
        "action": "create",
        "name": "ref-guard",
        "description": "guard test",
        "content": "old value"
    });
    let created = review_call(
        &runtime,
        "memory_manage",
        &create,
        &mut viewed,
        &mut viewed_entries,
    )
    .await;
    assert!(
        created.contains("\"success\":true"),
        "create needs no prior view: {created}"
    );

    let patch = json!({
        "action": "patch",
        "name": "ref-guard",
        "old_string": "old value",
        "new_string": "new value"
    });
    let refused = review_call(
        &runtime,
        "memory_manage",
        &patch,
        &mut viewed,
        &mut viewed_entries,
    )
    .await;
    assert!(refused.contains("memory_view(name)"), "{refused}");

    let view = review_call(
        &runtime,
        "memory_view",
        &json!({"name": "ref-guard"}),
        &mut viewed,
        &mut viewed_entries,
    )
    .await;
    assert!(!view.contains("\"error\""), "{view}");
    let patched = review_call(
        &runtime,
        "memory_manage",
        &patch,
        &mut viewed,
        &mut viewed_entries,
    )
    .await;
    assert!(patched.contains("\"success\":true"), "{patched}");
    let entry = runtime
        .state
        .memory_bank
        .get("ref-guard")
        .await
        .unwrap()
        .unwrap();
    assert!(entry.content.contains("new value"), "{}", entry.content);
    harness.cleanup();
}

#[test]
fn review_prompt_selection_is_combined_when_both_due() {
    assert_eq!(review_kind(true, true), Some(ReviewKind::Combined));
    assert_eq!(review_kind(true, false), Some(ReviewKind::Memory));
    assert_eq!(review_kind(false, true), Some(ReviewKind::Skill));
    assert_eq!(review_kind(false, false), None);

    let combined = prompt_for(ReviewKind::Combined);
    let skill = prompt_for(ReviewKind::Skill);
    assert!(combined.contains("USER.md"), "{combined}");
    assert!(combined.contains("skill_manage"), "{combined}");
    assert!(combined.contains("Memory") && combined.contains("Skills"));
    let memory = prompt_for(ReviewKind::Memory);
    assert!(combined.contains("memory_manage"), "{combined}");
    assert!(memory.contains("memory_manage"), "{memory}");
    assert!(memory.contains("memory_list"), "{memory}");
    for prompt in [combined, skill] {
        assert!(prompt.contains("assets/"), "{prompt}");
        assert!(
            prompt.contains("already loaded in this conversation"),
            "{prompt}"
        );
        assert!(!prompt.contains("Telegram `/skill <name>`"), "{prompt}");
        assert!(!prompt.contains("skills.auto_load"), "{prompt}");
        assert!(!prompt.contains("local SQLite"), "{prompt}");
        assert!(!prompt.contains("system prompt"), "{prompt}");
        assert!(!prompt.contains("search the skill"), "{prompt}");
        assert!(!prompt.contains("/skill-name"), "{prompt}");
    }
    assert!(
        !skill.contains("USER.md"),
        "the skill-only review must not route preferences to USER.md: {skill}"
    );
    for prompt in [memory, skill, combined] {
        assert!(
            prompt.contains("GROUNDED in this conversation"),
            "every review kind must carry the grounding bar: {prompt}"
        );
    }
    assert!(!memory.contains("80%"), "{memory}");
    // The skills block legitimately cites repo AGENTS.md as something a skill
    // must not duplicate; the memory routing must not send facts there.
    let combined_memory = combined.split("**Skills**").next().unwrap_or_default();
    assert!(!combined_memory.contains("AGENTS.md"), "{combined_memory}");
    assert!(!memory.contains("AGENTS.md"), "{memory}");
}

#[test]
fn review_prompt_omits_curator_references() {
    for kind in [ReviewKind::Memory, ReviewKind::Skill, ReviewKind::Combined] {
        let prompt = prompt_for(kind);
        for absent in [
            "hermes curator",
            "background curator handles",
            "curator lock",
            "journey",
            "Hermes",
            "execute_code",
        ] {
            assert!(!prompt.contains(absent), "{kind:?} still mentions {absent}");
        }
        assert!(
            prompt.contains("Nothing to save"),
            "{kind:?} must allow declining"
        );
        for absent in ["ENFORCED", "refuses otherwise"] {
            assert!(
                !prompt.contains(absent),
                "{kind:?} claims a guard: {absent}"
            );
        }
    }
    let skill = prompt_for(ReviewKind::Skill);
    assert!(skill.contains("load it with skill_view"));
    assert!(skill.contains("offset=next_offset"));
    assert!(skill.contains("truncated=false"));
    assert!(skill.contains("delete"));
    assert!(skill.contains("skill_view(name, file_path=...)"));
    assert!(prompt_for(ReviewKind::Combined).contains("Do NOT capture as skills"));
}

#[test]
fn review_tools_note_names_the_allowlist() {
    let note = super::run::REVIEW_TOOLS_NOTE.as_str();
    for tool in [
        "memory",
        "memory_search",
        "memory_view",
        "memory_list",
        "memory_manage",
        "skill_view",
        "skills_list",
        "skill_manage",
    ] {
        assert!(note.contains(tool), "review note omits {tool}: {note}");
    }
    assert!(!note.contains("memory-bank"), "{note}");
}

#[test]
fn reseeding_counts_prior_history_and_current_turn() {
    assert_eq!(seeded_counters(1, 3, 3, 10, 10), (0, 0));
    assert_eq!(seeded_counters(10, 12, 2, 10, 10), (9, 0));
    assert_eq!(seeded_counters(50, 0, 0, 10, 10), (9, 0));
    assert_eq!(seeded_counters(0, 0, 0, 10, 10), (0, 0));
    // Disabled intervals never divide by zero.
    assert_eq!(seeded_counters(7, 7, 0, 0, 0), (0, 0));
}

#[test]
fn review_summary_names_successful_writes_only() {
    let ok = json!({"success": true}).to_string();
    let memory = |operations: serde_json::Value| {
        summarize_action("memory", &json!({ "operations": operations }), &ok)
    };
    assert_eq!(
        memory(json!([{"action": "add", "content": "a"}])).as_deref(),
        Some("记忆 新增 1 条")
    );
    assert_eq!(
        memory(json!([{"action": "patch", "content": "a", "old_text": "b"}])).as_deref(),
        Some("记忆 更新 1 条")
    );
    assert_eq!(
        memory(json!([{"action": "remove", "old_text": "b"}])).as_deref(),
        Some("记忆 删除 1 条")
    );
    assert_eq!(
        memory(json!([
            {"action": "add", "content": "a"},
            {"action": "patch", "content": "a", "old_text": "b"},
            {"action": "remove", "old_text": "c"}
        ]))
        .as_deref(),
        Some("记忆 新增 1 条、更新 1 条、删除 1 条")
    );
    assert_eq!(
        summarize_action(
            "memory",
            &json!({"target": "user", "operations": [
                {"action": "add", "content": "a"},
                {"action": "add", "content": "b"}
            ]}),
            &ok
        )
        .as_deref(),
        Some("用户画像 新增 2 条")
    );
    // Unknown action: no summary line rather than a fake count.
    assert!(memory(json!([{"content": "a"}])).is_none());
    assert_eq!(
        summarize_action(
            "skill_manage",
            &json!({"action": "patch", "name": "pish-tools"}),
            &ok
        )
        .as_deref(),
        Some("技能 pish-tools 更新")
    );
    assert_eq!(
        summarize_action(
            "memory_manage",
            &json!({"action": "create", "name": "deploy"}),
            &ok
        )
        .as_deref(),
        Some("记忆库 deploy 新增条目")
    );
    // `manage` normalizes action and name; the summary must do the same.
    assert_eq!(
        summarize_action(
            "memory_manage",
            &json!({"action": " Create ", "name": " deploy "}),
            &ok
        )
        .as_deref(),
        Some("记忆库 deploy 新增条目")
    );
    assert_eq!(
        summarize_action(
            "memory_manage",
            &json!({"action": " DELETE ", "name": "deploy"}),
            &ok
        )
        .as_deref(),
        Some("记忆库 deploy 删除条目")
    );
    assert!(
        summarize_action(
            "memory_manage",
            &json!({"action": "flip", "name": "deploy"}),
            &ok
        )
        .is_none()
    );
    assert_eq!(
        summarize_action(
            "skill_manage",
            &json!({"action": "write_file", "name": "pish-tools", "file_path": "references/x.md"}),
            &ok
        )
        .as_deref(),
        Some("技能 pish-tools 新增文件 references/x.md")
    );
    assert!(
        summarize_action(
            "memory",
            &json!({"target": "memory", "operations": [{"action": "add", "content": "a"}]}),
            &json!({"error": "nope"}).to_string()
        )
        .is_none()
    );
    assert_eq!(
        format_review_summary(&["记忆 新增 1 条".to_string(), "技能 foo 更新".to_string()]),
        "[自审] 记忆 新增 1 条；技能 foo 更新"
    );
}
