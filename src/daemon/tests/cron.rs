use super::*;
use crate::config::CronConfig;
use crate::cron::jobs::{self, NewJob};
use crate::cron::scheduler;
use crate::cron::service::{CronService, CronTrigger};
use crate::tools::{self, ToolRuntime};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;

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

/// AppState wired with an in-memory cron service and trigger channel.
async fn test_state(
    dir: &std::path::Path,
    api_port: u16,
    cron: CronConfig,
    telegram: TelegramConfig,
) -> (Arc<AppState>, mpsc::UnboundedReceiver<CronTrigger>) {
    let paths = test_paths(dir);
    paths.ensure().unwrap();
    let workspace = dir.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let config = Config {
        api_base: format!("http://127.0.0.1:{api_port}/v1"),
        api_key: "test".to_string(),
        model: "m".to_string(),
        context_window: 128_000,
        workspace: workspace.clone(),
        telegram,
        cron,
        ..Config::default()
    };
    let store = Store::open(&paths).await.unwrap();
    let (service, trigger_rx) = CronService::new(&paths, &config).await.unwrap();
    let state = Arc::new(AppState {
        sessions: SessionManager::new(store, workspace, dir.join("shell"), dir.join("attachments")),
        cron: service,
        config,
        memory_bank: crate::memory_bank::MemoryBank::new(&paths),
        paths,
        shutdown: CancellationToken::new(),
        processes: ProcessRegistry::default(),
        subagents: crate::subagent::registry::SubagentRegistry::default(),
        update: Arc::new(std::sync::Mutex::new(UpdateInfo::default())),
        instance_id: Uuid::new_v4().to_string(),
        providers: std::sync::Mutex::new(HashMap::new()),
        tool_payloads: std::sync::Mutex::new(HashMap::new()),
        telegram_client: std::sync::OnceLock::new(),
        telegram_albums: crate::telegram::album::Albums::default(),
        telegram_health: std::sync::Mutex::new(AdapterHealth::disabled()),
        webui: Arc::new(crate::webui::WebuiHub::new()),
        ipc_token: None,
        handoff_requested: AtomicBool::new(false),
        auto_title: false,
    });
    (state, trigger_rx)
}

fn temp_dir(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("pish-{label}-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// SSE server that answers every request with one fixed text reply.
async fn fake_reply_stream(content: &'static str) -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(AtomicUsize::new(0));
    let counter = requests.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            counter.fetch_add(1, Ordering::SeqCst);
            let _ = crate::turn_loop::test_support::read_request(&mut socket).await;
            if socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
                )
                .await
                .is_err()
            {
                continue;
            }
            let chunk = serde_json::json!({
                "id": "x",
                "object": "chat.completion.chunk",
                "created": 0,
                "model": "m",
                "choices": [{"index": 0, "delta": {"content": content}, "finish_reason": null}]
            });
            let done = serde_json::json!({
                "id": "x",
                "object": "chat.completion.chunk",
                "created": 0,
                "model": "m",
                "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]
            });
            let _ = socket
                .write_all(format!("data: {chunk}\n\ndata: {done}\n\ndata: [DONE]\n\n").as_bytes())
                .await;
            let _ = socket.flush().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
            let _ = socket.shutdown().await;
        }
    });
    (port, requests)
}

/// SSE server that streams one chunk then stalls, keeping the run in flight.
async fn fake_slow_reply_stream() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let _ = crate::turn_loop::test_support::read_request(&mut socket).await;
            if socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
                )
                .await
                .is_err()
            {
                continue;
            }
            let first = "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"},\"finish_reason\":null}]}\n\n";
            let _ = socket.write_all(first.as_bytes()).await;
            let _ = socket.flush().await;
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
    port
}

async fn wait_idle(state: &Arc<AppState>, job_id: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while state.cron.is_running(job_id) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "cron job {job_id} did not finish in time"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn force_due(state: &Arc<AppState>, job_id: &str) {
    state
        .cron
        .jobs
        .update(|all| {
            if let Some(job) = all.iter_mut().find(|job| job.id == job_id) {
                job.next_run_at = Some(chrono::Utc::now().to_rfc3339());
                job.enabled = true;
                job.state = "scheduled".to_string();
            }
            Ok(())
        })
        .unwrap();
}

fn write_script(dir: &std::path::Path, stem: &str, unix: &str, windows: &str) -> String {
    if cfg!(windows) {
        let path = dir.join(format!("{stem}.ps1"));
        std::fs::write(&path, windows).unwrap();
        path.display().to_string()
    } else {
        let path = dir.join(format!("{stem}.sh"));
        std::fs::write(&path, unix).unwrap();
        path.display().to_string()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prune_cron_sessions_removes_tree_and_dirs() {
    let dir = temp_dir("cron-prune");
    let (api_port, _requests) = fake_reply_stream("ok").await;
    let (state, _trigger_rx) = test_state(
        &dir,
        api_port,
        CronConfig::default(),
        TelegramConfig::default(),
    )
    .await;
    let store = state.sessions.store().clone();
    let workspace = dir.join("ws");

    let old = state
        .sessions
        .create_cron(
            "m",
            "system".to_string(),
            workspace.clone(),
            None,
            "old",
            "webui",
            "job-old",
            "run-old",
        )
        .await
        .unwrap();
    // Distinct `updated_at` values: retention orders by recency.
    tokio::time::sleep(Duration::from_millis(20)).await;
    let child = state
        .sessions
        .create_with_kind(
            "m",
            "system".to_string(),
            workspace.clone(),
            None,
            "child",
            "subagent",
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    let newest = state
        .sessions
        .create_cron(
            "m",
            "system".to_string(),
            workspace,
            None,
            "newest",
            "webui",
            "job-new",
            "run-new",
        )
        .await
        .unwrap();
    store
        .create_subagent_delegation("delegation", &old.id, None)
        .await
        .unwrap();
    store
        .create_subagent_run("subagent", "delegation", &child.id, 0, "goal")
        .await
        .unwrap();
    for id in [&old.id, &child.id] {
        std::fs::create_dir_all(dir.join("shell").join(id)).unwrap();
        std::fs::create_dir_all(dir.join("attachments").join(id)).unwrap();
    }
    store
        .add_usage(&old.id, &crate::usage::TokenUsage::new(10, 5), 0.1)
        .await
        .unwrap();
    store
        .add_usage(&child.id, &crate::usage::TokenUsage::new(4, 2), 0.04)
        .await
        .unwrap();
    store
        .add_usage(&newest.id, &crate::usage::TokenUsage::new(2, 1), 0.02)
        .await
        .unwrap();
    let old_run = state
        .cron
        .store
        .create_execution("job-old", "tick", None)
        .await
        .unwrap();
    state
        .cron
        .store
        .set_execution_session(&old_run, &old.id)
        .await
        .unwrap();
    state
        .cron
        .store
        .finish_execution(
            &old_run,
            "completed",
            None,
            None,
            Some("delivered"),
            Some("old run result"),
        )
        .await
        .unwrap();

    let removed = state.prune_cron_sessions(1).await.unwrap();
    assert_eq!(removed, 1, "only the oldest cron session is trimmed");
    assert!(store.get_session(&old.id).await.unwrap().is_none());
    assert!(
        store.get_session(&child.id).await.unwrap().is_none(),
        "the delegated child row goes with the parent"
    );
    assert!(store.get_session(&newest.id).await.unwrap().is_some());
    assert!(
        store.get_subagent_run("subagent").await.unwrap().is_none(),
        "the ledger row is cascaded away with the child session"
    );
    assert!(!dir.join("shell").join(&old.id).exists());
    assert!(!dir.join("attachments").join(&old.id).exists());
    assert!(!dir.join("shell").join(&child.id).exists());
    assert!(!dir.join("attachments").join(&child.id).exists());
    let totals = store.usage_totals().await.unwrap();
    assert_eq!(totals.prompt_tokens, 16);
    assert_eq!(totals.completion_tokens, 8);
    assert_eq!(totals.total_tokens, 24);
    assert!((totals.estimated_cost_usd - 0.16).abs() < 1e-9);
    let pruned_run = state
        .cron
        .store
        .get_execution(&old_run)
        .await
        .unwrap()
        .unwrap();
    assert!(pruned_run.session_id.is_none());
    assert!(pruned_run.session_cleared);
    assert_eq!(
        pruned_run.result_text.as_deref(),
        Some("old run result"),
        "pruning the session must keep the run result readable"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cron_tick_runs_agent_job() {
    let dir = temp_dir("cron-agent");
    let (port, requests) = fake_reply_stream("cron-reply").await;
    let (state, _trigger_rx) =
        test_state(&dir, port, CronConfig::default(), TelegramConfig::default()).await;
    let job = jobs::create_job(
        &state.cron.jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("say hi".to_string()),
            ..NewJob::default()
        },
        false,
    )
    .unwrap();
    force_due(&state, &job.id);

    let dispatched = scheduler::tick(&state).await.unwrap();
    assert_eq!(dispatched, 1);
    wait_idle(&state, &job.id).await;
    assert_eq!(requests.load(Ordering::SeqCst), 1);

    let rows = state
        .cron
        .store
        .list_executions(Some(&job.id), 10)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, "completed", "{rows:?}");
    assert_eq!(rows[0].result_text.as_deref(), Some("cron-reply"));
    assert!(!rows[0].session_cleared);

    let stored = state.cron.jobs.get(&job.id).unwrap().unwrap();
    assert_eq!(stored.last_status.as_deref(), Some("ok"));
    assert_eq!(stored.failure_streak, 0);
    assert!(
        stored.next_run_at.is_some(),
        "recurring job stays scheduled"
    );

    let sessions = state
        .sessions
        .list(50, crate::store::SessionListScope::IncludeCron)
        .await
        .unwrap();
    let session = sessions
        .iter()
        .find(|info| info.title == format!("cron: {}", job.name))
        .expect("cron session exists");
    assert!(
        !state.sessions.is_cached(&session.id),
        "a finished cron run must leave the in-memory cache"
    );
    let messages = state
        .sessions
        .resume(&session.id)
        .await
        .unwrap()
        .messages_snapshot();
    assert!(
        messages
            .iter()
            .any(|message| message.role == "assistant" && message.content.contains("cron-reply")),
        "{messages:?}"
    );

    let output = stored.last_output_path.expect("output path recorded");
    assert!(std::path::Path::new(&output).exists(), "{output}");
    let document = std::fs::read_to_string(&output).unwrap();
    assert!(document.contains("## Response"), "{document}");
    assert!(document.contains("cron-reply"), "{document}");
    assert!(document.contains("**Mode:** agent"), "{document}");

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cron_no_agent_script_delivers_stdout() {
    let dir = temp_dir("cron-noagent");
    let (port, _requests) = fake_reply_stream("unused").await;
    let telegram = TelegramConfig {
        bot_token: "token".to_string(),
        allowed_user_id: Some(42),
        ..TelegramConfig::default()
    };
    let (state, _trigger_rx) = test_state(&dir, port, CronConfig::default(), telegram).await;

    let script = write_script(
        &dir,
        "watchdog",
        "#!/usr/bin/env bash\necho watchdog-ok\n",
        "Write-Output watchdog-ok\n",
    );
    let job = jobs::create_job(
        &state.cron.jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            origin_channel: Some("webui".to_string()),
            script: Some(script),
            no_agent: true,
            deliver: Some("webui".to_string()),
            ..NewJob::default()
        },
        true,
    )
    .unwrap();
    force_due(&state, &job.id);
    assert_eq!(scheduler::tick(&state).await.unwrap(), 1);
    wait_idle(&state, &job.id).await;

    let notifications = state
        .sessions
        .store()
        .list_notifications("webui", 10, 0, false)
        .await
        .unwrap();
    assert_eq!(notifications.len(), 1, "{notifications:?}");
    assert!(
        notifications[0].body.contains("watchdog-ok"),
        "{}",
        notifications[0].body
    );
    assert!(
        notifications[0].body.contains("Cronjob Response"),
        "{}",
        notifications[0].body
    );
    let stored = state.cron.jobs.get(&job.id).unwrap().unwrap();
    assert_eq!(stored.last_status.as_deref(), Some("ok"));

    // Empty stdout stays silent: no agent, no delivery.
    let quiet = write_script(&dir, "quiet", "#!/usr/bin/env bash\nexit 0\n", "exit 0\n");
    let quiet_job = jobs::create_job(
        &state.cron.jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            origin_channel: Some("webui".to_string()),
            script: Some(quiet),
            no_agent: true,
            deliver: Some("webui".to_string()),
            ..NewJob::default()
        },
        true,
    )
    .unwrap();
    force_due(&state, &quiet_job.id);
    assert_eq!(scheduler::tick(&state).await.unwrap(), 1);
    wait_idle(&state, &quiet_job.id).await;
    assert_eq!(
        state
            .sessions
            .store()
            .list_notifications("webui", 10, 0, false)
            .await
            .unwrap()
            .len(),
        1,
        "quiet script must not send"
    );
    let quiet_rows = state
        .cron
        .store
        .list_executions(Some(&quiet_job.id), 5)
        .await
        .unwrap();
    assert_eq!(quiet_rows[0].status, "completed");
    assert_eq!(quiet_rows[0].delivery_outcome.as_deref(), Some("skipped"));
    assert!(quiet_rows[0].result_text.is_none());

    let rows = state
        .cron
        .store
        .list_executions(Some(&job.id), 5)
        .await
        .unwrap();
    assert_eq!(rows[0].result_text.as_deref(), Some("watchdog-ok"));
    assert!(
        rows[0].session_id.is_none(),
        "script runs never create a session"
    );
    assert!(!rows[0].session_cleared);

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn due_scan_skips_inflight_and_respects_parallel() {
    let dir = temp_dir("cron-parallel");
    let port = fake_slow_reply_stream().await;
    let cron = CronConfig {
        max_parallel_jobs: Some(1),
        ..CronConfig::default()
    };
    let (state, _trigger_rx) = test_state(&dir, port, cron, TelegramConfig::default()).await;
    let first = jobs::create_job(
        &state.cron.jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("first".to_string()),
            ..NewJob::default()
        },
        false,
    )
    .unwrap();
    let second = jobs::create_job(
        &state.cron.jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("second".to_string()),
            ..NewJob::default()
        },
        false,
    )
    .unwrap();
    force_due(&state, &first.id);
    force_due(&state, &second.id);

    assert_eq!(scheduler::tick(&state).await.unwrap(), 1, "one permit only");
    let running = state.cron.running_ids();
    assert_eq!(running.len(), 1, "{running:?}");
    let running_id = running[0].clone();

    // A second tick must not start the in-flight job nor exceed the limit.
    assert_eq!(scheduler::tick(&state).await.unwrap(), 0);
    assert_eq!(state.cron.running_ids().len(), 1);
    let total_rows = state.cron.store.list_executions(None, 50).await.unwrap();
    assert_eq!(
        total_rows.len(),
        1,
        "only one execution was claimed: {total_rows:?}"
    );

    assert!(state.cron.cancel(&running_id), "run is cancellable");
    wait_idle(&state, &running_id).await;
    let rows = state
        .cron
        .store
        .list_executions(Some(&running_id), 5)
        .await
        .unwrap();
    assert_eq!(rows[0].status, "cancelled", "{rows:?}");

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_trigger_respects_parallel_limit() {
    let dir = temp_dir("cron-manual-parallel");
    let port = fake_slow_reply_stream().await;
    let cron = CronConfig {
        max_parallel_jobs: Some(1),
        ..CronConfig::default()
    };
    let (state, _trigger_rx) = test_state(&dir, port, cron, TelegramConfig::default()).await;
    let first = jobs::create_job(
        &state.cron.jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("first".to_string()),
            ..NewJob::default()
        },
        false,
    )
    .unwrap();
    let second = jobs::create_job(
        &state.cron.jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("second".to_string()),
            ..NewJob::default()
        },
        false,
    )
    .unwrap();
    let trigger = |job_id: &str| CronTrigger {
        job_id: job_id.to_string(),
        prompt: None,
        source: "webui".to_string(),
    };
    scheduler::dispatch_trigger(&state, trigger(&first.id))
        .await
        .expect("first manual run starts");
    let rejected = scheduler::dispatch_trigger(&state, trigger(&second.id))
        .await
        .expect_err("manual run must respect max_parallel_jobs");
    assert!(rejected.to_string().contains("并发"), "{rejected:#}");
    assert_eq!(state.cron.running_ids(), vec![first.id.clone()]);
    let rows = state.cron.store.list_executions(None, 50).await.unwrap();
    assert!(
        rows.iter().all(|row| row.job_id != second.id),
        "rejected trigger must not create an execution: {rows:?}"
    );
    assert!(state.cron.cancel(&first.id));
    wait_idle(&state, &first.id).await;
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cron_monitor_unchanged_suppresses_second_run() {
    let dir = temp_dir("cron-monitor");
    let (port, requests) = fake_reply_stream("report body").await;
    let (state, _trigger_rx) =
        test_state(&dir, port, CronConfig::default(), TelegramConfig::default()).await;
    let state_file = dir.join("monitor-state.txt");
    std::fs::write(&state_file, "a\n").unwrap();
    let script = if cfg!(windows) {
        write_script(
            &dir,
            "monitor",
            "",
            &format!("Get-Content -LiteralPath '{}'\n", state_file.display()),
        )
    } else {
        write_script(
            &dir,
            "monitor",
            &format!("#!/usr/bin/env bash\ncat '{}'\n", state_file.display()),
            "",
        )
    };
    let job = jobs::create_job(
        &state.cron.jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("report".to_string()),
            monitor: Some(script),
            ..NewJob::default()
        },
        false,
    )
    .unwrap();

    force_due(&state, &job.id);
    assert_eq!(scheduler::tick(&state).await.unwrap(), 1);
    wait_idle(&state, &job.id).await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        1,
        "baseline runs the agent"
    );

    force_due(&state, &job.id);
    assert_eq!(scheduler::tick(&state).await.unwrap(), 1);
    wait_idle(&state, &job.id).await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        1,
        "unchanged monitor output must not call the model"
    );
    let rows = state
        .cron
        .store
        .list_executions(Some(&job.id), 5)
        .await
        .unwrap();
    assert_eq!(rows[0].status, "completed");
    assert_eq!(rows[0].delivery_outcome.as_deref(), Some("skipped"));

    std::fs::write(&state_file, "a\nb\n").unwrap();
    force_due(&state, &job.id);
    assert_eq!(scheduler::tick(&state).await.unwrap(), 1);
    wait_idle(&state, &job.id).await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        2,
        "changed output runs again"
    );
    let sessions = state
        .sessions
        .list(50, crate::store::SessionListScope::IncludeCron)
        .await
        .unwrap();
    let session = sessions
        .iter()
        .find(|info| info.title == format!("cron: {}", job.name))
        .unwrap();
    let messages = state
        .sessions
        .resume(&session.id)
        .await
        .unwrap()
        .messages_snapshot();
    let prompt = messages
        .iter()
        .find(|message| message.role == "user")
        .map(|message| message.content.clone())
        .unwrap();
    assert!(prompt.contains("MONITOR CHANGE DETECTED"), "{prompt}");
    assert!(prompt.contains("+b"), "{prompt}");

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cronjob_tool_enforces_channel_isolation() {
    let dir = temp_dir("cron-tool-channel");
    let telegram = TelegramConfig {
        bot_token: "token".to_string(),
        allowed_user_id: Some(42),
        ..TelegramConfig::default()
    };
    let (state, _trigger_rx) = test_state(&dir, 0, CronConfig::default(), telegram).await;
    let session = state
        .sessions
        .create("m", "system".to_string())
        .await
        .unwrap();
    let runtime = |origin: Option<crate::channel::ChannelRoute>| ToolRuntime {
        paths: state.paths.clone(),
        workspace: state.config.workspace.clone(),
        store: state.sessions.store().clone(),
        session: session.clone(),
        state: state.clone(),
        excluded_tools: Vec::new(),
        origin,
        cancel: CancellationToken::new(),
        processes: state.processes.clone(),
        file_sender: None,
        cron: state.cron.clone(),
        vision: None,
        pending_images: std::sync::Mutex::new(Vec::new()),
        pending_files: std::sync::Mutex::new(Vec::new()),
        memory_failures: std::sync::Mutex::new(0),
        activity: std::sync::Arc::new(std::sync::Mutex::new(tokio::time::Instant::now())),
        events: crate::turn::turn_events().0,
        clarify_timeout: std::time::Duration::from_secs(300),
        clarify_available: true,
    };
    let webui_origin = Some(crate::channel::ChannelRoute::WebUi {
        session_id: session.id.clone(),
    });
    let webui = runtime(webui_origin);
    let created = tools::execute(
        &webui,
        "cronjob_manage",
        json!({"action": "create", "schedule": "every 5m", "prompt": "webui job"}),
    )
    .await;
    let created: Value = serde_json::from_str(&created).unwrap();
    assert_eq!(created["job"]["origin_channel"], "webui", "{created}");
    assert_eq!(created["job"]["deliver"], "webui", "{created}");
    let webui_job_id = created["job"]["id"].as_str().unwrap().to_string();

    let rejected = tools::execute(
        &webui,
        "cronjob_manage",
        json!({
            "action": "create",
            "schedule": "every 5m",
            "prompt": "cross channel",
            "deliver": "telegram"
        }),
    )
    .await;
    assert!(rejected.contains("不匹配"), "{rejected}");

    let telegram_runtime = runtime(Some(crate::channel::ChannelRoute::Telegram { chat_id: 42 }));
    let listed = tools::execute(
        &telegram_runtime,
        "cronjob_manage",
        json!({"action": "list"}),
    )
    .await;
    let listed: Value = serde_json::from_str(&listed).unwrap();
    assert!(
        !listed["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|job| job["id"] == webui_job_id.as_str()),
        "{listed}"
    );
    let removed = tools::execute(
        &telegram_runtime,
        "cronjob_manage",
        json!({"action": "remove", "job_id": webui_job_id}),
    )
    .await;
    assert!(removed.contains("未找到"), "{removed}");

    let telegram_created = tools::execute(
        &telegram_runtime,
        "cronjob_manage",
        json!({"action": "create", "schedule": "every 5m", "prompt": "telegram job"}),
    )
    .await;
    let telegram_created: Value = serde_json::from_str(&telegram_created).unwrap();
    assert_eq!(
        telegram_created["job"]["origin_channel"], "telegram",
        "{telegram_created}"
    );
    assert_eq!(
        telegram_created["job"]["deliver"], "telegram",
        "{telegram_created}"
    );
    let listed = tools::execute(&webui, "cronjob_manage", json!({"action": "list"})).await;
    let listed: Value = serde_json::from_str(&listed).unwrap();
    assert_eq!(listed["jobs"].as_array().unwrap().len(), 1, "{listed}");
    assert_eq!(listed["jobs"][0]["id"], webui_job_id.as_str(), "{listed}");

    let webui_exec = state
        .cron
        .store
        .create_execution(&webui_job_id, "manual", None)
        .await
        .unwrap();
    let telegram_job_id = telegram_created["job"]["id"].as_str().unwrap().to_string();
    let telegram_exec = state
        .cron
        .store
        .create_execution(&telegram_job_id, "manual", None)
        .await
        .unwrap();
    let webui_runs: Value = serde_json::from_str(
        &tools::execute(&webui, "cronjob_manage", json!({"action": "runs"})).await,
    )
    .unwrap();
    let runs = webui_runs["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1, "{webui_runs}");
    assert_eq!(runs[0]["id"], webui_exec.as_str(), "{webui_runs}");
    assert!(!runs.iter().any(|row| row["id"] == telegram_exec.as_str()));

    let webui_status: Value = serde_json::from_str(
        &tools::execute(&webui, "cronjob_manage", json!({"action": "status"})).await,
    )
    .unwrap();
    assert_eq!(webui_status["jobs"], 1, "{webui_status}");
    let webui_doctor: Value = serde_json::from_str(
        &tools::execute(&webui, "cronjob_manage", json!({"action": "doctor"})).await,
    )
    .unwrap();
    assert_eq!(webui_doctor["jobs"], 1, "{webui_doctor}");

    state
        .cron
        .store
        .upsert_incident(&webui_job_id, "webui failure", None, false)
        .await
        .unwrap();
    state
        .cron
        .store
        .upsert_incident(&telegram_job_id, "telegram failure", None, false)
        .await
        .unwrap();
    let all_incidents = state.cron.store.list_incidents(None).await.unwrap();
    let webui_incident_id = all_incidents
        .iter()
        .find(|row| row.job_id == webui_job_id)
        .unwrap()
        .id
        .clone();
    let telegram_incident_id = all_incidents
        .iter()
        .find(|row| row.job_id == telegram_job_id)
        .unwrap()
        .id
        .clone();
    let telegram_incidents: Value = serde_json::from_str(
        &tools::execute(
            &telegram_runtime,
            "cronjob_manage",
            json!({"action": "incidents"}),
        )
        .await,
    )
    .unwrap();
    let incident_rows = telegram_incidents["incidents"].as_array().unwrap();
    assert_eq!(incident_rows.len(), 1, "{telegram_incidents}");
    assert_eq!(incident_rows[0]["id"], telegram_incident_id.as_str());
    let cross_ack = tools::execute(
        &telegram_runtime,
        "cronjob_manage",
        json!({"action": "incidents", "incident_id": webui_incident_id}),
    )
    .await;
    assert!(cross_ack.contains("未找到"), "{cross_ack}");

    drop(session);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cronjob_tool_create_list_pause_run_cancel() {
    let dir = temp_dir("cron-tool");
    let (state, _trigger_rx) =
        test_state(&dir, 0, CronConfig::default(), TelegramConfig::default()).await;
    let session = state
        .sessions
        .create("m", "system".to_string())
        .await
        .unwrap();
    let runtime = ToolRuntime {
        paths: state.paths.clone(),
        workspace: state.config.workspace.clone(),
        store: state.sessions.store().clone(),
        session: session.clone(),
        state: state.clone(),
        excluded_tools: Vec::new(),
        origin: None,
        cancel: CancellationToken::new(),
        processes: state.processes.clone(),
        file_sender: None,
        cron: state.cron.clone(),
        vision: None,
        pending_images: std::sync::Mutex::new(Vec::new()),
        pending_files: std::sync::Mutex::new(Vec::new()),
        memory_failures: std::sync::Mutex::new(0),
        activity: std::sync::Arc::new(std::sync::Mutex::new(tokio::time::Instant::now())),
        events: crate::turn::turn_events().0,
        clarify_timeout: std::time::Duration::from_secs(300),
        clarify_available: true,
    };

    let created = tools::execute(
        &runtime,
        "cronjob_manage",
        json!({"action": "create", "schedule": "every 5m", "prompt": "hello"}),
    )
    .await;
    let created: Value = serde_json::from_str(&created).unwrap();
    let job_id = created["job"]["id"].as_str().unwrap().to_string();
    assert_eq!(created["job"]["state"], "scheduled", "{created}");

    let listed = tools::execute(&runtime, "cronjob_manage", json!({"action": "list"})).await;
    let listed: Value = serde_json::from_str(&listed).unwrap();
    assert!(
        listed["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|job| job["id"] == job_id.as_str()),
        "{listed}"
    );

    let paused = tools::execute(
        &runtime,
        "cronjob_manage",
        json!({"action": "pause", "job_id": job_id, "reason": "test"}),
    )
    .await;
    let paused: Value = serde_json::from_str(&paused).unwrap();
    assert_eq!(paused["job"]["state"], "paused", "{paused}");

    let resumed = tools::execute(
        &runtime,
        "cronjob_manage",
        json!({"action": "resume", "job_id": job_id}),
    )
    .await;
    let resumed: Value = serde_json::from_str(&resumed).unwrap();
    assert_eq!(resumed["job"]["state"], "scheduled", "{resumed}");

    let started = tools::execute(
        &runtime,
        "cronjob_manage",
        json!({"action": "run", "job_id": job_id}),
    )
    .await;
    let started: Value = serde_json::from_str(&started).unwrap();
    assert_eq!(started["status"], "started", "{started}");

    // While the job is in flight, `run` refuses and `cancel` works.
    state.cron.begin(&job_id, "exec-test").unwrap();
    let busy = tools::execute(
        &runtime,
        "cronjob_manage",
        json!({"action": "run", "job_id": job_id}),
    )
    .await;
    assert!(busy.contains("already running"), "{busy}");

    let cancelled = tools::execute(
        &runtime,
        "cronjob_manage",
        json!({"action": "cancel", "job_id": job_id}),
    )
    .await;
    let cancelled: Value = serde_json::from_str(&cancelled).unwrap();
    assert_eq!(cancelled["ok"], true, "{cancelled}");
    state.cron.finish(&job_id, "exec-test");

    let cancelled = tools::execute(
        &runtime,
        "cronjob_manage",
        json!({"action": "cancel", "job_id": job_id}),
    )
    .await;
    let cancelled: Value = serde_json::from_str(&cancelled).unwrap();
    assert_eq!(cancelled["ok"], false, "{cancelled}");

    let exec_id = state
        .cron
        .store
        .create_execution(&job_id, "test", None)
        .await
        .unwrap();
    let cron_session = state
        .sessions
        .create_cron(
            "m",
            "system".to_string(),
            state.config.workspace.clone(),
            None,
            "cron: tool cleanup",
            "local",
            &job_id,
            &exec_id,
        )
        .await
        .unwrap();
    state
        .cron
        .store
        .set_execution_session(&exec_id, &cron_session.id)
        .await
        .unwrap();
    let notification = state
        .sessions
        .store()
        .insert_notification(crate::notifications::NewNotification {
            channel: "webui".to_string(),
            target: "inbox".to_string(),
            kind: "cron_result".to_string(),
            title: "tool cleanup".to_string(),
            body: "done".to_string(),
            source_session_id: Some(cron_session.id.clone()),
            source_job_id: Some(job_id.clone()),
            source_run_id: Some(exec_id.clone()),
            files: Vec::new(),
        })
        .await
        .unwrap();

    let removed = tools::execute(
        &runtime,
        "cronjob_manage",
        json!({"action": "remove", "job_id": job_id}),
    )
    .await;
    assert!(removed.contains("removed"), "{removed}");
    assert!(
        state
            .sessions
            .store()
            .get_session(&cron_session.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        state
            .cron
            .store
            .get_execution(&exec_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        state
            .sessions
            .store()
            .get_notification(&notification.id)
            .await
            .unwrap()
            .is_none()
    );

    drop(cron_session);
    drop(session);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

/// End-to-end through `tools::execute` for the read/diagnostic cron actions.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cronjob_tool_status_runs_incidents_notepad_doctor() {
    let dir = temp_dir("cron-tool-ops");
    let (state, _trigger_rx) =
        test_state(&dir, 0, CronConfig::default(), TelegramConfig::default()).await;
    let session = state
        .sessions
        .create("m", "system".to_string())
        .await
        .unwrap();
    let runtime = ToolRuntime {
        paths: state.paths.clone(),
        workspace: state.config.workspace.clone(),
        store: state.sessions.store().clone(),
        session: session.clone(),
        state: state.clone(),
        excluded_tools: Vec::new(),
        origin: None,
        cancel: CancellationToken::new(),
        processes: state.processes.clone(),
        file_sender: None,
        cron: state.cron.clone(),
        vision: None,
        pending_images: std::sync::Mutex::new(Vec::new()),
        pending_files: std::sync::Mutex::new(Vec::new()),
        memory_failures: std::sync::Mutex::new(0),
        activity: std::sync::Arc::new(std::sync::Mutex::new(tokio::time::Instant::now())),
        events: crate::turn::turn_events().0,
        clarify_timeout: std::time::Duration::from_secs(300),
        clarify_available: true,
    };

    let created = tools::execute(
        &runtime,
        "cronjob_manage",
        json!({"action": "create", "schedule": "every 5m", "prompt": "hello", "grace_minutes": 5}),
    )
    .await;
    let created: Value = serde_json::from_str(&created).unwrap();
    let job_id = created["job"]["id"].as_str().unwrap().to_string();
    let job = state.cron.jobs.resolve(&job_id).unwrap();
    assert_eq!(job.grace_minutes, Some(5));

    let bad_grace = tools::execute(
        &runtime,
        "cronjob_manage",
        json!({"action": "create", "schedule": "every 5m", "prompt": "hello", "grace_minutes": 1500}),
    )
    .await;
    assert!(
        bad_grace.contains("grace_minutes 不能超过 1440"),
        "{bad_grace}"
    );

    let tick = tools::execute(&runtime, "cronjob_manage", json!({"action": "tick"})).await;
    let tick: Value = serde_json::from_str(&tick).unwrap();
    assert_eq!(tick["executed"], 0, "{tick}");

    let status = tools::execute(&runtime, "cronjob_manage", json!({"action": "status"})).await;
    let status: Value = serde_json::from_str(&status).unwrap();
    assert_eq!(status["jobs"], 1, "{status}");
    assert!(status.get("running").is_some(), "{status}");

    let runs = tools::execute(
        &runtime,
        "cronjob_manage",
        json!({"action": "runs", "job_id": job_id}),
    )
    .await;
    let runs: Value = serde_json::from_str(&runs).unwrap();
    assert_eq!(runs["runs"].as_array().unwrap().len(), 0, "{runs}");

    let incidents =
        tools::execute(&runtime, "cronjob_manage", json!({"action": "incidents"})).await;
    let incidents: Value = serde_json::from_str(&incidents).unwrap();
    assert_eq!(
        incidents["incidents"].as_array().unwrap().len(),
        0,
        "{incidents}"
    );
    let bad_state = tools::execute(
        &runtime,
        "cronjob_manage",
        json!({"action": "incidents", "state": "bogus"}),
    )
    .await;
    assert!(bad_state.contains("未知 incident 状态"), "{bad_state}");

    let set = tools::execute(
        &runtime,
        "cronjob_manage",
        json!({"action": "notepad", "notepad_action": "set", "job_id": job_id, "key": "last_seen", "value": "v1.2"}),
    )
    .await;
    assert!(set.contains("\"ok\":true"), "{set}");

    let listed_notepad = tools::execute(
        &runtime,
        "cronjob_manage",
        json!({"action": "notepad", "notepad_action": "list", "job_id": job_id}),
    )
    .await;
    let listed_notepad: Value = serde_json::from_str(&listed_notepad).unwrap();
    assert_eq!(
        listed_notepad["notepad"][0][0], "last_seen",
        "{listed_notepad}"
    );
    assert_eq!(listed_notepad["notepad"][0][1], "v1.2", "{listed_notepad}");

    let deleted = tools::execute(
        &runtime,
        "cronjob_manage",
        json!({"action": "notepad", "notepad_action": "delete", "job_id": job_id, "key": "last_seen"}),
    )
    .await;
    let deleted: Value = serde_json::from_str(&deleted).unwrap();
    assert_eq!(deleted["deleted"], true, "{deleted}");

    let doctor = tools::execute(&runtime, "cronjob_manage", json!({"action": "doctor"})).await;
    let doctor: Value = serde_json::from_str(&doctor).unwrap();
    assert_eq!(doctor["jobs"], 1, "{doctor}");
    assert!(doctor["issues"].as_array().unwrap().is_empty(), "{doctor}");

    let paused = tools::execute(
        &runtime,
        "cronjob_manage",
        json!({"action": "pause", "job_id": job_id}),
    )
    .await;
    let paused: Value = serde_json::from_str(&paused).unwrap();
    assert_eq!(paused["job"]["state"], "paused", "{paused}");

    let resumed = tools::execute(
        &runtime,
        "cronjob_manage",
        json!({"action": "resume", "job_id": job_id, "run_at": "now"}),
    )
    .await;
    let resumed: Value = serde_json::from_str(&resumed).unwrap();
    assert_eq!(resumed["job"]["state"], "scheduled", "{resumed}");
    assert!(
        resumed["job"]["next_run_at"].as_str().is_some(),
        "{resumed}"
    );

    drop(session);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

/// End-to-end through `tools::execute`: the dispatch name, the toolset
/// registration and the on-disk layout all have to line up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skill_manage_tool_writes_the_library_and_reads_it_back() {
    let dir = temp_dir("skill-tool");
    let (state, _trigger_rx) =
        test_state(&dir, 0, CronConfig::default(), TelegramConfig::default()).await;
    let session = state
        .sessions
        .create("m", "system".to_string())
        .await
        .unwrap();
    let runtime = ToolRuntime {
        paths: state.paths.clone(),
        workspace: state.config.workspace.clone(),
        store: state.sessions.store().clone(),
        session: session.clone(),
        state: state.clone(),
        excluded_tools: Vec::new(),
        origin: None,
        cancel: CancellationToken::new(),
        processes: state.processes.clone(),
        file_sender: None,
        cron: state.cron.clone(),
        vision: None,
        pending_images: std::sync::Mutex::new(Vec::new()),
        pending_files: std::sync::Mutex::new(Vec::new()),
        memory_failures: std::sync::Mutex::new(0),
        activity: std::sync::Arc::new(std::sync::Mutex::new(tokio::time::Instant::now())),
        events: crate::turn::turn_events().0,
        clarify_timeout: std::time::Duration::from_secs(300),
        clarify_available: true,
    };

    let content = "---\nname: rust-release\ndescription: Ship a Rust release.\n---\n\n# Rust release\n\nRun cargo publish.\n";
    let created = tools::execute(
        &runtime,
        "skill_manage",
        json!({"action": "create", "name": "rust-release", "category": "devops", "content": content}),
    )
    .await;
    let created: Value = serde_json::from_str(&created).unwrap();
    assert_eq!(created["success"], true, "{created}");
    assert_eq!(created["path"], "devops/rust-release", "{created}");

    let listed = tools::execute(&runtime, "skills_list", json!({})).await;
    let listed: Value = serde_json::from_str(&listed).unwrap();
    assert_eq!(listed["skills"][0]["name"], "rust-release", "{listed}");
    assert_eq!(listed["skills"][0]["category"], "devops", "{listed}");

    let viewed = tools::execute(&runtime, "skill_view", json!({"name": "rust-release"})).await;
    let viewed: Value = serde_json::from_str(&viewed).unwrap();
    assert_eq!(viewed["category"], "devops", "{viewed}");
    assert_eq!(viewed["path"], "devops/rust-release", "{viewed}");
    assert!(
        viewed["content"]
            .as_str()
            .unwrap()
            .contains("cargo publish"),
        "{viewed}"
    );

    let patched = tools::execute(
        &runtime,
        "skill_manage",
        json!({"action": "patch", "name": "rust-release", "old_string": "cargo publish", "new_string": "cargo publish --dry-run"}),
    )
    .await;
    let patched: Value = serde_json::from_str(&patched).unwrap();
    assert_eq!(patched["success"], true, "{patched}");

    let deleted = tools::execute(
        &runtime,
        "skill_manage",
        json!({"action": "delete", "name": "rust-release"}),
    )
    .await;
    let deleted: Value = serde_json::from_str(&deleted).unwrap();
    assert_eq!(deleted["success"], true, "{deleted}");
    assert!(!state.paths.skills.join("devops/rust-release").exists());

    drop(session);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clarify_slot_answers_once_and_rejects_stale_ids() {
    let dir = temp_dir("clarify-slot");
    let (state, _trigger_rx) =
        test_state(&dir, 0, CronConfig::default(), TelegramConfig::default()).await;
    let session = state
        .sessions
        .create("m", "system".to_string())
        .await
        .unwrap();
    let (answer_tx, answer_rx) = tokio::sync::oneshot::channel();
    let pending = crate::session::PendingClarify::new(
        "q1".to_string(),
        "pick".to_string(),
        Some(vec![
            crate::session::ClarifyChoice::new("A"),
            crate::session::ClarifyChoice::new("B"),
        ]),
        true,
        0,
        1,
        Some(42),
        answer_tx,
    );
    assert!(session.begin_clarify(pending));
    let (second_tx, _second_rx) = tokio::sync::oneshot::channel();
    assert!(!session.begin_clarify(crate::session::PendingClarify::new(
        "q2".to_string(),
        "second".to_string(),
        None,
        false,
        1,
        2,
        None,
        second_tx,
    )));
    assert_eq!(session.toggle_clarify("q1", 0).unwrap(), vec![0]);
    assert_eq!(session.toggle_clarify("q1", 1).unwrap(), vec![0, 1]);
    assert_eq!(session.toggle_clarify("q1", 0).unwrap(), vec![1]);
    assert!(session.toggle_clarify("stale", 0).is_err());
    assert!(
        session
            .answer_clarify("stale", vec!["A".to_string()])
            .is_err()
    );
    session.answer_clarify("q1", vec!["B".to_string()]).unwrap();
    assert_eq!(answer_rx.await.unwrap(), vec!["B".to_string()]);
    assert!(session.pending_clarify_info().is_none());
    assert!(session.answer_clarify("q1", vec![]).is_err());

    // Abandoning (the surface switched away) wakes the waiter as cancelled
    // instead of leaving it to time out.
    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
    assert!(session.begin_clarify(crate::session::PendingClarify::new(
        "q3".to_string(),
        "third".to_string(),
        None,
        false,
        0,
        1,
        None,
        cancel_tx,
    )));
    // A stale id must not touch the live question.
    assert!(!session.cancel_clarify("stale"));
    assert!(session.cancel_clarify("q3"));
    assert!(cancel_rx.await.is_err());
    assert!(session.pending_clarify_info().is_none());

    drop(session);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clarify_tool_round_trips_one_answer() {
    let dir = temp_dir("clarify-tool");
    let (state, _trigger_rx) =
        test_state(&dir, 0, CronConfig::default(), TelegramConfig::default()).await;
    let session = state
        .sessions
        .create("m", "system".to_string())
        .await
        .unwrap();
    let runtime = test_runtime(&state, &session);
    let mut events = runtime.events.subscribe();
    let answer_session = session.clone();
    let task = tokio::spawn(async move {
        tools::execute(
            &runtime,
            "clarify",
            json!({"questions": [{
                "question": "部署到哪？",
                "choices": ["测试", "生产"]
            }]}),
        )
        .await
    });
    let TurnEvent::ClarifyRequested { clarify_id, .. } = events.recv().await.unwrap() else {
        panic!("expected ClarifyRequested");
    };
    answer_session
        .answer_clarify(&clarify_id, vec!["测试".to_string()])
        .unwrap();
    let result: Value = serde_json::from_str(&task.await.unwrap()).unwrap();
    assert_eq!(result["outcome"], "submitted", "{result}");
    assert_eq!(result["responses"][0]["status"], "answered", "{result}");
    assert_eq!(result["responses"][0]["user_response"], "测试", "{result}");
    let TurnEvent::ClarifySettled { reason, detail, .. } = events.recv().await.unwrap() else {
        panic!("expected ClarifySettled");
    };
    assert_eq!(reason, "answered");
    assert_eq!(detail.as_deref(), Some("测试"));

    drop(session);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clarify_times_out_and_reports_the_remaining_questions() {
    let dir = temp_dir("clarify-timeout");
    let (state, _trigger_rx) =
        test_state(&dir, 0, CronConfig::default(), TelegramConfig::default()).await;
    let session = state
        .sessions
        .create("m", "system".to_string())
        .await
        .unwrap();
    let mut runtime = test_runtime(&state, &session);
    let mut events = runtime.events.subscribe();
    runtime.clarify_timeout = Duration::from_millis(50);
    let result = tools::execute(
        &runtime,
        "clarify",
        json!({"questions": [
            {"question": "a", "choices": ["x"]},
            {"question": "b"}
        ]}),
    )
    .await;
    let result: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(result["outcome"], "timed_out", "{result}");
    assert_eq!(result["responses"][0]["status"], "unanswered", "{result}");
    assert_eq!(result["responses"][1]["status"], "unanswered", "{result}");
    let _ = events.try_recv();
    let TurnEvent::ClarifySettled { reason, .. } = events.try_recv().unwrap() else {
        panic!("expected ClarifySettled");
    };
    assert_eq!(reason, "timed_out");

    drop(session);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clarify_without_a_subscriber_is_unavailable_at_once() {
    let dir = temp_dir("clarify-unavailable");
    let (state, _trigger_rx) =
        test_state(&dir, 0, CronConfig::default(), TelegramConfig::default()).await;
    let session = state
        .sessions
        .create("m", "system".to_string())
        .await
        .unwrap();
    let runtime = test_runtime(&state, &session);
    let started = std::time::Instant::now();
    let result = tools::execute(
        &runtime,
        "clarify",
        json!({"questions": [{"question": "a"}]}),
    )
    .await;
    let result: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(result["outcome"], "unavailable", "{result}");
    assert!(started.elapsed() < Duration::from_secs(1));

    drop(session);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clarify_cancellation_settles_the_card() {
    let dir = temp_dir("clarify-cancel");
    let (state, _trigger_rx) =
        test_state(&dir, 0, CronConfig::default(), TelegramConfig::default()).await;
    let session = state
        .sessions
        .create("m", "system".to_string())
        .await
        .unwrap();
    let runtime = test_runtime(&state, &session);
    let cancel = runtime.cancel.clone();
    let mut events = runtime.events.subscribe();
    let task = tokio::spawn(async move {
        tools::execute(
            &runtime,
            "clarify",
            json!({"questions": [{"question": "a", "choices": ["x"]}]}),
        )
        .await
    });
    let TurnEvent::ClarifyRequested { .. } = events.recv().await.unwrap() else {
        panic!("expected ClarifyRequested");
    };
    cancel.cancel();
    let result: Value = serde_json::from_str(&task.await.unwrap()).unwrap();
    assert_eq!(result["outcome"], "cancelled", "{result}");
    assert_eq!(result["responses"][0]["status"], "unanswered", "{result}");
    let TurnEvent::ClarifySettled { reason, .. } = events.recv().await.unwrap() else {
        panic!("expected ClarifySettled");
    };
    assert_eq!(reason, "cancelled");

    drop(session);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

/// The surface capability is explicit: a delivery-only consumer can hold a
/// subscriber and still must not park the turn on a question.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clarify_is_unavailable_without_an_interactive_surface() {
    let dir = temp_dir("clarify-no-surface");
    let (state, _trigger_rx) =
        test_state(&dir, 0, CronConfig::default(), TelegramConfig::default()).await;
    let session = state
        .sessions
        .create("m", "system".to_string())
        .await
        .unwrap();
    let mut runtime = test_runtime(&state, &session);
    // A receiver exists (the delivery sink subscribed), but nobody will
    // render or answer.
    let mut events = runtime.events.subscribe();
    runtime.clarify_available = false;
    let started = std::time::Instant::now();
    let result = tools::execute(
        &runtime,
        "clarify",
        json!({"questions": [{"question": "a", "choices": ["x", "y"]}]}),
    )
    .await;
    let result: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(result["outcome"], "unavailable", "{result}");
    assert_eq!(result["responses"][0]["status"], "unanswered", "{result}");
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(events.try_recv().is_err(), "no card was pushed");

    drop(session);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

/// A skip is a real answer with no value; the model sees `skipped`, and
/// every question keeps its slot so the order never depends on how many
/// were answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clarify_answers_and_skips_keep_question_order() {
    let dir = temp_dir("clarify-mixed");
    let (state, _trigger_rx) =
        test_state(&dir, 0, CronConfig::default(), TelegramConfig::default()).await;
    let session = state
        .sessions
        .create("m", "system".to_string())
        .await
        .unwrap();
    let runtime = test_runtime(&state, &session);
    let mut events = runtime.events.subscribe();
    let answer_session = session.clone();
    let task = tokio::spawn(async move {
        tools::execute(
            &runtime,
            "clarify",
            json!({"questions": [
                {"question": "first", "choices": ["a", "b"]},
                {"question": "second", "choices": ["c", "d"]}
            ]}),
        )
        .await
    });
    let TurnEvent::ClarifyRequested { clarify_id, .. } = events.recv().await.unwrap() else {
        panic!("expected ClarifyRequested");
    };
    answer_session
        .answer_clarify(&clarify_id, vec!["b".to_string()])
        .unwrap();
    let (clarify_id, index) = loop {
        match events.recv().await.unwrap() {
            TurnEvent::ClarifyRequested {
                clarify_id, index, ..
            } => break (clarify_id, index),
            TurnEvent::ClarifySettled { .. } => continue,
            other => panic!("unexpected event {other:?}"),
        }
    };
    assert_eq!(index, 1);
    answer_session
        .answer_clarify(&clarify_id, Vec::new())
        .unwrap();
    let result: Value = serde_json::from_str(&task.await.unwrap()).unwrap();

    assert_eq!(result["outcome"], "submitted", "{result}");
    assert_eq!(result["responses"].as_array().unwrap().len(), 2, "{result}");
    assert_eq!(result["responses"][0]["question"], "first", "{result}");
    assert_eq!(result["responses"][0]["status"], "answered", "{result}");
    assert_eq!(result["responses"][0]["user_response"], "b", "{result}");
    assert_eq!(result["responses"][1]["question"], "second", "{result}");
    assert_eq!(result["responses"][1]["status"], "skipped", "{result}");
    assert!(
        result["responses"][1]["user_response"].is_null(),
        "{result}"
    );

    drop(session);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[derive(Default)]
struct RecordingTelegramSender {
    sent: std::sync::Mutex<Vec<(i64, String)>>,
}

impl RecordingTelegramSender {
    fn messages(&self) -> Vec<(i64, String)> {
        self.sent.lock().expect("lock poisoned").clone()
    }
}

impl crate::telegram::outbox::TelegramSender for RecordingTelegramSender {
    fn send<'a>(
        &'a self,
        chat_id: i64,
        text: &'a str,
        _reply_to: Option<teloxide::types::MessageId>,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<i32>>> + Send + 'a>> {
        self.sent
            .lock()
            .expect("lock poisoned")
            .push((chat_id, text.to_string()));
        Box::pin(async { Ok(Some(1)) })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notifications_route_channels_without_crossing() {
    use crate::notifications::{self, DeliveryOutcome};
    use crate::webui::hub::HubBroadcast;

    let dir = temp_dir("notif-channel");
    let telegram = TelegramConfig {
        bot_token: "token".to_string(),
        allowed_user_id: Some(42),
        ..TelegramConfig::default()
    };
    let (state, _trigger_rx) = test_state(&dir, 0, CronConfig::default(), telegram).await;
    let mut hub = state.webui.subscribe_broadcast();

    let webui_job = jobs::create_job(
        &state.cron.jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("webui".to_string()),
            origin_channel: Some("webui".to_string()),
            ..NewJob::default()
        },
        true,
    )
    .unwrap();
    let webui_exec = state
        .cron
        .store
        .create_execution(&webui_job.id, "test", None)
        .await
        .unwrap();
    let outcome =
        notifications::deliver_cron(&state, &webui_job, &webui_exec, "webui body", &[], false)
            .await;
    assert_eq!(outcome, DeliveryOutcome::Delivered);
    let event = tokio::time::timeout(Duration::from_secs(2), hub.recv())
        .await
        .unwrap()
        .unwrap();
    let HubBroadcast::Notification {
        notification,
        unread_count,
    } = event
    else {
        panic!("expected notification broadcast");
    };
    assert_eq!(unread_count, 1);
    assert_eq!(notification.channel, "webui");
    assert_eq!(notification.target, "inbox");
    assert_eq!(notification.body, "webui body");
    assert_eq!(
        notification.source_run_id.as_deref(),
        Some(webui_exec.as_str())
    );
    assert_eq!(
        state
            .sessions
            .store()
            .unread_notification_count("webui")
            .await
            .unwrap(),
        1
    );
    assert!(
        state
            .sessions
            .store()
            .list_notifications("telegram", 10, 0, false)
            .await
            .unwrap()
            .is_empty()
    );

    let local_job = jobs::create_job(
        &state.cron.jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("local".to_string()),
            origin_channel: Some("local".to_string()),
            ..NewJob::default()
        },
        true,
    )
    .unwrap();
    let local_exec = state
        .cron
        .store
        .create_execution(&local_job.id, "test", None)
        .await
        .unwrap();
    assert_eq!(
        notifications::deliver_cron(&state, &local_job, &local_exec, "local body", &[], false)
            .await,
        DeliveryOutcome::Local
    );
    assert_eq!(
        state
            .sessions
            .store()
            .unread_notification_count("webui")
            .await
            .unwrap(),
        1
    );
    let local_rows = state
        .sessions
        .store()
        .list_notifications("local", 10, 0, false)
        .await
        .unwrap();
    assert_eq!(local_rows.len(), 1);
    assert_eq!(local_rows[0].target, "local");
    assert!(hub.try_recv().is_err(), "local delivery must not broadcast");

    let sender = RecordingTelegramSender::default();
    let telegram_job = jobs::create_job(
        &state.cron.jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("telegram".to_string()),
            origin_channel: Some("telegram".to_string()),
            ..NewJob::default()
        },
        true,
    )
    .unwrap();
    let telegram_exec = state
        .cron
        .store
        .create_execution(&telegram_job.id, "test", None)
        .await
        .unwrap();
    assert_eq!(
        notifications::deliver_cron_with_sender(
            &state,
            &telegram_job,
            &telegram_exec,
            "telegram body",
            &[],
            false,
            &sender,
        )
        .await,
        DeliveryOutcome::Delivered
    );
    assert_eq!(sender.messages(), vec![(42, "telegram body".to_string())]);
    assert_eq!(
        state
            .sessions
            .store()
            .unread_notification_count("webui")
            .await
            .unwrap(),
        1
    );
    assert!(
        state
            .sessions
            .store()
            .list_notifications("telegram", 10, 0, false)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        hub.try_recv().is_err(),
        "telegram delivery must not broadcast to WebUI"
    );

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn webui_cron_run_records_session_files_and_notification() {
    use crate::webui::hub::HubBroadcast;

    let dir = temp_dir("cron-webui-file");
    let workspace = dir.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("report.txt"), "测试文件报告内容").unwrap();
    let first = crate::turn_loop::test_support::stop_stream(
        &crate::turn_loop::test_support::tool_call_stream("send_file", r#"{"path":"report.txt"}"#),
    );
    let second = crate::turn_loop::test_support::stop_stream(
        &crate::turn_loop::test_support::text_stream("report delivered"),
    );
    let server = crate::turn_loop::test_support::spawn(vec![first, second]).await;
    let (state, _trigger_rx) = test_state(
        &dir,
        server.port,
        CronConfig::default(),
        TelegramConfig::default(),
    )
    .await;
    let mut hub = state.webui.subscribe_broadcast();
    let job = jobs::create_job(
        &state.cron.jobs,
        NewJob {
            schedule: "every 5m".to_string(),
            prompt: Some("send report".to_string()),
            origin_channel: Some("webui".to_string()),
            ..NewJob::default()
        },
        false,
    )
    .unwrap();
    force_due(&state, &job.id);
    assert_eq!(scheduler::tick(&state).await.unwrap(), 1);
    wait_idle(&state, &job.id).await;

    let rows = state
        .cron
        .store
        .list_executions(Some(&job.id), 5)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.status, "completed", "{row:?}");
    assert_eq!(row.delivery_outcome.as_deref(), Some("delivered"));
    assert_eq!(row.result_text.as_deref(), Some("report delivered"));
    let session_id = row.session_id.as_deref().expect("execution session id");
    let stored_files = crate::attachments::parse_stored_files(row.files_json.as_deref());
    assert_eq!(stored_files.len(), 1, "{row:?}");
    assert_eq!(stored_files[0].name, "report.txt");

    let session_row = state
        .sessions
        .store()
        .get_session(session_id)
        .await
        .unwrap()
        .expect("cron session row");
    assert_eq!(session_row.kind, "cron");
    assert_eq!(session_row.channel, "webui");
    assert_eq!(session_row.cron_job_id.as_deref(), Some(job.id.as_str()));
    assert_eq!(session_row.cron_run_id.as_deref(), Some(row.id.as_str()));

    let session = state.sessions.resume(session_id).await.unwrap();
    let messages = session.messages_snapshot();
    let assistant = messages
        .iter()
        .find(|message| {
            message.role == "assistant"
                && message
                    .files_json
                    .as_deref()
                    .is_some_and(|json| json.contains("report.txt"))
        })
        .expect("assistant message carries the sent file");
    let assistant_files = crate::attachments::parse_stored_files(assistant.files_json.as_deref());
    assert_eq!(assistant_files.len(), 1);
    let (_, data) =
        crate::attachments::load_upload(&state.paths, session_id, &assistant_files[0].id).unwrap();
    assert_eq!(data, "测试文件报告内容".as_bytes());

    let notifications = state
        .sessions
        .store()
        .list_notifications("webui", 10, 0, false)
        .await
        .unwrap();
    assert_eq!(notifications.len(), 1, "{notifications:?}");
    let notification = &notifications[0];
    assert_eq!(notification.source_session_id.as_deref(), Some(session_id));
    assert_eq!(notification.source_job_id.as_deref(), Some(job.id.as_str()));
    assert_eq!(notification.source_run_id.as_deref(), Some(row.id.as_str()));
    assert_eq!(
        crate::attachments::parse_stored_files(notification.files_json.as_deref()).len(),
        1
    );

    let event = tokio::time::timeout(Duration::from_secs(2), hub.recv())
        .await
        .unwrap()
        .unwrap();
    let HubBroadcast::Notification {
        notification,
        unread_count,
    } = event
    else {
        panic!("expected notification broadcast");
    };
    assert_eq!(unread_count, 1);
    assert_eq!(notification.source_session_id.as_deref(), Some(session_id));
    assert_eq!(notification.attachments.len(), 1);
    assert_eq!(
        notification.attachments[0].url,
        format!(
            "/api/conversations/{session_id}/attachments/{}",
            stored_files[0].id
        )
    );

    drop(session);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}
