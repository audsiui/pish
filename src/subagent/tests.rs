use std::time::Duration;

use serde_json::json;

use crate::process::ProcessStatus;
use crate::session::SessionNotice;
use crate::subagent::registry::RunningSubagent;
use crate::turn_loop::test_support::{
    Harness, harness, harness_at_dir, spawn, text_stream, tool_call_stream, unauthorized,
};
use crate::turn_loop::{TurnExitReason, TurnOutcome, TurnState, TurnStatus};

use super::result::{apply_summary_budget, apply_summary_budget_shared};
use super::{BLOCKED_TOOLS, SubagentResult, SubagentTokens};

const DISPATCH_GATE_MARKER: &str = "__test_dispatch_gate__";

#[derive(Clone)]
struct DispatchGate {
    tx: tokio::sync::mpsc::UnboundedSender<String>,
    release: std::sync::Arc<tokio::sync::Notify>,
}

static DISPATCH_GATE: std::sync::Mutex<Option<DispatchGate>> = std::sync::Mutex::new(None);

/// Test-side handle for pausing a marked dispatch at one of its creation
/// milestones; dropping it uninstalls the gate.
pub(crate) struct DispatchGateHandle {
    pub(crate) rx: tokio::sync::mpsc::UnboundedReceiver<String>,
    pub(crate) release: std::sync::Arc<tokio::sync::Notify>,
}

impl Drop for DispatchGateHandle {
    fn drop(&mut self) {
        *DISPATCH_GATE.lock().expect("lock poisoned") = None;
    }
}

pub(crate) fn install_dispatch_gate() -> DispatchGateHandle {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let release = std::sync::Arc::new(tokio::sync::Notify::new());
    *DISPATCH_GATE.lock().expect("lock poisoned") = Some(DispatchGate {
        tx,
        release: release.clone(),
    });
    DispatchGateHandle { rx, release }
}

/// Called by `dispatch_managed` under `#[cfg(test)]` right after each durable
/// write. Only goals carrying the marker pause, so concurrent tests are
/// unaffected.
pub(crate) async fn dispatch_test_gate(goal: &str, point: &str, detail: &str) {
    if !goal.starts_with(DISPATCH_GATE_MARKER) {
        return;
    }
    let gate = DISPATCH_GATE.lock().expect("lock poisoned").clone();
    let Some(gate) = gate else {
        return;
    };
    let _ = gate.tx.send(format!("{point}:{detail}"));
    gate.release.notified().await;
}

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

async fn wait_until<F, Fut>(label: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if check().await {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {label}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Wait for a marked dispatch to reach `target`, then drop the tool future
/// mid-dispatch (the same way turn cancellation or the batch's outer timeout
/// does) and let the managed task run its rollback. Returns every milestone
/// event observed before the drop.
async fn cancel_dispatch_at(
    harness: &Harness,
    gate: &mut DispatchGateHandle,
    target: &str,
) -> Vec<String> {
    let runtime = harness.runtime();
    let mut task = tokio::spawn(async move {
        super::dispatch::delegate(&runtime, json!({"goal": DISPATCH_GATE_MARKER})).await
    });
    let mut events = Vec::new();
    let reached = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let Some(event) = gate.rx.recv().await else {
                return false;
            };
            events.push(event.clone());
            if event.starts_with(target) {
                task.abort();
                let _ = (&mut task).await;
                gate.release.notify_one();
                return true;
            }
            gate.release.notify_one();
        }
    })
    .await
    .unwrap_or(false);
    assert!(reached, "dispatch did not pause at {target}: {events:?}");
    events
}

/// Poll until the cancelled dispatch left no delegation, run, child session,
/// cache entry, registry entry or held permit behind.
async fn wait_for_dispatch_rollback(harness: &Harness) {
    let store = harness.state.sessions.store().clone();
    let parent_id = harness.session.id.clone();
    wait_until("cancelled dispatch rollback", || async {
        let delegations = store.list_subagent_delegations(&parent_id).await.unwrap();
        let runs = store
            .list_subagent_runs_for_parent(&parent_id)
            .await
            .unwrap();
        let live = harness.state.subagents.list(&parent_id);
        let permits_free = harness.state.subagents.try_acquire_each(1).is_ok();
        delegations.is_empty()
            && runs.is_empty()
            && live.is_empty()
            && permits_free
            && harness.state.sessions.cached_len() == 1
            && store.session_count().await.unwrap() == 1
    })
    .await;
}

async fn seed_delegation(
    state: &std::sync::Arc<crate::daemon::AppState>,
    parent_id: &str,
    id: &str,
) {
    state
        .sessions
        .store()
        .create_subagent_delegation(id, parent_id, None)
        .await
        .unwrap();
}

async fn seed_finished_run(
    state: &std::sync::Arc<crate::daemon::AppState>,
    delegation_id: &str,
    subagent_id: &str,
    task_index: usize,
    summary: &str,
) {
    let store = state.sessions.store();
    let child = state
        .sessions
        .create_kind("m", "system".to_string(), "subagent")
        .await
        .unwrap();
    store
        .create_subagent_run(
            subagent_id,
            delegation_id,
            &child.id,
            task_index as i64,
            "goal",
        )
        .await
        .unwrap();
    let payload = result_payload(subagent_id, task_index, summary);
    store
        .finish_subagent_run(subagent_id, "completed", Some(&payload))
        .await
        .unwrap();
}

fn result_payload(subagent_id: &str, task_index: usize, summary: &str) -> String {
    let mut payload = result(subagent_id, Some(summary));
    payload.task_index = task_index;
    serde_json::to_string(&payload).unwrap()
}

fn harness_runtime(
    state: &std::sync::Arc<crate::daemon::AppState>,
    session: &std::sync::Arc<crate::session::Session>,
) -> crate::tools::ToolRuntime {
    crate::tools::ToolRuntime {
        paths: state.paths.clone(),
        workspace: session.workspace(),
        store: state.sessions.store().clone(),
        session: session.clone(),
        state: state.clone(),
        excluded_tools: Vec::new(),
        origin: None,
        cancel: tokio_util::sync::CancellationToken::new(),
        processes: state.processes.clone(),
        file_sender: None,
        cron: state.cron.clone(),
        vision: None,
        pending_images: std::sync::Mutex::new(Vec::new()),
        pending_files: std::sync::Mutex::new(Vec::new()),
        memory_failures: std::sync::Mutex::new(0),
        activity: std::sync::Arc::new(std::sync::Mutex::new(tokio::time::Instant::now())),
        events: crate::turn::turn_events().0,
        clarify_timeout: Duration::from_secs(300),
        clarify_available: true,
    }
}

/// Fake provider that keeps child requests pending until the test explicitly
/// releases the matching goal marker. Each connection is handled concurrently,
/// so completion order is under the test's control.
struct GatedServer {
    port: u16,
    started: tokio::sync::mpsc::UnboundedReceiver<String>,
    release: tokio::sync::broadcast::Sender<String>,
}

impl GatedServer {
    fn release(&self, marker: &str) {
        let _ = self.release.send(format!("{marker}:ok"));
    }

    fn release_fail(&self, marker: &str) {
        let _ = self.release.send(format!("{marker}:fail"));
    }

    async fn wait_started(&mut self, expected: &[&str]) {
        let mut seen: Vec<String> = Vec::new();
        while seen.len() < expected.len() {
            let marker = tokio::time::timeout(Duration::from_secs(30), self.started.recv())
                .await
                .expect("subagent reached the provider in time")
                .expect("gate server channel open");
            if expected.contains(&marker.as_str()) && !seen.contains(&marker) {
                seen.push(marker);
            }
        }
    }
}

async fn spawn_gated_server(expected_connections: usize) -> GatedServer {
    use tokio::io::AsyncWriteExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (started_tx, started) = tokio::sync::mpsc::unbounded_channel();
    let (release, _) = tokio::sync::broadcast::channel::<String>(32);
    let release_accept = release.clone();
    tokio::spawn(async move {
        for _ in 0..expected_connections {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let started_tx = started_tx.clone();
            let mut release_rx = release_accept.subscribe();
            tokio::spawn(async move {
                let request = crate::turn_loop::test_support::read_request(&mut socket).await;
                let marker = [
                    "alpha-marker",
                    "beta-marker",
                    "gamma-marker",
                    "delta-marker",
                    "fail-marker",
                    "timeout-marker",
                ]
                .iter()
                .find(|marker| request.contains(**marker))
                .copied()
                .unwrap_or("unknown")
                .to_string();
                let _ = started_tx.send(marker.clone());
                let command = loop {
                    match release_rx.recv().await {
                        Ok(name) => {
                            if name
                                .strip_prefix(&marker)
                                .is_some_and(|rest| rest.starts_with(':'))
                            {
                                break name;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                    }
                };
                let response = if command.ends_with(":fail") {
                    let body = r#"{"error":{"message":"bad key","type":"invalid_request_error"}}"#;
                    format!(
                        "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                } else {
                    let body = text_stream(&format!("{marker} child done"));
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                };
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.flush().await;
                tokio::time::sleep(Duration::from_millis(20)).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    GatedServer {
        port,
        started,
        release,
    }
}

/// Accepts two provider connections: the first never replies (used to hold an
/// idle notice turn open for an interrupt), the second returns a successful
/// notice acknowledgement for the retry.
async fn spawn_interrupt_then_ack_server() -> (u16, tokio::sync::mpsc::UnboundedReceiver<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (started_tx, started) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        for index in 0..2 {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let started_tx = started_tx.clone();
            tokio::spawn(async move {
                let _ = crate::turn_loop::test_support::read_request(&mut socket).await;
                if index == 0 {
                    let _ = started_tx.send(());
                    let mut buf = [0u8; 64];
                    loop {
                        match socket.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(_) => {}
                        }
                    }
                }
                let body = text_stream("notice ack");
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.flush().await;
                tokio::time::sleep(Duration::from_millis(20)).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (port, started)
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
    let subagent_id = value["subagent_ids"][0].as_str().unwrap().to_string();

    let notice = next_notice(&mut harness).await;
    assert_eq!(notice.delivery_id.as_deref(), Some(subagent_id.as_str()));
    assert!(notice.text.contains(&delegation_id), "{}", notice.text);
    assert!(notice.text.contains("status=completed"), "{}", notice.text);
    assert!(notice.text.contains("child done"), "{}", notice.text);
    assert!(notice.text.contains("已结束 1/1"), "{}", notice.text);
    assert!(
        notice.text.contains("本批已全部结束（1/1）"),
        "{}",
        notice.text
    );
    // The finished child is durable but must not stay pinned in the cache:
    // `forget` only evicts an unreferenced session, so the runner has to drop
    // its own Arc and the registry's snapshot first.
    let finished_run = harness
        .state
        .sessions
        .store()
        .get_subagent_run(&subagent_id)
        .await
        .unwrap()
        .expect("finished run row");
    assert!(
        !harness
            .state
            .sessions
            .is_cached(&finished_run.child_session_id),
        "a finished child must leave the session cache"
    );
    assert_eq!(harness.state.sessions.cached_len(), 1);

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
    assert_eq!(delivered, vec![subagent_id.clone()]);
    assert!(
        wait_for(|| {
            harness.session.messages_snapshot().iter().any(|message| {
                message.role == "assistant" && message.content.contains("notice ack")
            })
        })
        .await,
        "the notice turn did not run"
    );
    let store = harness.state.sessions.store().clone();
    wait_until("notice completion marks the run delivered", || async {
        store
            .get_subagent_run(&subagent_id)
            .await
            .unwrap()
            .is_some_and(|run| run.delivered_at.is_some())
    })
    .await;
    let delegation = store
        .get_subagent_delegation(&delegation_id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        delegation.delivered_at.is_some(),
        "all runs delivered closes the delegation"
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
async fn incremental_notices_follow_completion_order_and_show_progress() {
    let mut server = spawn_gated_server(2).await;
    let mut harness = harness(server.port, |_| {}).await;
    let runtime = harness.runtime();
    let response = super::dispatch::delegate(
        &runtime,
        json!({"tasks": [{"goal": "alpha-marker"}, {"goal": "beta-marker"}]}),
    )
    .await;
    let value: serde_json::Value = serde_json::from_str(&response).unwrap();
    assert_eq!(value["status"], "dispatched", "{value}");
    let delegation_id = value["delegation_id"].as_str().unwrap().to_string();
    let subagent_ids = value["subagent_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(subagent_ids.len(), 2, "{value}");
    let alpha_id = subagent_ids[0].clone();
    let beta_id = subagent_ids[1].clone();

    server.wait_started(&["alpha-marker", "beta-marker"]).await;
    assert!(
        harness.notice_rx.try_recv().is_err(),
        "no notice may arrive while both children are still running"
    );

    // Task 2 finishes first while task 1 is still blocked in the provider.
    server.release("beta-marker");
    let first = next_notice(&mut harness).await;
    assert_eq!(first.delivery_id.as_deref(), Some(beta_id.as_str()));
    assert!(
        first.text.contains("beta-marker child done"),
        "{}",
        first.text
    );
    assert!(
        !first.text.contains("alpha-marker child done"),
        "alpha has not finished yet: {}",
        first.text
    );
    assert!(first.text.contains("共 2 个任务"), "{}", first.text);
    assert!(first.text.contains("已结束 1/2"), "{}", first.text);
    assert!(first.text.contains("任务 2/2"), "{}", first.text);
    assert!(first.text.contains("剩余 1 个子代理"), "{}", first.text);
    assert!(
        first.text.contains(&alpha_id),
        "remaining sibling id missing: {}",
        first.text
    );
    assert!(
        !first.text.contains("本批已全部结束"),
        "batch is not complete yet: {}",
        first.text
    );
    assert!(
        harness.notice_rx.try_recv().is_err(),
        "the still-running sibling must not produce a second notice yet"
    );

    server.release("alpha-marker");
    let second = next_notice(&mut harness).await;
    assert_eq!(second.delivery_id.as_deref(), Some(alpha_id.as_str()));
    assert!(
        second.text.contains("alpha-marker child done"),
        "{}",
        second.text
    );
    assert!(
        !second.text.contains("beta-marker child done"),
        "the earlier result must not be repeated: {}",
        second.text
    );
    assert!(second.text.contains("已结束 2/2"), "{}", second.text);
    assert!(second.text.contains("任务 1/2"), "{}", second.text);
    assert!(
        second.text.contains("本批已全部结束（2/2）"),
        "{}",
        second.text
    );
    assert!(
        harness.notice_rx.try_recv().is_err(),
        "exactly two incremental notices for two tasks"
    );

    let store = harness.state.sessions.store().clone();
    let delegation = store
        .get_subagent_delegation(&delegation_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(delegation.status, "completed", "{delegation:?}");
    let runs = store.list_subagent_runs(&delegation_id).await.unwrap();
    assert_eq!(runs.len(), 2);
    assert!(runs.iter().all(|run| run.status == "completed"));
    assert!(runs.iter().all(|run| run.delivered_at.is_none()));
    for run in &runs {
        store
            .mark_subagent_run_delivered(&run.subagent_id)
            .await
            .unwrap();
    }
    let delegation = store
        .get_subagent_delegation(&delegation_id)
        .await
        .unwrap()
        .unwrap();
    assert!(delegation.delivered_at.is_some());
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finished_child_releases_its_slot_while_a_sibling_still_runs() {
    let mut server = spawn_gated_server(3).await;
    let mut harness = harness(server.port, |config| {
        config.delegation.max_concurrent_children = 2;
    })
    .await;
    let runtime = harness.runtime();
    let response = super::dispatch::delegate(
        &runtime,
        json!({"tasks": [{"goal": "alpha-marker"}, {"goal": "beta-marker"}]}),
    )
    .await;
    let value: serde_json::Value = serde_json::from_str(&response).unwrap();
    assert_eq!(value["status"], "dispatched", "{value}");
    let subagent_ids = value["subagent_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    let alpha_id = subagent_ids[0].clone();
    let beta_id = subagent_ids[1].clone();
    server.wait_started(&["alpha-marker", "beta-marker"]).await;

    // Both slots are occupied by the running batch.
    let blocked = super::dispatch::delegate(&runtime, json!({"goal": "delta-marker"})).await;
    assert!(blocked.contains("并发上限"), "{blocked}");

    server.release("alpha-marker");
    let alpha_notice = next_notice(&mut harness).await;
    assert_eq!(alpha_notice.delivery_id.as_deref(), Some(alpha_id.as_str()));
    assert!(
        alpha_notice.text.contains("已结束 1/2"),
        "{}",
        alpha_notice.text
    );

    // Beta is still running, yet alpha's slot is already back in the pool.
    let extra = super::dispatch::delegate(&runtime, json!({"goal": "gamma-marker"})).await;
    let extra_value: serde_json::Value = serde_json::from_str(&extra).unwrap();
    assert_eq!(extra_value["status"], "dispatched", "{extra}");
    let gamma_id = extra_value["subagent_ids"][0].as_str().unwrap().to_string();
    server.wait_started(&["gamma-marker"]).await;

    // The released slot was reusable, but the total cap still holds.
    let blocked_again = super::dispatch::delegate(&runtime, json!({"goal": "delta-marker"})).await;
    assert!(blocked_again.contains("并发上限"), "{blocked_again}");

    server.release("gamma-marker");
    server.release("beta-marker");
    let mut notices = Vec::new();
    for _ in 0..2 {
        notices.push(next_notice(&mut harness).await);
    }
    let beta_notice = notices
        .iter()
        .find(|notice| notice.delivery_id.as_deref() == Some(beta_id.as_str()))
        .expect("beta completion notice");
    assert!(
        beta_notice.text.contains("已结束 2/2"),
        "{}",
        beta_notice.text
    );
    assert!(
        beta_notice.text.contains("本批已全部结束（2/2）"),
        "{}",
        beta_notice.text
    );
    let gamma_notice = notices
        .iter()
        .find(|notice| notice.delivery_id.as_deref() == Some(gamma_id.as_str()))
        .expect("gamma completion notice");
    assert!(
        gamma_notice.text.contains("本批已全部结束（1/1）"),
        "{}",
        gamma_notice.text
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
    // Under `max_tasks` but over the slot count: whole-batch admission needs
    // one free permit per task at spawn time, so this can never be admitted.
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
    assert!(
        harness.notice_rx.try_recv().is_err(),
        "rejected calls must not dispatch anything"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_dispatch_rolls_back_every_created_row() {
    let server = spawn(Vec::new()).await;
    let mut harness = harness(server.port, |_| {}).await;
    let mut gate = install_dispatch_gate();
    for target in ["delegation_created", "child_created", "run_created"] {
        let events = cancel_dispatch_at(&harness, &mut gate, target).await;
        assert!(
            events.iter().any(|event| event.starts_with(target)),
            "expected {target} in {events:?}"
        );
        wait_for_dispatch_rollback(&harness).await;
        // A cancelled batch must not have started the supervisor: no child
        // notice can arrive and nothing stays registered.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            harness.notice_rx.try_recv().is_err(),
            "cancelled dispatch at {target} started a notice"
        );
    }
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
    assert_eq!(notice.delivery_id.as_deref(), Some("sa-0-rec"));
    assert!(
        notice.text.contains("daemon restarted before completion"),
        "{}",
        notice.text
    );
    assert!(
        notice.text.contains("本批已全部结束（1/1）"),
        "{}",
        notice.text
    );
    let runs = store.list_subagent_runs("deleg_rec").await.unwrap();
    assert_eq!(runs[0].status, "unknown");
    assert!(runs[0].result_json.is_none());
    assert!(runs[0].delivered_at.is_none());

    // Undelivered rows are re-offered; a delivered row never is.
    assert!(
        harness.notice_rx.try_recv().is_err(),
        "the batch must not be delivered twice on the spot"
    );
    super::recovery::recover(harness.state.clone()).await;
    let again = next_notice(&mut harness).await;
    assert_eq!(again.delivery_id.as_deref(), Some("sa-0-rec"));
    store.mark_subagent_run_delivered("sa-0-rec").await.unwrap();
    let delegation = store
        .get_subagent_delegation("deleg_rec")
        .await
        .unwrap()
        .unwrap();
    assert!(delegation.delivered_at.is_some());
    super::recovery::recover(harness.state.clone()).await;
    assert!(
        harness.notice_rx.try_recv().is_err(),
        "a delivered run must not be re-sent"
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
        Some("sa-0-budget-rec"),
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
async fn recovery_only_redelivers_runs_without_a_delivery_mark() {
    let server = spawn(Vec::new()).await;
    let mut harness = harness(server.port, |_| {}).await;
    let store = harness.state.sessions.store().clone();
    store
        .create_subagent_delegation("deleg_partial", &harness.session.id, None)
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
        .create_subagent_run("sa-0-partial", "deleg_partial", &first.id, 0, "goal 0")
        .await
        .unwrap();
    store
        .create_subagent_run("sa-1-partial", "deleg_partial", &second.id, 1, "goal 1")
        .await
        .unwrap();
    let payload0 = serde_json::to_string(&result("sa-0-partial", Some("first done"))).unwrap();
    let mut result1 = result("sa-1-partial", Some("second done"));
    result1.task_index = 1;
    let payload1 = serde_json::to_string(&result1).unwrap();
    store
        .finish_subagent_run("sa-0-partial", "completed", Some(&payload0))
        .await
        .unwrap();
    store
        .finish_subagent_run("sa-1-partial", "completed", Some(&payload1))
        .await
        .unwrap();
    store
        .mark_subagent_run_delivered("sa-0-partial")
        .await
        .unwrap();
    let delegation = store
        .get_subagent_delegation("deleg_partial")
        .await
        .unwrap()
        .unwrap();
    assert!(
        delegation.delivered_at.is_none(),
        "the batch stays open while one run is still undelivered"
    );

    super::recovery::recover(harness.state.clone()).await;
    let notice = next_notice(&mut harness).await;
    assert_eq!(notice.delivery_id.as_deref(), Some("sa-1-partial"));
    assert!(notice.text.contains("second done"), "{}", notice.text);
    assert!(
        !notice.text.contains("first done"),
        "already delivered run repeated: {}",
        notice.text
    );
    assert!(notice.text.contains("已结束 2/2"), "{}", notice.text);
    assert!(
        notice.text.contains("本批已全部结束（2/2）"),
        "{}",
        notice.text
    );
    assert!(
        harness.notice_rx.try_recv().is_err(),
        "only the undelivered run may be replayed"
    );

    // Still unmarked: another restart only offers that same run again.
    super::recovery::recover(harness.state.clone()).await;
    let again = next_notice(&mut harness).await;
    assert_eq!(again.delivery_id.as_deref(), Some("sa-1-partial"));
    assert!(again.text.contains("second done"), "{}", again.text);

    store
        .mark_subagent_run_delivered("sa-1-partial")
        .await
        .unwrap();
    let delegation = store
        .get_subagent_delegation("deleg_partial")
        .await
        .unwrap()
        .unwrap();
    assert!(delegation.delivered_at.is_some());
    super::recovery::recover(harness.state.clone()).await;
    assert!(
        harness.notice_rx.try_recv().is_err(),
        "a fully delivered batch must not be re-sent"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn completed_notice_admission_is_idempotent_and_closes_the_ledger_without_a_new_turn() {
    let mut server = spawn(Vec::new()).await;
    let mut harness = harness(server.port, |_| {}).await;
    let store = harness.state.sessions.store().clone();
    store
        .create_subagent_delegation("deleg_idem", &harness.session.id, None)
        .await
        .unwrap();
    let child = harness
        .state
        .sessions
        .create_kind("m", "system".to_string(), "subagent")
        .await
        .unwrap();
    store
        .create_subagent_run("sa-0-idem", "deleg_idem", &child.id, 0, "goal")
        .await
        .unwrap();
    let payload = serde_json::to_string(&result("sa-0-idem", Some("idem done"))).unwrap();
    store
        .finish_subagent_run("sa-0-idem", "completed", Some(&payload))
        .await
        .unwrap();

    // Simulate a notice admission that already completed while its run ledger
    // was still unmarked (for example a row written by an older build).
    let submission_id = "subagent-delivery:sa-0-idem";
    let (admission, created) = store
        .enqueue_admission(crate::store::SubmitAdmission {
            id: "admission-idem-completed",
            session_id: &harness.session.id,
            submission_id,
            text: "already delivered notice",
            origin: None,
            kind: "subagent_notice",
            delivery: "queue",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    assert!(created);
    store
        .finish_admission(
            &admission.id,
            crate::store::AdmissionStatus::Completed,
            "completed",
            None,
        )
        .await
        .unwrap();

    super::recovery::recover(harness.state.clone()).await;
    let notice = next_notice(&mut harness).await;
    assert_eq!(notice.delivery_id.as_deref(), Some("sa-0-idem"));
    harness.session.push_notice(notice);
    let delivered =
        crate::daemon::start_notice_turn(harness.state.clone(), harness.session.clone())
            .await
            .unwrap();
    assert_eq!(delivered, vec!["sa-0-idem".to_string()]);
    // The idempotent hit closes the ledger but must not start a turn or spawn
    // a consumer for the existing admission's closed event stream.
    assert!(!harness.session.is_busy());
    assert!(harness.session.messages_snapshot().is_empty());
    let run = store.get_subagent_run("sa-0-idem").await.unwrap().unwrap();
    let delivered_at = run.delivered_at.clone().expect("run marked delivered");
    let delegation = store
        .get_subagent_delegation("deleg_idem")
        .await
        .unwrap()
        .unwrap();
    assert!(delegation.delivered_at.is_some());

    // Replaying the same notice id is idempotent: no new provider call, no new
    // messages, no rewritten timestamp.
    harness.session.push_notice(SessionNotice {
        session_id: harness.session.id.clone(),
        origin: None,
        text: "duplicate replay".to_string(),
        delivery_id: Some("sa-0-idem".to_string()),
    });
    let delivered_again =
        crate::daemon::start_notice_turn(harness.state.clone(), harness.session.clone())
            .await
            .unwrap();
    assert_eq!(delivered_again, vec!["sa-0-idem".to_string()]);
    assert!(!harness.session.is_busy());
    assert!(
        server.requests.try_recv().is_err(),
        "the idempotent replay must not start another provider turn"
    );
    assert!(harness.session.messages_snapshot().is_empty());
    let run = store.get_subagent_run("sa-0-idem").await.unwrap().unwrap();
    assert_eq!(run.delivered_at.as_deref(), Some(delivered_at.as_str()));

    super::recovery::recover(harness.state.clone()).await;
    assert!(
        harness.notice_rx.try_recv().is_err(),
        "marked delivery must not be replayed again"
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_notice_turn_keeps_run_undelivered_and_recovery_retries() {
    let server = spawn(vec![unauthorized(), text_response("notice ack")]).await;
    let Harness {
        state,
        session,
        dir,
        notice_rx,
    } = harness(server.port, |_| {}).await;
    let consumer = tokio::spawn(crate::daemon::notice_consumer(state.clone(), notice_rx));
    let store = state.sessions.store().clone();
    seed_delegation(&state, &session.id, "deleg_failnotice").await;
    seed_finished_run(
        &state,
        "deleg_failnotice",
        "sa-0-failnotice",
        0,
        "failed notice result",
    )
    .await;

    super::recovery::recover(state.clone()).await;
    wait_until("first notice turn fails", || async {
        store
            .admission_by_submission(&session.id, "subagent-delivery:sa-0-failnotice")
            .await
            .unwrap()
            .is_some_and(|row| row.status == "failed")
    })
    .await;
    let run = store
        .get_subagent_run("sa-0-failnotice")
        .await
        .unwrap()
        .unwrap();
    assert!(
        run.delivered_at.is_none(),
        "a failed notice turn must leave the run unmarked"
    );
    let delegation = store
        .get_subagent_delegation("deleg_failnotice")
        .await
        .unwrap()
        .unwrap();
    assert!(delegation.delivered_at.is_none());

    // Recovery still sees the run as undelivered and retries with a fresh
    // submission id; only the successful turn closes the ledger.
    super::recovery::recover(state.clone()).await;
    wait_until("retry notice turn completes", || async {
        store
            .get_subagent_run("sa-0-failnotice")
            .await
            .unwrap()
            .unwrap()
            .delivered_at
            .is_some()
    })
    .await;
    let retry = store
        .admission_by_submission(&session.id, "subagent-delivery:sa-0-failnotice:try-2")
        .await
        .unwrap()
        .expect("retry admission exists");
    assert_eq!(retry.status, "completed");
    let delegation = store
        .get_subagent_delegation("deleg_failnotice")
        .await
        .unwrap()
        .unwrap();
    assert!(delegation.delivered_at.is_some());
    assert!(
        session.messages_snapshot().iter().any(|message| {
            message.role == "assistant" && message.content.contains("notice ack")
        }),
        "the successful retry delivered the notice turn"
    );
    consumer.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupted_notice_turn_keeps_run_undelivered_and_recovery_retries() {
    let (port, mut started) = spawn_interrupt_then_ack_server().await;
    let Harness {
        state,
        session,
        dir,
        notice_rx,
    } = harness(port, |_| {}).await;
    let consumer = tokio::spawn(crate::daemon::notice_consumer(state.clone(), notice_rx));
    let store = state.sessions.store().clone();
    seed_delegation(&state, &session.id, "deleg_interruptnotice").await;
    seed_finished_run(
        &state,
        "deleg_interruptnotice",
        "sa-0-interruptnotice",
        0,
        "interrupted notice result",
    )
    .await;

    super::recovery::recover(state.clone()).await;
    tokio::time::timeout(Duration::from_secs(30), started.recv())
        .await
        .expect("notice turn reached the provider")
        .expect("startup signal channel open");
    let outcome = session.interrupt(None);
    assert!(
        matches!(
            outcome,
            crate::session::InterruptOutcome::Interrupted { .. }
        ),
        "unexpected interrupt outcome: {outcome:?}"
    );
    wait_until("first notice turn is interrupted", || async {
        store
            .admission_by_submission(&session.id, "subagent-delivery:sa-0-interruptnotice")
            .await
            .unwrap()
            .is_some_and(|row| row.status == "interrupted")
    })
    .await;
    let run = store
        .get_subagent_run("sa-0-interruptnotice")
        .await
        .unwrap()
        .unwrap();
    assert!(
        run.delivered_at.is_none(),
        "an interrupted notice turn must leave the run unmarked"
    );

    super::recovery::recover(state.clone()).await;
    wait_until("retry after interruption completes", || async {
        store
            .get_subagent_run("sa-0-interruptnotice")
            .await
            .unwrap()
            .unwrap()
            .delivered_at
            .is_some()
    })
    .await;
    let retry = store
        .admission_by_submission(&session.id, "subagent-delivery:sa-0-interruptnotice:try-2")
        .await
        .unwrap()
        .expect("retry admission exists");
    assert_eq!(retry.status, "completed");
    assert!(
        session.messages_snapshot().iter().any(|message| {
            message.role == "assistant" && message.content.contains("notice ack")
        }),
        "the retry notice turn completed"
    );
    consumer.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deliver_pending_notices_marks_run_only_after_turn_completion() {
    let server = spawn(vec![text_response("notice ack")]).await;
    let harness = harness(server.port, |_| {}).await;
    let store = harness.state.sessions.store().clone();
    seed_delegation(&harness.state, &harness.session.id, "deleg_pending").await;
    seed_finished_run(
        &harness.state,
        "deleg_pending",
        "sa-0-pending",
        0,
        "pending result",
    )
    .await;
    harness.session.push_notice(SessionNotice {
        session_id: harness.session.id.clone(),
        origin: None,
        text: "[后台子代理结果] pending notice".to_string(),
        delivery_id: Some("sa-0-pending".to_string()),
    });
    crate::daemon::deliver_pending_notices(harness.state.clone(), harness.session.clone()).await;
    wait_until("pending notice turn completes", || async {
        store
            .get_subagent_run("sa-0-pending")
            .await
            .unwrap()
            .unwrap()
            .delivered_at
            .is_some()
    })
    .await;
    let admission = store
        .admission_by_submission(&harness.session.id, "subagent-delivery:sa-0-pending")
        .await
        .unwrap()
        .expect("pending notice admission");
    assert_eq!(admission.status, "completed");
    let delegation = store
        .get_subagent_delegation("deleg_pending")
        .await
        .unwrap()
        .unwrap();
    assert!(delegation.delivered_at.is_some());
    let messages = harness.session.messages_snapshot();
    assert!(
        messages.iter().any(|message| {
            message.role == "user" && message.content.contains("pending notice")
        })
    );
    assert!(
        messages.iter().any(|message| {
            message.role == "assistant" && message.content.contains("notice ack")
        })
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn merged_notice_turn_marks_every_run_delivered_on_completion() {
    let server = spawn(vec![text_response("notice ack")]).await;
    let harness = harness(server.port, |_| {}).await;
    let store = harness.state.sessions.store().clone();
    seed_delegation(&harness.state, &harness.session.id, "deleg_merge").await;
    seed_finished_run(
        &harness.state,
        "deleg_merge",
        "sa-0-merge",
        0,
        "merge zero result",
    )
    .await;
    seed_finished_run(
        &harness.state,
        "deleg_merge",
        "sa-1-merge",
        1,
        "merge one result",
    )
    .await;
    for (id, text) in [
        ("sa-0-merge", "first merged notice"),
        ("sa-1-merge", "second merged notice"),
    ] {
        harness.session.push_notice(SessionNotice {
            session_id: harness.session.id.clone(),
            origin: None,
            text: text.to_string(),
            delivery_id: Some(id.to_string()),
        });
    }
    let delivered =
        crate::daemon::start_notice_turn(harness.state.clone(), harness.session.clone())
            .await
            .unwrap();
    assert_eq!(
        delivered,
        vec!["sa-0-merge".to_string(), "sa-1-merge".to_string()]
    );
    wait_until("merged notice turn completes", || async {
        store
            .get_subagent_delegation("deleg_merge")
            .await
            .unwrap()
            .unwrap()
            .delivered_at
            .is_some()
    })
    .await;
    let admission = store
        .admission_by_submission(
            &harness.session.id,
            "subagent-delivery:sa-0-merge,sa-1-merge",
        )
        .await
        .unwrap()
        .expect("merged notice admission");
    assert_eq!(admission.status, "completed");
    let runs = store.list_subagent_runs("deleg_merge").await.unwrap();
    assert!(
        runs.iter().all(|run| run.delivered_at.is_some()),
        "every run in the merged notice must be marked together: {runs:?}"
    );
    let messages = harness.session.messages_snapshot();
    let user_notices = messages
        .iter()
        .filter(|message| message.role == "user")
        .map(|message| message.content.as_str())
        .collect::<Vec<_>>();
    assert_eq!(user_notices.len(), 1, "{messages:?}");
    assert!(user_notices[0].contains("first merged notice"));
    assert!(user_notices[0].contains("second merged notice"));
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_steer_marks_delivered_only_when_inserted_and_cancel_retries() {
    let server = spawn(Vec::new()).await;
    let Harness {
        state,
        session,
        dir,
        notice_rx,
    } = harness(server.port, |_| {}).await;
    let consumer = tokio::spawn(crate::daemon::notice_consumer(state.clone(), notice_rx));
    let store = state.sessions.store().clone();
    seed_delegation(&state, &session.id, "deleg_steer").await;
    seed_finished_run(
        &state,
        "deleg_steer",
        "sa-0-steer",
        0,
        "steer delivered result",
    )
    .await;

    // Hold the parent in a running turn without touching the provider.
    let (events, _rx) = crate::turn::turn_events();
    let blocker = crate::session::QueuedPrompt {
        admission_id: uuid::Uuid::new_v4().to_string(),
        turn_id: uuid::Uuid::new_v4().to_string(),
        input: crate::turn::TurnInput::text("blocking turn"),
        kind: crate::session::PromptKind::User,
        created_at: crate::store::now(),
        cancel: tokio_util::sync::CancellationToken::new(),
        events,
        from_steer: false,
    };
    assert!(matches!(
        session
            .begin_or_enqueue(blocker, crate::session::QueuePlacement::Back, 32)
            .unwrap(),
        crate::session::StartOutcome::Started(_)
    ));

    super::recovery::recover(state.clone()).await;
    assert!(
        wait_for(|| session.steer_snapshot().len() == 1).await,
        "notice did not enter the steer queue"
    );
    let first_admission = session.steer_snapshot()[0].admission_id.clone();
    let run = store.get_subagent_run("sa-0-steer").await.unwrap().unwrap();
    assert!(
        run.delivered_at.is_none(),
        "queued steer must not mark the run delivered before insertion"
    );
    let delegation = store
        .get_subagent_delegation("deleg_steer")
        .await
        .unwrap()
        .unwrap();
    assert!(delegation.delivered_at.is_none());

    // Cancel the admission before any safe boundary drains the steer: the
    // transaction rolls back, no message is inserted, and the run stays open.
    assert!(
        store
            .cancel_admission(&first_admission, "cancelled before drain")
            .await
            .unwrap()
    );
    let inserted = session
        .drain_steering(&store, &state.paths, "turn-1")
        .await
        .unwrap();
    assert!(
        inserted.is_empty(),
        "a cancelled steer admission must not insert a message"
    );
    let run = store.get_subagent_run("sa-0-steer").await.unwrap().unwrap();
    assert!(run.delivered_at.is_none());
    assert!(session.messages_snapshot().is_empty());

    // Recovery skips the cancelled admission, creates a fresh attempt, and
    // only the successful steer-insert transaction closes the ledger.
    super::recovery::recover(state.clone()).await;
    assert!(
        wait_for(|| session.steer_snapshot().len() == 1).await,
        "retry notice did not enter the steer queue"
    );
    let second_admission = session.steer_snapshot()[0].admission_id.clone();
    assert_ne!(first_admission, second_admission);
    let run = store.get_subagent_run("sa-0-steer").await.unwrap().unwrap();
    assert!(run.delivered_at.is_none());

    let inserted = session
        .drain_steering(&store, &state.paths, "turn-1")
        .await
        .unwrap();
    assert_eq!(inserted.len(), 1);
    assert!(inserted[0].notice);
    wait_until("steer insertion closes the ledger", || async {
        store
            .get_subagent_run("sa-0-steer")
            .await
            .unwrap()
            .unwrap()
            .delivered_at
            .is_some()
    })
    .await;
    let delegation = store
        .get_subagent_delegation("deleg_steer")
        .await
        .unwrap()
        .unwrap();
    assert!(delegation.delivered_at.is_some());
    let retry = store
        .admission_by_submission(&session.id, "subagent-delivery:sa-0-steer:try-2")
        .await
        .unwrap()
        .expect("retry admission exists");
    assert_eq!(retry.status, "completed");
    assert_eq!(retry.delivery, "steer");
    assert!(
        session.messages_snapshot().iter().any(|message| {
            message.role == "user" && message.content.contains("steer delivered result")
        }),
        "the inserted notice row carries the result"
    );
    consumer.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restored_queued_subagent_notice_marks_run_delivered_on_completion() {
    let server = spawn(vec![text_response("notice ack")]).await;
    let harness = harness(server.port, |_| {}).await;
    let store = harness.state.sessions.store().clone();
    seed_delegation(&harness.state, &harness.session.id, "deleg_restored").await;
    seed_finished_run(
        &harness.state,
        "deleg_restored",
        "sa-0-restored",
        0,
        "restored result",
    )
    .await;
    let (admission, created) = store
        .enqueue_admission(crate::store::SubmitAdmission {
            id: "admission-restored-notice",
            session_id: &harness.session.id,
            submission_id: "subagent-delivery:sa-0-restored",
            text: "[后台子代理结果] restored notice",
            origin: None,
            kind: "subagent_notice",
            delivery: "steer",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    assert!(created);
    let queued = store.recover_turn_runtime().await.unwrap().queued;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].id, admission.id);
    crate::daemon::restore_queued_admissions(harness.state.clone(), queued)
        .await
        .unwrap();
    wait_until("restored notice turn completes", || async {
        store
            .get_subagent_run("sa-0-restored")
            .await
            .unwrap()
            .unwrap()
            .delivered_at
            .is_some()
    })
    .await;
    let row = store
        .admission_by_submission(&harness.session.id, "subagent-delivery:sa-0-restored")
        .await
        .unwrap()
        .expect("restored admission exists");
    assert_eq!(row.status, "completed");
    let delegation = store
        .get_subagent_delegation("deleg_restored")
        .await
        .unwrap()
        .unwrap();
    assert!(delegation.delivered_at.is_some());
    assert!(
        harness.session.messages_snapshot().iter().any(|message| {
            message.role == "assistant" && message.content.contains("notice ack")
        })
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_an_idle_parent_with_running_children_starts_no_notice_turn() {
    let mut server = spawn_gated_server(2).await;
    let Harness {
        state,
        session,
        dir,
        notice_rx,
    } = harness(server.port, |_| {}).await;
    let consumer = tokio::spawn(crate::daemon::notice_consumer(state.clone(), notice_rx));
    let runtime = harness_runtime(&state, &session);
    let response = super::dispatch::delegate(
        &runtime,
        json!({"tasks": [{"goal": "alpha-marker"}, {"goal": "beta-marker"}]}),
    )
    .await;
    let value: serde_json::Value = serde_json::from_str(&response).unwrap();
    assert_eq!(value["status"], "dispatched", "{value}");
    server.wait_started(&["alpha-marker", "beta-marker"]).await;

    // A fake child that finishes after deletion starts and sends its notice
    // while the delete transition is waiting for the registry to empty.
    let fake_child = state
        .sessions
        .create_kind("m", "system".to_string(), "subagent")
        .await
        .unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    state.subagents.register(RunningSubagent {
        subagent_id: "sa-delay-delete".to_string(),
        delegation_id: "deleg_delay".to_string(),
        parent_session_id: session.id.clone(),
        child_session_id: fake_child.id.clone(),
        goal: "delay delete".to_string(),
        started_at: std::time::Instant::now(),
        status: "running".to_string(),
        session: fake_child.clone(),
        cancel: cancel.clone(),
        tool_count: std::sync::atomic::AtomicU32::new(0),
        last_tool: std::sync::Mutex::new(String::new()),
        requests: std::sync::atomic::AtomicU32::new(0),
        iteration: std::sync::atomic::AtomicU32::new(0),
        max_iterations: std::sync::atomic::AtomicU32::new(0),
        last_text: std::sync::Mutex::new(String::new()),
        last_tool_preview: std::sync::Mutex::new(String::new()),
        retry: std::sync::Mutex::new(None),
    });
    let fake = tokio::spawn({
        let state = state.clone();
        let session_id = session.id.clone();
        let cancel = cancel.clone();
        async move {
            cancel.cancelled().await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            let _ = state.subagents.send_notice(SessionNotice {
                session_id,
                origin: None,
                text: "late child notice while deleting".to_string(),
                delivery_id: None,
            });
            state.subagents.finish("sa-delay-delete");
        }
    });

    let session_handle = session.clone();
    let result = tokio::time::timeout(Duration::from_secs(10), state.delete_session(&session.id))
        .await
        .expect("delete_session must finish while children are stopping");
    assert!(result.is_ok(), "delete failed: {result:?}");
    fake.await.unwrap();
    assert!(
        session_handle.is_deleted(),
        "the parent reached the Deleted state"
    );
    assert!(
        session_handle.messages_snapshot().is_empty(),
        "no notice turn may start while the session is deleting: {:?}",
        session_handle.messages_snapshot()
    );
    let store = state.sessions.store().clone();
    assert!(store.get_session(&session.id).await.unwrap().is_none());
    server.release("alpha-marker");
    server.release("beta-marker");
    consumer.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn aborted_delete_clears_marker_and_delivers_the_deferred_notice() {
    let server = spawn(vec![text_response("notice ack")]).await;
    let Harness {
        state,
        session,
        dir,
        notice_rx,
    } = harness(server.port, |_| {}).await;
    let consumer = tokio::spawn(crate::daemon::notice_consumer(state.clone(), notice_rx));
    assert!(session.begin_deleting());
    assert!(state.subagents.send_notice(SessionNotice {
        session_id: session.id.clone(),
        origin: None,
        text: "deferred notice".to_string(),
        delivery_id: None,
    }));
    assert!(
        wait_for(|| session.pending_notice_count() == 1).await,
        "notice consumer did not defer the notice during delete"
    );
    assert!(
        !session.is_busy(),
        "deferred notice must not start a turn while deleting"
    );

    // The delete aborts before removing the row: clear the marker and let the
    // held notice run normally.
    session.cancel_deleting();
    wait_until("deferred notice turn completes", || async {
        session
            .messages_snapshot()
            .iter()
            .any(|message| message.role == "assistant" && message.content.contains("notice ack"))
    })
    .await;
    assert!(!session.is_deleting());
    let messages = session.messages_snapshot();
    assert!(
        messages.iter().any(|message| {
            message.role == "user" && message.content.contains("deferred notice")
        })
    );
    consumer.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn migration_0030_backfills_legacy_deliveries_and_recovery_progress() {
    let dir = std::env::temp_dir().join(format!("pish-legacy-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = crate::paths::PishPaths {
        home: dir.clone(),
        config: dir.join("config.json"),
        db: dir.join("state.db"),
        lock: dir.join("pish.lock"),
        socket: dir.join("pish.sock"),
        logs: dir.join("logs"),
        memories: dir.join("memories"),
        skills: dir.join("skills"),
        attachments: dir.join("attachments"),
    };
    paths.ensure().unwrap();

    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&paths.db)
        .create_if_missing(true)
        .foreign_keys(true);
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    let full = sqlx::migrate!("./migrations");
    let legacy = full
        .migrations
        .iter()
        .filter(|migration| migration.version < 30)
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(legacy.len(), 29);
    sqlx::migrate::Migrator::with_migrations(legacy)
        .run(&pool)
        .await
        .unwrap();

    let ts = "2025-03-01T00:00:00.000Z";
    let delivered_one = "2025-03-02T00:00:00.000Z";
    let delivered_two = "2025-03-03T00:00:00.000Z";
    for (id, kind) in [
        ("parent-old", "user"),
        ("child-done-0", "subagent"),
        ("child-done-1", "subagent"),
        ("child-done-2", "subagent"),
        ("child-pending-0", "subagent"),
        ("child-pending-1", "subagent"),
        ("child-pending-2", "subagent"),
    ] {
        sqlx::query(
            "INSERT INTO sessions
             (id, title, model, system_prompt, created_at, updated_at, kind, channel)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind("legacy")
        .bind("m")
        .bind("system")
        .bind(ts)
        .bind(ts)
        .bind(kind)
        .bind("telegram")
        .execute(&pool)
        .await
        .unwrap();
    }
    for (id, delivered_at, created_at) in [
        ("deleg_old_done", Some(delivered_one), ts),
        (
            "deleg_old_done_two",
            Some(delivered_two),
            "2025-03-01T00:00:01.000Z",
        ),
        ("deleg_old_pending", None, "2025-03-01T00:00:02.000Z"),
    ] {
        sqlx::query(
            "INSERT INTO subagent_delegations
             (delegation_id, parent_session_id, origin, status, created_at, updated_at,
              delivered_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind("parent-old")
        .bind(Option::<&str>::None)
        .bind("completed")
        .bind(created_at)
        .bind(created_at)
        .bind(delivered_at)
        .execute(&pool)
        .await
        .unwrap();
    }
    let runs = vec![
        (
            "sa-old-done-0",
            "deleg_old_done",
            "child-done-0",
            0usize,
            result_payload("sa-old-done-0", 0, "old done zero"),
        ),
        (
            "sa-old-done-1",
            "deleg_old_done",
            "child-done-1",
            1,
            result_payload("sa-old-done-1", 1, "old done one"),
        ),
        (
            "sa-old-done-two",
            "deleg_old_done_two",
            "child-done-2",
            0,
            result_payload("sa-old-done-two", 0, "old done two"),
        ),
        (
            "sa-old-pending-0",
            "deleg_old_pending",
            "child-pending-0",
            0,
            result_payload("sa-old-pending-0", 0, "old pending zero"),
        ),
        (
            "sa-old-pending-1",
            "deleg_old_pending",
            "child-pending-1",
            1,
            result_payload("sa-old-pending-1", 1, "old pending one"),
        ),
        (
            "sa-old-pending-2",
            "deleg_old_pending",
            "child-pending-2",
            2,
            result_payload("sa-old-pending-2", 2, "old pending two"),
        ),
    ];
    for (subagent_id, delegation_id, child_id, task_index, payload) in runs {
        sqlx::query(
            "INSERT INTO subagent_runs
             (subagent_id, delegation_id, child_session_id, task_index, goal, status,
              result_json, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(subagent_id)
        .bind(delegation_id)
        .bind(child_id)
        .bind(task_index as i64)
        .bind("goal")
        .bind("completed")
        .bind(Some(payload))
        .bind(ts)
        .bind(ts)
        .execute(&pool)
        .await
        .unwrap();
    }
    drop(pool);

    // Opening through the normal harness path applies 0030 over the legacy DB.
    let mut harness = harness_at_dir(0, dir, |_| {}).await;
    let store = harness.state.sessions.store().clone();
    let done_runs = store.list_subagent_runs("deleg_old_done").await.unwrap();
    assert_eq!(done_runs.len(), 2);
    assert!(
        done_runs
            .iter()
            .all(|run| run.delivered_at.as_deref() == Some(delivered_one)),
        "legacy delivered timestamp must backfill onto its runs: {done_runs:?}"
    );
    let done_two = store
        .list_subagent_runs("deleg_old_done_two")
        .await
        .unwrap();
    assert_eq!(done_two.len(), 1);
    assert_eq!(done_two[0].delivered_at.as_deref(), Some(delivered_two));
    let pending_runs = store.list_subagent_runs("deleg_old_pending").await.unwrap();
    assert_eq!(pending_runs.len(), 3);
    assert!(
        pending_runs.iter().all(|run| run.delivered_at.is_none()),
        "legacy undelivered runs must stay NULL: {pending_runs:?}"
    );

    let pending = store.recover_subagent_delegations().await.unwrap();
    let ids = pending
        .iter()
        .map(|delegation| delegation.delegation_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        vec!["deleg_old_pending"],
        "only delegations with undelivered runs are offered for recovery"
    );
    assert!(pending[0].delivered_at.is_none());

    super::recovery::recover(harness.state.clone()).await;
    let first = next_notice(&mut harness).await;
    assert_eq!(first.delivery_id.as_deref(), Some("sa-old-pending-0"));
    assert!(first.text.contains("old pending zero"), "{}", first.text);
    assert!(first.text.contains("已结束 1/3"), "{}", first.text);
    assert!(first.text.contains("剩余 2 个子代理"), "{}", first.text);
    assert!(
        first.text.contains("sa-old-pending-1（任务 2/3）"),
        "{}",
        first.text
    );
    assert!(!first.text.contains("本批已全部结束"), "{}", first.text);
    assert!(!first.text.contains("old done"), "{}", first.text);
    let second = next_notice(&mut harness).await;
    assert_eq!(second.delivery_id.as_deref(), Some("sa-old-pending-1"));
    assert!(second.text.contains("old pending one"), "{}", second.text);
    assert!(second.text.contains("已结束 2/3"), "{}", second.text);
    assert!(second.text.contains("剩余 1 个子代理"), "{}", second.text);
    assert!(!second.text.contains("old done"), "{}", second.text);
    let third = next_notice(&mut harness).await;
    assert_eq!(third.delivery_id.as_deref(), Some("sa-old-pending-2"));
    assert!(third.text.contains("old pending two"), "{}", third.text);
    assert!(
        third.text.contains("本批已全部结束（3/3）"),
        "{}",
        third.text
    );
    assert!(!third.text.contains("old done"), "{}", third.text);
    assert!(harness.notice_rx.try_recv().is_err());
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recovery_reports_progress_for_out_of_order_undelivered_runs() {
    let server = spawn(Vec::new()).await;
    let mut harness = harness(server.port, |_| {}).await;
    let store = harness.state.sessions.store().clone();
    seed_delegation(&harness.state, &harness.session.id, "deleg_progress").await;
    seed_finished_run(
        &harness.state,
        "deleg_progress",
        "sa-0-progress",
        0,
        "zero result",
    )
    .await;
    seed_finished_run(
        &harness.state,
        "deleg_progress",
        "sa-1-progress",
        1,
        "one result",
    )
    .await;
    seed_finished_run(
        &harness.state,
        "deleg_progress",
        "sa-2-progress",
        2,
        "two result",
    )
    .await;
    // Task 2 was the first to finish and is already delivered.
    store
        .mark_subagent_run_delivered("sa-2-progress")
        .await
        .unwrap();
    assert!(
        store
            .get_subagent_delegation("deleg_progress")
            .await
            .unwrap()
            .unwrap()
            .delivered_at
            .is_none()
    );

    super::recovery::recover(harness.state.clone()).await;
    let first = next_notice(&mut harness).await;
    assert_eq!(first.delivery_id.as_deref(), Some("sa-0-progress"));
    assert!(first.text.contains("zero result"), "{}", first.text);
    assert!(!first.text.contains("one result"), "{}", first.text);
    assert!(!first.text.contains("two result"), "{}", first.text);
    assert!(first.text.contains("已结束 2/3"), "{}", first.text);
    assert!(first.text.contains("剩余 1 个子代理"), "{}", first.text);
    assert!(
        first.text.contains("sa-1-progress（任务 2/3）"),
        "{}",
        first.text
    );
    assert!(!first.text.contains("本批已全部结束"), "{}", first.text);

    let second = next_notice(&mut harness).await;
    assert_eq!(second.delivery_id.as_deref(), Some("sa-1-progress"));
    assert!(second.text.contains("one result"), "{}", second.text);
    assert!(!second.text.contains("zero result"), "{}", second.text);
    assert!(!second.text.contains("two result"), "{}", second.text);
    assert!(second.text.contains("已结束 3/3"), "{}", second.text);
    assert!(
        second.text.contains("本批已全部结束（3/3）"),
        "{}",
        second.text
    );
    assert!(harness.notice_rx.try_recv().is_err());

    store
        .mark_subagent_run_delivered("sa-0-progress")
        .await
        .unwrap();
    store
        .mark_subagent_run_delivered("sa-1-progress")
        .await
        .unwrap();
    let delegation = store
        .get_subagent_delegation("deleg_progress")
        .await
        .unwrap()
        .unwrap();
    assert!(delegation.delivered_at.is_some());
    super::recovery::recover(harness.state.clone()).await;
    assert!(harness.notice_rx.try_recv().is_err());
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn incremental_notices_report_failed_and_timed_out_children() {
    let mut server = spawn_gated_server(3).await;
    let mut harness = harness(server.port, |config| {
        config.delegation.child_timeout_seconds = 1;
    })
    .await;
    let runtime = harness.runtime();
    let response = super::dispatch::delegate(
        &runtime,
        json!({"tasks": [
            {"goal": "alpha-marker"},
            {"goal": "fail-marker"},
            {"goal": "timeout-marker"}
        ]}),
    )
    .await;
    let value: serde_json::Value = serde_json::from_str(&response).unwrap();
    assert_eq!(value["status"], "dispatched", "{value}");
    let delegation_id = value["delegation_id"].as_str().unwrap().to_string();
    let ids = value["subagent_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    server
        .wait_started(&["alpha-marker", "fail-marker", "timeout-marker"])
        .await;

    server.release("alpha-marker");
    let first = next_notice(&mut harness).await;
    assert_eq!(first.delivery_id.as_deref(), Some(ids[0].as_str()));
    assert!(first.text.contains("status=completed"), "{}", first.text);
    assert!(first.text.contains("已结束 1/3"), "{}", first.text);
    assert!(first.text.contains("剩余 2 个子代理"), "{}", first.text);
    assert!(first.text.contains(&ids[1]), "{}", first.text);
    assert!(first.text.contains(&ids[2]), "{}", first.text);
    assert!(!first.text.contains("本批已全部结束"), "{}", first.text);

    server.release_fail("fail-marker");
    let second = next_notice(&mut harness).await;
    assert_eq!(second.delivery_id.as_deref(), Some(ids[1].as_str()));
    assert!(second.text.contains("status=failed"), "{}", second.text);
    assert!(second.text.contains("已结束 2/3"), "{}", second.text);
    assert!(second.text.contains("剩余 1 个子代理"), "{}", second.text);
    assert!(second.text.contains(&ids[2]), "{}", second.text);
    assert!(!second.text.contains(&ids[0]), "{}", second.text);

    let third = tokio::time::timeout(Duration::from_secs(30), harness.notice_rx.recv())
        .await
        .expect("timed-out child notice arrived in time")
        .expect("notice channel still open");
    assert_eq!(third.delivery_id.as_deref(), Some(ids[2].as_str()));
    assert!(third.text.contains("status=timeout"), "{}", third.text);
    assert!(third.text.contains("已结束 3/3"), "{}", third.text);
    assert!(
        third.text.contains("本批已全部结束（3/3）"),
        "{}",
        third.text
    );
    assert!(harness.notice_rx.try_recv().is_err());
    server.release("timeout-marker");

    let store = harness.state.sessions.store().clone();
    let delegation = store
        .get_subagent_delegation(&delegation_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(delegation.status, "partial", "{delegation:?}");
    let runs = store.list_subagent_runs(&delegation_id).await.unwrap();
    assert_eq!(
        runs.iter()
            .map(|run| run.status.as_str())
            .collect::<Vec<_>>(),
        vec!["completed", "failed", "timeout"]
    );
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_child_notice_closes_a_failed_delegation() {
    let mut server = spawn_gated_server(1).await;
    let mut harness = harness(server.port, |_| {}).await;
    let runtime = harness.runtime();
    let response =
        super::dispatch::delegate(&runtime, json!({"tasks": [{"goal": "fail-marker"}]})).await;
    let value: serde_json::Value = serde_json::from_str(&response).unwrap();
    let delegation_id = value["delegation_id"].as_str().unwrap().to_string();
    let subagent_id = value["subagent_ids"][0].as_str().unwrap().to_string();
    server.wait_started(&["fail-marker"]).await;
    server.release_fail("fail-marker");
    let notice = next_notice(&mut harness).await;
    assert_eq!(notice.delivery_id.as_deref(), Some(subagent_id.as_str()));
    assert!(notice.text.contains("status=failed"), "{}", notice.text);
    assert!(
        notice.text.contains("本批已全部结束（1/1）"),
        "{}",
        notice.text
    );
    let store = harness.state.sessions.store().clone();
    let delegation = store
        .get_subagent_delegation(&delegation_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(delegation.status, "failed", "{delegation:?}");
    let runs = store.list_subagent_runs(&delegation_id).await.unwrap();
    assert_eq!(runs[0].status, "failed");
    harness.cleanup();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn panicking_child_still_delivers_failed_incremental_notice() {
    let server = spawn(Vec::new()).await;
    let mut harness = harness(server.port, |_| {}).await;
    let runtime = harness.runtime();
    let response = super::dispatch::delegate(
        &runtime,
        json!({"tasks": [{"goal": "__test_panic_child__"}]}),
    )
    .await;
    let value: serde_json::Value = serde_json::from_str(&response).unwrap();
    let delegation_id = value["delegation_id"].as_str().unwrap().to_string();
    let subagent_id = value["subagent_ids"][0].as_str().unwrap().to_string();
    let notice = next_notice(&mut harness).await;
    assert_eq!(notice.delivery_id.as_deref(), Some(subagent_id.as_str()));
    assert!(notice.text.contains("status=failed"), "{}", notice.text);
    assert!(
        notice.text.contains("subagent task panicked"),
        "{}",
        notice.text
    );
    assert!(
        notice.text.contains("本批已全部结束（1/1）"),
        "{}",
        notice.text
    );
    let store = harness.state.sessions.store().clone();
    let delegation = store
        .get_subagent_delegation(&delegation_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(delegation.status, "failed", "{delegation:?}");
    let runs = store.list_subagent_runs(&delegation_id).await.unwrap();
    assert_eq!(runs[0].status, "failed");
    let parsed: SubagentResult =
        serde_json::from_str(runs[0].result_json.as_deref().expect("result payload")).unwrap();
    assert_eq!(parsed.exit_reason, "error");
    assert!(parsed.error.unwrap().contains("panicked"));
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
    assert!(value["runs"][0]["delivered_at"].is_null(), "{value}");
    assert_eq!(value["context_window"], 128_000, "{value}");

    // Reading is side-effect free: the notice still counts as undelivered.
    store
        .mark_subagent_run_delivered("sa-0-result")
        .await
        .unwrap();
    let again = super::dispatch::delegate(
        &runtime,
        json!({"action": "result", "delegation_id": "deleg_result"}),
    )
    .await;
    let again: serde_json::Value = serde_json::from_str(&again).unwrap();
    assert!(again["runs"][0]["delivered_at"].is_string(), "{again}");
    assert!(
        again["delegation"]["delivered_at"].is_null(),
        "a sibling run is still undelivered: {again}"
    );
    store
        .mark_subagent_run_delivered("sa-1-result")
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
    let delivery_id = "sa-0-cancelled".to_string();
    store
        .create_subagent_delegation("deleg_cancelled", &harness.session.id, None)
        .await
        .unwrap();
    let submission_id = format!("subagent-delivery:{delivery_id}");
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
        delivery_id: Some(delivery_id.clone()),
    });
    let delivered =
        crate::daemon::start_notice_turn(harness.state.clone(), harness.session.clone())
            .await
            .unwrap();
    assert_eq!(delivered, vec![delivery_id]);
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
async fn single_notice_budget_keeps_the_whole_batch_share() {
    let server = spawn(Vec::new()).await;
    let harness = harness(server.port, |config| {
        config.context_window = 4_000;
        config.delegation.max_summary_chars = 24_000;
    })
    .await;
    let summary = "line\n".repeat(1_500);
    // A one-result request gets the full context share.
    let mut alone = vec![result("sa-0-share", Some(&summary))];
    apply_summary_budget(
        &mut alone,
        &harness.session,
        &harness.state.paths,
        4_000,
        None,
        24_000,
    );
    assert!(!alone[0].summary_truncated, "{:?}", alone[0].summary);
    // An incremental notice in a two-task batch gets only its half share and
    // spills the full summary instead of consuming the sibling's headroom.
    let mut shared = vec![result("sa-1-share", Some(&summary))];
    apply_summary_budget_shared(
        &mut shared,
        &harness.session,
        &harness.state.paths,
        4_000,
        None,
        24_000,
        2,
    );
    assert!(shared[0].summary_truncated, "{:?}", shared[0].summary);
    let path = shared[0].summary_full_path.clone().expect("spill path");
    assert_eq!(std::fs::read_to_string(path).unwrap(), summary);
    assert!(
        shared[0]
            .summary
            .as_deref()
            .unwrap()
            .contains("[... middle omitted ...]")
    );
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
        notice_rx.try_recv().is_err(),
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
    let delegation_id = value["delegation_id"].as_str().unwrap().to_string();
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
        notice.text.contains("本批已全部结束（1/1）"),
        "{}",
        notice.text
    );
    assert!(
        wait_for(|| harness.state.subagents.list(&harness.session.id).is_empty()).await,
        "the finished child must leave the registry"
    );
    let store = harness.state.sessions.store().clone();
    let delegation = store
        .get_subagent_delegation(&delegation_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(delegation.status, "failed", "{delegation:?}");
    let runs = store.list_subagent_runs(&delegation_id).await.unwrap();
    assert_eq!(runs[0].status, "interrupted");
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
