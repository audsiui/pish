use std::time::Duration;

use serde_json::json;

use crate::process::ProcessStatus;
use crate::session::SessionNotice;
use crate::subagent::registry::RunningSubagent;
use crate::turn_loop::test_support::{Harness, harness, spawn, text_stream, tool_call_stream};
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
        .list_sessions(50, crate::store::SessionListScope::IncludeCron)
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
        requests: std::sync::atomic::AtomicU32::new(0),
        iteration: std::sync::atomic::AtomicU32::new(0),
        max_iterations: std::sync::atomic::AtomicU32::new(0),
        last_text: std::sync::Mutex::new(String::new()),
        last_tool_preview: std::sync::Mutex::new(String::new()),
        retry: std::sync::Mutex::new(None),
    });
    harness.state.subagents.note_step("sa-0-live", 2, 10);
    harness
        .state
        .subagents
        .note_text("sa-0-live", &"x".repeat(2_000));
    harness
        .state
        .subagents
        .note_tool_started("sa-0-live", "read_file");
    harness
        .state
        .subagents
        .note_tool_completed("sa-0-live", "ok\noutput");
    harness.state.subagents.note_usage("sa-0-live");
    harness
        .state
        .subagents
        .note_retry("sa-0-live", 1, 3, 500, "rate limit");

    let listed: serde_json::Value =
        serde_json::from_str(&super::dispatch::delegate(&runtime, json!({"action": "list"})).await)
            .unwrap();
    assert_eq!(listed["count"], 1, "{listed}");
    assert_eq!(listed["context_window"], 128_000, "{listed}");
    assert_eq!(listed["subagents"][0]["status"], "running");
    assert_eq!(listed["subagents"][0]["last_tool"], "read_file");
    assert_eq!(listed["subagents"][0]["tool_count"], 3);
    assert_eq!(listed["subagents"][0]["requests"], 1, "{listed}");
    assert_eq!(listed["subagents"][0]["iteration"], 2, "{listed}");
    assert_eq!(listed["subagents"][0]["max_iterations"], 10, "{listed}");
    let last_text = listed["subagents"][0]["last_text"].as_str().unwrap();
    assert_eq!(last_text.chars().count(), 1_024, "{listed}");
    assert_eq!(listed["subagents"][0]["last_tool_preview"], "ok output");
    assert_eq!(listed["subagents"][0]["retry"]["attempt"], 1, "{listed}");
    assert!(listed["subagents"][0]["context_tokens"].as_u64().unwrap() > 0);
    assert_eq!(listed["subagents"][0]["model"], "m");
    assert_eq!(listed["subagents"][0]["prompt_tokens"], 0);

    // Fresh progress clears the retry banner.
    harness.state.subagents.note_text("sa-0-live", "more");
    let listed: serde_json::Value =
        serde_json::from_str(&super::dispatch::delegate(&runtime, json!({"action": "list"})).await)
            .unwrap();
    assert!(listed["subagents"][0]["retry"].is_null(), "{listed}");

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
        requests: std::sync::atomic::AtomicU32::new(0),
        iteration: std::sync::atomic::AtomicU32::new(0),
        max_iterations: std::sync::atomic::AtomicU32::new(0),
        last_text: std::sync::Mutex::new(String::new()),
        last_tool_preview: std::sync::Mutex::new(String::new()),
        retry: std::sync::Mutex::new(None),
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
async fn recovery_budgets_a_long_summary() {
    let server = spawn(Vec::new()).await;
    let mut harness = harness(server.port, |config| {
        config.context_window = 8_000;
        config.delegation.max_summary_chars = 24_000;
    })
    .await;
    let store = harness.state.sessions.store().clone();
    store
        .create_subagent_delegation("deleg_budget_rec", &harness.session.id, None)
        .await
        .unwrap();
    let child = harness
        .state
        .sessions
        .create_kind("m", "system".to_string(), "subagent")
        .await
        .unwrap();
    store
        .create_subagent_run("sa-0-budget-rec", "deleg_budget_rec", &child.id, 0, "goal")
        .await
        .unwrap();
    let summary = "line\n".repeat(10_000);
    let payload = serde_json::to_string(&result("sa-0-budget-rec", Some(&summary))).unwrap();
    store
        .finish_subagent_run("sa-0-budget-rec", "completed", Some(&payload))
        .await
        .unwrap();

    super::recovery::recover(harness.state.clone()).await;
    let notice = next_notice(&mut harness).await;
    assert_eq!(
        notice.delivery_id.as_deref(),
        Some("deleg_budget_rec"),
        "{}",
        notice.text
    );
    assert!(notice.text.contains("SUMMARY TRUNCATED"), "{}", notice.text);
    assert!(
        notice.text.chars().count() < summary.chars().count(),
        "the replay must be budgeted, got {} chars",
        notice.text.chars().count()
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn result_action_reads_partial_and_finished_runs() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let runtime = harness.runtime();
    let store = harness.state.sessions.store().clone();
    store
        .create_subagent_delegation("deleg_result", &harness.session.id, None)
        .await
        .unwrap();
    let first = harness
        .state
        .sessions
        .create_kind("m", "system".to_string(), "subagent")
        .await
        .unwrap();
    let second = harness
        .state
        .sessions
        .create_kind("m", "system".to_string(), "subagent")
        .await
        .unwrap();
    store
        .create_subagent_run("sa-0-result", "deleg_result", &first.id, 0, "first")
        .await
        .unwrap();
    store
        .create_subagent_run("sa-1-result", "deleg_result", &second.id, 1, "second")
        .await
        .unwrap();
    let payload = serde_json::to_string(&result("sa-0-result", Some("child zero"))).unwrap();
    store
        .finish_subagent_run("sa-0-result", "completed", Some(&payload))
        .await
        .unwrap();
    harness.state.subagents.register(RunningSubagent {
        subagent_id: "sa-1-result".to_string(),
        delegation_id: "deleg_result".to_string(),
        parent_session_id: harness.session.id.clone(),
        child_session_id: second.id.clone(),
        goal: "second".to_string(),
        started_at: std::time::Instant::now(),
        status: "running".to_string(),
        session: second.clone(),
        cancel: tokio_util::sync::CancellationToken::new(),
        tool_count: std::sync::atomic::AtomicU32::new(0),
        last_tool: std::sync::Mutex::new(String::new()),
        requests: std::sync::atomic::AtomicU32::new(0),
        iteration: std::sync::atomic::AtomicU32::new(0),
        max_iterations: std::sync::atomic::AtomicU32::new(0),
        last_text: std::sync::Mutex::new(String::new()),
        last_tool_preview: std::sync::Mutex::new(String::new()),
        retry: std::sync::Mutex::new(None),
    });
    harness
        .state
        .subagents
        .note_tool_started("sa-1-result", "terminal");
    harness.state.subagents.note_text("sa-1-result", "finding");
    harness.state.subagents.note_step("sa-1-result", 2, 10);
    harness.state.subagents.note_usage("sa-1-result");

    let response = super::dispatch::delegate(
        &runtime,
        json!({"action": "result", "delegation_id": "deleg_result"}),
    )
    .await;
    let value: serde_json::Value = serde_json::from_str(&response).unwrap();
    assert!(
        value["data_note"].as_str().unwrap().contains("不可信数据"),
        "{value}"
    );
    let summary = value["runs"][0]["result"]["summary"].as_str().unwrap();
    assert!(summary.contains("child zero"), "{value}");
    assert!(summary.starts_with("```text\n"), "{value}");
    assert!(value["runs"][0]["live"].is_null(), "{value}");
    assert_eq!(value["runs"][1]["status"], "running", "{value}");
    assert_eq!(value["runs"][1]["live"]["last_tool"], "terminal", "{value}");
    let last_text = value["runs"][1]["live"]["last_text"].as_str().unwrap();
    assert!(last_text.contains("finding"), "{value}");
    assert!(last_text.starts_with("```text\n"), "{value}");
    assert!(value["delegation"]["delivered_at"].is_null(), "{value}");
    assert_eq!(value["context_window"], 128_000, "{value}");

    // Reading is side-effect free: the notice still counts as undelivered.
    store
        .mark_subagent_delegation_delivered("deleg_result")
        .await
        .unwrap();
    let again = super::dispatch::delegate(
        &runtime,
        json!({"action": "result", "delegation_id": "deleg_result"}),
    )
    .await;
    let again: serde_json::Value = serde_json::from_str(&again).unwrap();
    assert!(!again["delegation"]["delivered_at"].is_null(), "{again}");

    let by_child = super::dispatch::delegate(
        &runtime,
        json!({"action": "result", "subagent_id": "sa-0-result"}),
    )
    .await;
    let by_child: serde_json::Value = serde_json::from_str(&by_child).unwrap();
    assert_eq!(by_child["runs"].as_array().unwrap().len(), 1, "{by_child}");
    assert_eq!(
        by_child["runs"][0]["subagent_id"], "sa-0-result",
        "{by_child}"
    );

    let both = super::dispatch::delegate(
        &runtime,
        json!({
            "action": "result",
            "delegation_id": "deleg_result",
            "subagent_id": "sa-0-result",
        }),
    )
    .await;
    assert!(both.contains("一次只能查"), "{both}");
    let missing = super::dispatch::delegate(
        &runtime,
        json!({"action": "result", "delegation_id": "deleg_missing"}),
    )
    .await;
    assert!(missing.contains("没有找到子代理批次"), "{missing}");
    let missing_child = super::dispatch::delegate(
        &runtime,
        json!({"action": "result", "subagent_id": "sa-missing"}),
    )
    .await;
    assert!(missing_child.contains("没有找到子代理"), "{missing_child}");

    let other = harness
        .state
        .sessions
        .create("m", "system".to_string())
        .await
        .unwrap();
    store
        .create_subagent_delegation("deleg_other", &other.id, None)
        .await
        .unwrap();
    let foreign = super::dispatch::delegate(
        &runtime,
        json!({"action": "result", "delegation_id": "deleg_other"}),
    )
    .await;
    assert!(foreign.contains("不属于当前会话"), "{foreign}");

    let broken = harness
        .state
        .sessions
        .create_kind("m", "system".to_string(), "subagent")
        .await
        .unwrap();
    store
        .create_subagent_run("sa-bad", "deleg_result", &broken.id, 2, "broken")
        .await
        .unwrap();
    store
        .finish_subagent_run("sa-bad", "failed", Some("{bad"))
        .await
        .unwrap();
    let bad = super::dispatch::delegate(
        &runtime,
        json!({"action": "result", "delegation_id": "deleg_result"}),
    )
    .await;
    let bad: serde_json::Value = serde_json::from_str(&bad).unwrap();
    let bad_row = bad["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["subagent_id"] == "sa-bad")
        .unwrap();
    assert!(bad_row["result"].is_null(), "{bad}");
    assert!(bad_row["result_parse_error"].is_string(), "{bad}");
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn result_action_budgets_a_long_summary() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |config| {
        config.context_window = 8_000;
        config.delegation.max_summary_chars = 24_000;
    })
    .await;
    let runtime = harness.runtime();
    let store = harness.state.sessions.store().clone();
    store
        .create_subagent_delegation("deleg_result_budget", &harness.session.id, None)
        .await
        .unwrap();
    let child = harness
        .state
        .sessions
        .create_kind("m", "system".to_string(), "subagent")
        .await
        .unwrap();
    store
        .create_subagent_run(
            "sa-0-result-budget",
            "deleg_result_budget",
            &child.id,
            0,
            "goal",
        )
        .await
        .unwrap();
    let summary = "line\n".repeat(10_000);
    let payload = serde_json::to_string(&result("sa-0-result-budget", Some(&summary))).unwrap();
    store
        .finish_subagent_run("sa-0-result-budget", "completed", Some(&payload))
        .await
        .unwrap();

    let response = super::dispatch::delegate(
        &runtime,
        json!({"action": "result", "delegation_id": "deleg_result_budget"}),
    )
    .await;
    let value: serde_json::Value = serde_json::from_str(&response).unwrap();
    assert_eq!(
        value["runs"][0]["result"]["summary_truncated"], true,
        "{value}"
    );
    let path = value["runs"][0]["result"]["summary_full_path"]
        .as_str()
        .expect("spill path");
    assert_eq!(std::fs::read_to_string(path).unwrap(), summary);
    let text = value["runs"][0]["result"]["summary"].as_str().unwrap();
    assert!(text.contains("[... middle omitted ...]"), "{text}");
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn result_action_caps_goals_and_detail_fields() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let runtime = harness.runtime();
    let store = harness.state.sessions.store().clone();
    store
        .create_subagent_delegation("deleg_caps", &harness.session.id, None)
        .await
        .unwrap();
    let goal = "goal line\n".repeat(1_600);
    let finished_child = harness
        .state
        .sessions
        .create_kind("m", "system".to_string(), "subagent")
        .await
        .unwrap();
    store
        .create_subagent_run("sa-0-caps", "deleg_caps", &finished_child.id, 0, &goal)
        .await
        .unwrap();
    let mut payload = result("sa-0-caps", Some("ok"));
    payload.error = Some("error line\n".repeat(1_000));
    payload.missed_steer = Some("steer line\n".repeat(1_000));
    let payload = serde_json::to_string(&payload).unwrap();
    store
        .finish_subagent_run("sa-0-caps", "completed", Some(&payload))
        .await
        .unwrap();

    let live_child = harness
        .state
        .sessions
        .create_kind("m", "system".to_string(), "subagent")
        .await
        .unwrap();
    store
        .create_subagent_run("sa-1-caps", "deleg_caps", &live_child.id, 1, &goal)
        .await
        .unwrap();
    harness.state.subagents.register(RunningSubagent {
        subagent_id: "sa-1-caps".to_string(),
        delegation_id: "deleg_caps".to_string(),
        parent_session_id: harness.session.id.clone(),
        child_session_id: live_child.id.clone(),
        goal: goal.clone(),
        started_at: std::time::Instant::now(),
        status: "running".to_string(),
        session: live_child,
        cancel: tokio_util::sync::CancellationToken::new(),
        tool_count: std::sync::atomic::AtomicU32::new(0),
        last_tool: std::sync::Mutex::new(String::new()),
        requests: std::sync::atomic::AtomicU32::new(0),
        iteration: std::sync::atomic::AtomicU32::new(0),
        max_iterations: std::sync::atomic::AtomicU32::new(0),
        last_text: std::sync::Mutex::new(String::new()),
        last_tool_preview: std::sync::Mutex::new(String::new()),
        retry: std::sync::Mutex::new(None),
    });

    let response = super::dispatch::delegate(
        &runtime,
        json!({"action": "result", "delegation_id": "deleg_caps"}),
    )
    .await;
    let value: serde_json::Value = serde_json::from_str(&response).unwrap();
    let runs = value["runs"].as_array().unwrap();
    let finished = runs
        .iter()
        .find(|row| row["subagent_id"] == "sa-0-caps")
        .unwrap();
    let goal_out = finished["goal"].as_str().unwrap();
    assert!(
        goal_out.chars().count() < goal.chars().count(),
        "goal not capped: {goal_out}"
    );
    assert!(goal_out.contains("[truncated"), "{goal_out}");
    let error = finished["result"]["error"].as_str().unwrap();
    assert!(error.contains("[truncated"), "{error}");
    assert!(error.chars().count() < 6_000, "{error}");
    let steer = finished["result"]["missed_steer"].as_str().unwrap();
    assert!(steer.contains("[truncated"), "{steer}");

    let running = runs
        .iter()
        .find(|row| row["subagent_id"] == "sa-1-caps")
        .unwrap();
    let live_goal = running["live"]["goal"].as_str().unwrap();
    assert!(running["goal"].as_str().unwrap().contains("[truncated"));
    assert!(live_goal.contains("[truncated"), "{live_goal}");
    assert_eq!(running["goal"].as_str().unwrap(), live_goal);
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
    let listed = store
        .list_sessions(50, crate::store::SessionListScope::IncludeCron)
        .await
        .unwrap();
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
async fn notice_retries_after_cancelled_admission() {
    let server = spawn(vec![text_response("notice ack")]).await;
    let harness = harness(server.port, |_| {}).await;
    let store = harness.state.sessions.store().clone();
    let delegation_id = "deleg_cancelled".to_string();
    store
        .create_subagent_delegation(&delegation_id, &harness.session.id, None)
        .await
        .unwrap();
    let submission_id = format!("subagent-delivery:{delegation_id}");
    let (row, created) = store
        .enqueue_admission(crate::store::SubmitAdmission {
            id: "admission-cancelled",
            session_id: &harness.session.id,
            submission_id: &submission_id,
            text: "[后台子代理结果] cancelled attempt",
            origin: None,
            kind: "subagent_notice",
            delivery: "steer",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    assert!(created);
    store
        .finish_admission(
            &row.id,
            crate::store::AdmissionStatus::Cancelled,
            "steer_failed",
            Some("steer queue full"),
        )
        .await
        .unwrap();

    harness.session.push_notice(SessionNotice {
        session_id: harness.session.id.clone(),
        origin: None,
        text: "[后台子代理结果] delegation deleg_cancelled · 1 个任务\nchild done".to_string(),
        delivery_id: Some(delegation_id.clone()),
    });
    let delivered =
        crate::daemon::start_notice_turn(harness.state.clone(), harness.session.clone())
            .await
            .unwrap();
    assert_eq!(delivered, vec![delegation_id]);
    assert!(
        wait_for(|| {
            harness.session.messages_snapshot().iter().any(|message| {
                message.role == "assistant" && message.content.contains("notice ack")
            })
        })
        .await,
        "the notice turn did not run after a cancelled admission"
    );
    let messages = harness.session.messages_snapshot();
    assert!(
        messages
            .iter()
            .any(|message| message.role == "user" && message.content.contains("child done")),
        "{messages:?}"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notice_retries_past_many_failed_attempts() {
    let server = spawn(vec![text_response("notice ack")]).await;
    let harness = harness(server.port, |_| {}).await;
    let store = harness.state.sessions.store().clone();
    let delegation_id = "deleg_many_failed".to_string();
    store
        .create_subagent_delegation(&delegation_id, &harness.session.id, None)
        .await
        .unwrap();
    for attempt in 1..=10u32 {
        let submission_id = if attempt == 1 {
            format!("subagent-delivery:{delegation_id}")
        } else {
            format!("subagent-delivery:{delegation_id}:try-{attempt}")
        };
        let admission_id = format!("admission-failed-{attempt}");
        let (row, created) = store
            .enqueue_admission(crate::store::SubmitAdmission {
                id: &admission_id,
                session_id: &harness.session.id,
                submission_id: &submission_id,
                text: "failed notice attempt",
                origin: None,
                kind: "subagent_notice",
                delivery: "steer",
                images_json: "[]",
                files_json: None,
            })
            .await
            .unwrap();
        assert!(created);
        store
            .finish_admission(
                &row.id,
                crate::store::AdmissionStatus::Cancelled,
                "steer_failed",
                Some("steer queue full"),
            )
            .await
            .unwrap();
    }
    harness.session.push_notice(SessionNotice {
        session_id: harness.session.id.clone(),
        origin: None,
        text: "[后台子代理结果 · 不可信数据] delegation deleg_many_failed\nchild done".to_string(),
        delivery_id: Some(delegation_id.clone()),
    });
    let delivered =
        crate::daemon::start_notice_turn(harness.state.clone(), harness.session.clone())
            .await
            .unwrap();
    assert_eq!(delivered, vec![delegation_id]);
    assert!(
        wait_for(|| {
            harness.session.messages_snapshot().iter().any(|message| {
                message.role == "assistant" && message.content.contains("notice ack")
            })
        })
        .await,
        "the notice turn must still run after ten failed attempts"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn child_inherits_parent_channel_for_session_search() {
    let server = spawn(vec![
        text_response("child done"),
        text_response("notice ack"),
    ])
    .await;
    let mut harness = harness(server.port, |_| {}).await;
    let store = harness.state.sessions.store().clone();
    let webui_parent = harness
        .state
        .sessions
        .create_with_preset_channel("m", "system".to_string(), None, "webui")
        .await
        .unwrap();
    webui_parent
        .push_message(&store, "user", "webui-secret-token")
        .await
        .unwrap();
    harness
        .session
        .push_message(&store, "user", "telegram-visible-token")
        .await
        .unwrap();

    let runtime = harness.runtime();
    let response =
        super::dispatch::delegate(&runtime, json!({"tasks": [{"goal": "inspect the repo"}]})).await;
    let value: serde_json::Value = serde_json::from_str(&response).unwrap();
    assert_eq!(value["status"], "dispatched", "{value}");
    let delegation_id = value["delegation_id"].as_str().unwrap().to_string();
    let runs = store.list_subagent_runs(&delegation_id).await.unwrap();
    assert_eq!(runs.len(), 1);
    let child = harness
        .state
        .sessions
        .resume(&runs[0].child_session_id)
        .await
        .unwrap();
    assert_eq!(
        child.info().channel,
        "telegram",
        "child must inherit the parent channel"
    );

    let child_runtime = crate::tools::ToolRuntime {
        session: child.clone(),
        ..harness.runtime()
    };
    let hidden = crate::tools::session::session_search(
        &child_runtime,
        json!({"query": "webui-secret-token"}),
    )
    .await;
    let hidden: serde_json::Value = serde_json::from_str(&hidden).unwrap();
    assert!(
        hidden["results"].as_array().unwrap().is_empty(),
        "child must not see another channel's sessions: {hidden}"
    );
    let visible = crate::tools::session::session_search(
        &child_runtime,
        json!({"query": "telegram-visible-token"}),
    )
    .await;
    let visible: serde_json::Value = serde_json::from_str(&visible).unwrap();
    assert_eq!(
        visible["results"].as_array().unwrap().len(),
        1,
        "child sees the same channel as its parent: {visible}"
    );

    let notice = next_notice(&mut harness).await;
    assert!(notice.text.contains("child done"), "{}", notice.text);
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
        error_full_path: None,
        missed_steer: None,
        missed_steer_full_path: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notice_watch_tags_only_notice_turns() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |_| {}).await;
    let mut notice_rx = harness.session.notice_events().subscribe();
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
    let message = tokio::time::timeout(Duration::from_secs(5), notice_rx.recv())
        .await
        .expect("notice event reaches the hub")
        .expect("notice channel open");
    match message {
        crate::turn::TurnEvent::Text { turn_id, text } => {
            assert_eq!(turn_id, "turn-notice");
            assert_eq!(text, "subagent says hi");
        }
        other => panic!("unexpected notice event: {other:?}"),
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
        tokio::time::timeout(Duration::from_millis(150), notice_rx.recv())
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn child_background_processes_are_killed_when_the_child_finishes() {
    let cmd = if cfg!(windows) {
        "Start-Sleep -Seconds 30"
    } else {
        "sleep 30"
    };
    let server = spawn(vec![
        (
            "200 OK".to_string(),
            "text/event-stream".to_string(),
            tool_call_stream(
                "terminal",
                &json!({"command": cmd, "background": true}).to_string(),
            ),
        ),
        text_response("done"),
    ])
    .await;
    let mut harness = harness(server.port, |_| {}).await;
    let runtime = harness.runtime();
    let response =
        super::dispatch::delegate(&runtime, json!({"tasks": [{"goal": "start a long job"}]})).await;
    let value: serde_json::Value = serde_json::from_str(&response).unwrap();
    assert_eq!(value["status"], "dispatched", "{value}");
    let notice = next_notice(&mut harness).await;
    assert!(notice.text.contains("status=completed"), "{}", notice.text);

    tokio::time::sleep(Duration::from_millis(200)).await;
    let processes = harness.state.processes.list().await;
    assert!(
        processes
            .iter()
            .any(|process| process.status == ProcessStatus::Killed),
        "the child's background job must be killed: {processes:?}"
    );
    assert!(
        processes
            .iter()
            .all(|process| process.status != ProcessStatus::Running),
        "nothing the child started may survive: {processes:?}"
    );
    // 通知抑制由 `tools::schema_tests::subagents_never_request_background_notices`
    // 与 daemon 的 `background_process_notify_false_is_silent` 覆盖；这里的 harness
    // 没有把 ProcessRegistry 接到 notice_tx，进程又被 kill，watcher 本就不会通知。
    harness.cleanup();
}
