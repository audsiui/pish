use std::time::Duration;

use serde_json::json;

use crate::session::SessionNotice;
use crate::subagent::registry::RunningSubagent;
use crate::turn_loop::test_support::{Harness, harness, spawn, text_stream};
use crate::turn_loop::{TurnExitReason, TurnOutcome, TurnState, TurnStatus};

use super::result::apply_summary_budget;
use super::{BLOCKED_TOOLS, SubagentResult, SubagentTokens};

fn text_response(text: &str) -> (String, String, String) {
    (
        "200 OK".to_string(),
        "text/event-stream".to_string(),
        text_stream(text),
    )
}

async fn next_notice(harness: &mut Harness) -> SessionNotice {
    tokio::time::timeout(Duration::from_secs(30), harness.notice_rx.recv())
        .await
        .expect("subagent notice arrived in time")
        .expect("notice channel still open")
}

async fn wait_for<F: Fn() -> bool>(check: F) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while tokio::time::Instant::now() < deadline {
        if check() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dispatch_returns_immediately_and_delivers_once() {
    let server = spawn(vec![
        text_response("child done"),
        text_response("notice ack"),
    ])
    .await;
    let mut harness = harness(server.port, |_| {}).await;
    let runtime = harness.runtime();
    let started = std::time::Instant::now();
    let response =
        super::dispatch::delegate(&runtime, json!({"tasks": [{"goal": "inspect the repo"}]})).await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "dispatch must not wait for the child"
    );
    let value: serde_json::Value = serde_json::from_str(&response).unwrap();
    assert_eq!(value["status"], "dispatched", "{value}");
    assert_eq!(value["count"], 1, "{value}");
    let delegation_id = value["delegation_id"].as_str().unwrap().to_string();

    let notice = next_notice(&mut harness).await;
    assert_eq!(notice.delivery_id.as_deref(), Some(delegation_id.as_str()));
    assert!(notice.text.contains("status=completed"), "{}", notice.text);
    assert!(notice.text.contains("child done"), "{}", notice.text);

    // The child session is a durable, hidden subagent transcript.
    let children = harness
        .state
        .sessions
        .store()
        .list_sessions(50, true)
        .await
        .unwrap();
    assert!(
        children.iter().all(|row| row.kind != "subagent"),
        "subagent sessions must stay out of the session list"
    );

    // Delivering the batch starts exactly one notice turn in the parent.
    harness.session.push_notice(notice.clone());
    let delivered =
        crate::daemon::start_notice_turn(harness.state.clone(), harness.session.clone())
            .await
            .unwrap();
    assert_eq!(delivered, vec![delegation_id.clone()]);
    assert!(
        wait_for(|| {
            harness.session.messages_snapshot().iter().any(|message| {
                message.role == "assistant" && message.content.contains("notice ack")
            })
        })
        .await,
        "the notice turn did not run"
    );
    let messages = harness.session.messages_snapshot();
    let user_messages = messages
        .iter()
        .filter(|message| message.role == "user")
        .collect::<Vec<_>>();
    assert_eq!(user_messages.len(), 1, "{messages:?}");
    assert!(user_messages[0].content.contains("child done"));
    assert!(
        !user_messages[0].content.contains("inspect the repo"),
        "the parent must not see the child's intermediate transcript"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn list_steer_stop_and_cancel_use_the_live_registry() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let child = harness
        .state
        .sessions
        .create_kind("m", "system".to_string(), "subagent")
        .await
        .unwrap();
    let runtime = harness.runtime();
    harness.state.subagents.register(RunningSubagent {
        subagent_id: "sa-0-live".to_string(),
        delegation_id: "deleg_live".to_string(),
        parent_session_id: harness.session.id.clone(),
        child_session_id: child.id.clone(),
        goal: "watch the build".to_string(),
        started_at: std::time::Instant::now(),
        status: "running".to_string(),
        session: child.clone(),
        cancel: tokio_util::sync::CancellationToken::new(),
        tool_count: std::sync::atomic::AtomicU32::new(2),
        last_tool: std::sync::Mutex::new("terminal".to_string()),
    });
    harness
        .state
        .subagents
        .note_tool_started("sa-0-live", "read_file");
    harness.state.subagents.note_tool_completed("sa-0-live");

    let listed: serde_json::Value =
        serde_json::from_str(&super::dispatch::delegate(&runtime, json!({"action": "list"})).await)
            .unwrap();
    assert_eq!(listed["count"], 1, "{listed}");
    assert_eq!(listed["subagents"][0]["status"], "running");
    assert_eq!(listed["subagents"][0]["last_tool"], "read_file");
    assert_eq!(listed["subagents"][0]["tool_count"], 3);

    let steered: serde_json::Value = serde_json::from_str(
        &super::dispatch::delegate(
            &runtime,
            json!({"action": "steer", "subagent_id": "sa-0-live", "message": "go left"}),
        )
        .await,
    )
    .unwrap();
    assert_eq!(steered["status"], "queued", "{steered}");
    let queued = child.take_steering();
    assert_eq!(queued.len(), 1);
    assert!(queued[0].contains("go left"));

    let stopped: serde_json::Value = serde_json::from_str(
        &super::dispatch::delegate(
            &runtime,
            json!({"action": "stop", "subagent_id": "sa-0-live"}),
        )
        .await,
    )
    .unwrap();
    assert_eq!(stopped["status"], "interrupt_requested", "{stopped}");
    // A stopping child refuses corrections but stays visible until it reports.
    assert!(
        harness
            .state
            .subagents
            .steer(&harness.session.id, "sa-0-live", "late")
            .await
            .is_err()
    );
    assert_eq!(
        harness
            .state
            .subagents
            .cancel_session(&harness.session.id)
            .await,
        1
    );
    harness.state.subagents.finish("sa-0-live");
    assert!(wait_for(|| harness.state.subagents.list(&harness.session.id).is_empty()).await);
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spawn_rejects_bad_input_before_creating_anything() {
    let server = spawn(Vec::new()).await;
    let mut harness = harness(server.port, |_| {}).await;
    let runtime = harness.runtime();
    let empty = super::dispatch::delegate(&runtime, json!({"tasks": []})).await;
    assert!(empty.contains("需要 tasks 或 goal"), "{empty}");
    let nine = (0..9)
        .map(|index| json!({"goal": format!("task {index}")}))
        .collect::<Vec<_>>();
    let too_many = super::dispatch::delegate(&runtime, json!({"tasks": nine})).await;
    assert!(too_many.contains("一次最多派发"), "{too_many}");
    // Under `max_tasks` but over the slot count: the batch holds every permit
    // until it finishes, so this could never be admitted.
    let five = (0..5)
        .map(|index| json!({"goal": format!("task {index}")}))
        .collect::<Vec<_>>();
    let over_slots = super::dispatch::delegate(&runtime, json!({"tasks": five})).await;
    assert!(
        over_slots.contains("max_concurrent_children"),
        "{over_slots}"
    );
    let unknown = super::dispatch::delegate(&runtime, json!({"action": "nope"})).await;
    assert!(unknown.contains("未知 action"), "{unknown}");
    let steer_missing = super::dispatch::delegate(&runtime, json!({"action": "steer"})).await;
    assert!(steer_missing.contains("subagent_id"), "{steer_missing}");
    let notice = tokio::time::timeout(Duration::from_millis(200), harness.notice_rx.recv()).await;
    assert!(notice.is_err(), "rejected calls must not dispatch anything");
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refresh_keeps_the_subagent_prompt() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let child = harness
        .state
        .sessions
        .create_kind("m", "placeholder".to_string(), "subagent")
        .await
        .unwrap();
    crate::daemon::refresh_system_prompt(&harness.state, &child)
        .await
        .unwrap();
    let prompt = child.system_prompt();
    assert!(
        prompt.contains("You are a focused subagent"),
        "a refreshed child must keep its scoped prompt: {prompt}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deleting_a_parent_stops_children_first() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let store = harness.state.sessions.store().clone();
    let child = harness
        .state
        .sessions
        .create_kind("m", "child".to_string(), "subagent")
        .await
        .unwrap();
    store
        .create_subagent_delegation("deleg_guard", &harness.session.id, None)
        .await
        .unwrap();
    store
        .create_subagent_run("sa-guard", "deleg_guard", &child.id, 0, "work")
        .await
        .unwrap();
    harness.state.subagents.register(RunningSubagent {
        subagent_id: "sa-guard".to_string(),
        delegation_id: "deleg_guard".to_string(),
        parent_session_id: harness.session.id.clone(),
        child_session_id: child.id.clone(),
        goal: "work".to_string(),
        started_at: std::time::Instant::now(),
        status: "running".to_string(),
        session: child.clone(),
        cancel: tokio_util::sync::CancellationToken::new(),
        tool_count: std::sync::atomic::AtomicU32::new(0),
        last_tool: std::sync::Mutex::new(String::new()),
    });

    let err = harness
        .state
        .delete_session(&harness.session.id)
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("子代理仍在停止中"), "{err:#}");
    assert!(
        store
            .get_session(&harness.session.id)
            .await
            .unwrap()
            .is_some(),
        "a refused delete must leave the parent alone"
    );

    harness.state.subagents.finish("sa-guard");
    harness
        .state
        .delete_session(&harness.session.id)
        .await
        .unwrap();
    assert!(
        store
            .get_session(&harness.session.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store.get_session(&child.id).await.unwrap().is_none(),
        "child rows go with the parent"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disabled_delegation_is_reported() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |config| config.delegation.enabled = false).await;
    let runtime = harness.runtime();
    let response = super::dispatch::delegate(&runtime, json!({"goal": "x"})).await;
    assert!(response.contains("delegation 已禁用"), "{response}");
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recovery_marks_unknown_and_delivers_exactly_once() {
    let server = spawn(Vec::new()).await;
    let mut harness = harness(server.port, |_| {}).await;
    let store = harness.state.sessions.store().clone();
    store
        .create_subagent_delegation("deleg_rec", &harness.session.id, None)
        .await
        .unwrap();
    let child = harness
        .state
        .sessions
        .create_kind("m", "system".to_string(), "subagent")
        .await
        .unwrap();
    store
        .create_subagent_run("sa-0-rec", "deleg_rec", &child.id, 0, "goal")
        .await
        .unwrap();

    super::recovery::recover(harness.state.clone()).await;
    let notice = next_notice(&mut harness).await;
    assert_eq!(notice.delivery_id.as_deref(), Some("deleg_rec"));
    assert!(
        notice.text.contains("daemon restarted before completion"),
        "{}",
        notice.text
    );
    let runs = store.list_subagent_runs("deleg_rec").await.unwrap();
    assert_eq!(runs[0].status, "unknown");
    assert!(runs[0].result_json.is_none());

    // Undelivered rows are re-offered; a delivered row never is.
    tokio::time::timeout(Duration::from_millis(100), harness.notice_rx.recv())
        .await
        .expect_err("the batch must not be delivered twice on the spot");
    super::recovery::recover(harness.state.clone()).await;
    let again = next_notice(&mut harness).await;
    assert_eq!(again.delivery_id.as_deref(), Some("deleg_rec"));
    store
        .mark_subagent_delegation_delivered("deleg_rec")
        .await
        .unwrap();
    super::recovery::recover(harness.state.clone()).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(150), harness.notice_rx.recv())
            .await
            .is_err(),
        "a delivered delegation must not be re-sent"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn children_are_hidden_from_list_and_search() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let store = harness.state.sessions.store().clone();
    let child = harness
        .state
        .sessions
        .create_kind("m", "system".to_string(), "subagent")
        .await
        .unwrap();
    assert!(child.is_subagent());
    child
        .push_message(&store, "user", "unique-subagent-keyword")
        .await
        .unwrap();
    let listed = store.list_sessions(50, true).await.unwrap();
    assert!(
        listed.iter().all(|row| row.id != child.id),
        "{} sessions listed",
        listed.len()
    );
    let hits = store
        .search_messages(
            "unique-subagent-keyword",
            20,
            crate::store::SearchOptions::default(),
        )
        .await
        .unwrap();
    assert!(
        hits.iter().all(|hit| hit.session_id != child.id),
        "{hits:?}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn summary_budget_spills_the_full_text() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |config| {
        config.context_window = 8_000;
        config.delegation.max_summary_chars = 24_000;
    })
    .await;
    let summary = "line\n".repeat(10_000);
    let mut results = vec![result("sa-0-budget", Some(&summary))];
    apply_summary_budget(
        &mut results,
        &harness.session,
        &harness.state.paths,
        8_000,
        None,
        24_000,
    );
    let result = &results[0];
    assert!(result.summary_truncated, "{result:?}");
    let path = result.summary_full_path.clone().expect("spill path");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), summary);
    let text = result.summary.as_deref().unwrap();
    assert!(text.contains("[... middle omitted ...]"), "{text}");
    assert!(text.contains("read_file"), "{text}");
    assert!(text.contains("offset="), "{text}");
    assert!(text.contains("SUMMARY TRUNCATED"), "{text}");
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blocked_tools_are_excluded_and_reviews_are_skipped() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    // A child's surface is the parent's minus the blocked list.
    let excluded = BLOCKED_TOOLS.to_vec();
    let definitions = crate::tools::definitions_for(None, &excluded).unwrap();
    let names = definitions
        .iter()
        .map(|tool| tool.function.name.as_str())
        .collect::<Vec<_>>();
    for blocked in BLOCKED_TOOLS {
        assert!(!names.contains(&blocked), "{blocked} leaked: {names:?}");
    }
    assert!(names.contains(&"terminal"));

    // A subagent session never starts a background review, even when the
    // cadence is due; its counters stay untouched.
    let child = harness
        .state
        .sessions
        .create_kind("m", "system".to_string(), "subagent")
        .await
        .unwrap();
    let (events, _rx) = crate::turn::turn_events();
    let ctx = crate::turn_loop::TurnContext {
        state: harness.state.clone(),
        session: child.clone(),
        turn_id: "turn".to_string(),
        input: crate::turn::TurnInput::text("hello"),
        admission_id: None,
        cancel: tokio_util::sync::CancellationToken::new(),
        cancel_reason: std::sync::Arc::new(std::sync::Mutex::new(None)),
        events,
        clarify_available: false,
        options: crate::turn_loop::TurnOptions::default(),
        notice: false,
    };
    let mut state = TurnState::new("turn".to_string(), None, 4);
    state.tool_iterations = 100;
    let outcome = TurnOutcome {
        status: TurnStatus::Completed,
        exit_reason: TurnExitReason::Completed,
        final_response: Some("done".to_string()),
        message_id: None,
        usage: Default::default(),
        estimated_cost_usd: 0.0,
        iterations: 1,
    };
    crate::review::maybe_spawn(&ctx, &state, &outcome);
    assert!(!child.review_running());
    assert_eq!(child.review_counters(), (0, 0));
    harness.cleanup();
}

fn result(subagent_id: &str, summary: Option<&str>) -> SubagentResult {
    SubagentResult {
        task_index: 0,
        subagent_id: subagent_id.to_string(),
        session_id: "child".to_string(),
        status: "completed".to_string(),
        exit_reason: "completed".to_string(),
        truncated: false,
        summary: summary.map(str::to_string),
        error: None,
        api_calls: 1,
        duration_seconds: 1.0,
        model: "m".to_string(),
        tokens: SubagentTokens::default(),
        cost_usd: 0.0,
        summary_truncated: false,
        summary_full_path: None,
        missed_steer: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notice_watch_tags_only_notice_turns() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let notice_events = harness.session.notice_events().subscribe();
    tokio::spawn(crate::daemon::wire_forward_notice(
        harness.session.id.clone(),
        notice_events,
        tx,
    ));
    let (events, _stream) = crate::turn::turn_events();
    let context = |notice: bool| crate::turn_loop::TurnContext {
        state: harness.state.clone(),
        session: harness.session.clone(),
        turn_id: "turn-notice".to_string(),
        input: crate::turn::TurnInput::text("x"),
        admission_id: None,
        cancel: tokio_util::sync::CancellationToken::new(),
        cancel_reason: std::sync::Arc::new(std::sync::Mutex::new(None)),
        events: events.clone(),
        clarify_available: false,
        options: crate::turn_loop::TurnOptions::default(),
        notice,
    };
    crate::turn_loop::emit(
        &context(true),
        crate::turn::TurnEvent::Text {
            turn_id: "turn-notice".to_string(),
            text: "subagent says hi".to_string(),
        },
    );
    let message = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("notice event reaches the wire")
        .expect("wire channel open");
    match message {
        crate::protocol::WireMsg::Event { event, data } => {
            assert_eq!(event, "text.delta");
            assert_eq!(data["notice"], true, "{data}");
            assert_eq!(data["session_id"], harness.session.id.as_str());
            assert_eq!(data["text"], "subagent says hi");
        }
        other => panic!("unexpected wire message: {other:?}"),
    }
    // A normal turn's events must not leak into the notice hub.
    crate::turn_loop::emit(
        &context(false),
        crate::turn::TurnEvent::Text {
            turn_id: "turn-user".to_string(),
            text: "user turn".to_string(),
        },
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(150), rx.recv())
            .await
            .is_err(),
        "a foreground turn must not appear as a background result"
    );
    harness.cleanup();
}

/// A child that answers only after `delay`, reporting when it received the
/// request so a test can act strictly during the provider call.
async fn spawn_delayed(
    body: String,
    delay: Duration,
) -> (u16, tokio::sync::mpsc::UnboundedReceiver<()>) {
    use tokio::io::AsyncWriteExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        let _ = crate::turn_loop::test_support::read_request(&mut socket).await;
        let _ = tx.send(());
        tokio::time::sleep(delay).await;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = socket.write_all(response.as_bytes()).await;
        let _ = socket.flush().await;
    });
    (port, rx)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn steer_then_stop_interrupts_the_child_and_reports_missed_steering() {
    let (port, mut request_seen) =
        spawn_delayed(text_stream("late answer"), Duration::from_secs(10)).await;
    let mut harness = harness(port, |_| {}).await;
    let runtime = harness.runtime();
    let response = super::dispatch::delegate(&runtime, json!({"goal": "slow work"})).await;
    let value: serde_json::Value = serde_json::from_str(&response).unwrap();
    let subagent_id = value["subagent_ids"][0].as_str().unwrap().to_string();
    // Wait until the child is inside its provider call: a steering message
    // queued before the first round boundary would be applied, not missed.
    tokio::time::timeout(Duration::from_secs(10), request_seen.recv())
        .await
        .expect("child reached the provider")
        .expect("request channel open");

    let steered: serde_json::Value = serde_json::from_str(
        &super::dispatch::delegate(
            &runtime,
            json!({"action": "steer", "subagent_id": subagent_id.clone(), "message": "use plan B"}),
        )
        .await,
    )
    .unwrap();
    assert_eq!(steered["status"], "queued", "{steered}");
    let stopped = super::dispatch::delegate(
        &runtime,
        json!({"action": "stop", "subagent_id": subagent_id}),
    )
    .await;
    assert!(stopped.contains("interrupt_requested"), "{stopped}");
    let notice = next_notice(&mut harness).await;
    assert!(
        notice.text.contains("status=interrupted"),
        "{}",
        notice.text
    );
    assert!(notice.text.contains("use plan B"), "{}", notice.text);
    assert!(
        wait_for(|| harness.state.subagents.list(&harness.session.id).is_empty()).await,
        "the finished child must leave the registry"
    );
    harness.cleanup();
}
