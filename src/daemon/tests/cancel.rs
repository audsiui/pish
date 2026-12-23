use super::*;
use crate::daemon::notices::telegram_queue_delivery_with;
use crate::daemon::queue::restore_queued_admissions_with;
use crate::provider::user_message;
use crate::tools::{self, ToolRuntime};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;

async fn fake_slow_stream() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = crate::turn_loop::test_support::read_request(&mut socket).await;
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let first = "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n";
        socket.write_all(first.as_bytes()).await.unwrap();
        socket.flush().await.unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
    });
    port
}

async fn fake_broken_stream() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = crate::turn_loop::test_support::read_request(&mut socket).await;
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let first = "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"},\"finish_reason\":null}]}\n\n";
        socket.write_all(first.as_bytes()).await.unwrap();
        socket
            .write_all(b"data: {this is not json}\n\n")
            .await
            .unwrap();
        socket.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = socket.shutdown().await;
    });
    port
}

async fn fake_incomplete_tool_stream() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = crate::turn_loop::test_support::read_request(&mut socket).await;
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let chunk = serde_json::json!({
            "id": "x",
            "object": "chat.completion.chunk",
            "created": 0,
            "model": "m",
            "choices": [{
                "index": 0,
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": "call-1",
                        "function": {
                            "name": "write_file",
                            "arguments": "{\"path\":"
                        }
                    }]
                },
                "finish_reason": null
            }]
        });
        socket
            .write_all(format!("data: {chunk}\n\n").as_bytes())
            .await
            .unwrap();
        let done = serde_json::json!({
            "id": "x",
            "object": "chat.completion.chunk",
            "created": 0,
            "model": "m",
            "choices": [{"index": 0, "delta": {}, "finish_reason": "length"}]
        });
        socket
            .write_all(format!("data: {done}\n\ndata: [DONE]\n\n").as_bytes())
            .await
            .unwrap();
        socket.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = socket.shutdown().await;
    });
    port
}

async fn fake_text_stream() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = crate::turn_loop::test_support::read_request(&mut socket).await;
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let first = "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"notice-reply\"},\"finish_reason\":null}]}\n\n";
        socket.write_all(first.as_bytes()).await.unwrap();
        let done = "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        socket.write_all(done.as_bytes()).await.unwrap();
        socket.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = socket.shutdown().await;
    });
    port
}

async fn test_cron(paths: &PishPaths, config: &Config) -> Arc<CronService> {
    let (cron, _trigger_rx) = CronService::new(paths, config).await.unwrap();
    cron
}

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

pub(crate) fn test_runtime(state: &Arc<AppState>, session: &Arc<Session>) -> ToolRuntime {
    ToolRuntime {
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
    }
}

async fn test_app(api_port: u16) -> (Arc<AppState>, Arc<Session>) {
    test_app_with(api_port, TelegramConfig::default()).await
}

async fn test_app_with(api_port: u16, telegram: TelegramConfig) -> (Arc<AppState>, Arc<Session>) {
    let dir = std::env::temp_dir().join(format!("pish-turn-test-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = test_paths(&dir);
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
        ..Config::default()
    };
    let store = Store::open(&paths).await.unwrap();
    let cron = test_cron(&paths, &config).await;
    let state = Arc::new(AppState {
        sessions: SessionManager::new(store, workspace, dir.join("shell"), dir.join("attachments")),
        cron,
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
    let session = state
        .sessions
        .create("m", "system".to_string())
        .await
        .unwrap();
    (state, session)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_interrupts_running_turn() {
    let port = fake_slow_stream().await;
    let dir = std::env::temp_dir().join(format!("pish-stop-test-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = test_paths(&dir);
    paths.ensure().unwrap();
    let workspace = dir.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let config = Config {
        api_base: format!("http://127.0.0.1:{port}/v1"),
        api_key: "test".to_string(),
        model: "m".to_string(),
        context_window: 128_000,
        workspace: workspace.clone(),
        ..Config::default()
    };
    let store = Store::open(&paths).await.unwrap();
    let cron = test_cron(&paths, &config).await;
    let state = Arc::new(AppState {
        sessions: SessionManager::new(store, workspace, dir.join("shell"), dir.join("attachments")),
        cron,
        config,
        paths: paths.clone(),
        memory_bank: crate::memory_bank::MemoryBank::new(&paths),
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
    let session = state
        .sessions
        .create("m", "system".to_string())
        .await
        .unwrap();
    let (events, mut rx) = turn_events();
    let started = submit_turn(
        state.clone(),
        session.clone(),
        TurnInput::text("hello"),
        CancellationToken::new(),
        events,
        PromptKind::User,
        QueuePlacement::Back,
        None,
    )
    .await
    .unwrap();
    assert!(started.started);

    let mut saw_text = false;
    while let Ok(event) = rx.recv().await {
        match event {
            TurnEvent::Text { .. } => {
                saw_text = true;
                break;
            }
            TurnEvent::Failed { error, .. } => panic!("turn failed: {error}"),
            _ => {}
        }
    }
    assert!(saw_text, "没有收到流式文本");
    let _ = session.interrupt(None);
    let interrupted = tokio::time::timeout(Duration::from_secs(2), async {
        while let Ok(event) = rx.recv().await {
            if matches!(event, TurnEvent::Interrupted { .. }) {
                return true;
            }
        }
        false
    })
    .await;
    assert_eq!(
        interrupted.ok(),
        Some(true),
        "session.interrupt 未能中断运行中的回合"
    );
    let messages = session.messages_snapshot();
    assert!(
        messages.iter().any(|message| {
            message.role == "assistant"
                && message.content.contains("hi")
                && message.content.contains("interrupted")
        }),
        "中断前的 partial 没有落库: {messages:?}"
    );

    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        while let Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) = rx.recv().await
        {
        }
    })
    .await;
    drop(session);
    drop(state);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stream_failure_keeps_partial() {
    let port = fake_broken_stream().await;
    let (state, session) = test_app(port).await;
    let home = state.paths.home.clone();
    let (events, mut rx) = turn_events();
    let outcome = submit_turn(
        state.clone(),
        session.clone(),
        TurnInput::text("hello"),
        CancellationToken::new(),
        events,
        PromptKind::User,
        QueuePlacement::Back,
        None,
    )
    .await
    .unwrap();
    assert!(outcome.started);
    let mut failed = false;
    while let Ok(event) = rx.recv().await {
        match event {
            TurnEvent::Failed { .. } => {
                failed = true;
                break;
            }
            TurnEvent::Completed { .. } => break,
            _ => {}
        }
    }
    assert!(failed, "broken stream should fail the turn");
    let messages = session.messages_snapshot();
    assert!(
        messages.iter().any(|message| {
            message.role == "assistant"
                && message.content.contains("partial")
                && message.content.contains("[failed]")
        }),
        "失败前的 partial 没有落库: {messages:?}"
    );
    drop(session);
    drop(state);
    let _ = std::fs::remove_dir_all(home);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn incomplete_tool_call_is_not_executed() {
    let port = fake_incomplete_tool_stream().await;
    let config = Config {
        api_base: format!("http://127.0.0.1:{port}/v1"),
        api_key: "test".to_string(),
        model: "m".to_string(),
        workspace: std::env::temp_dir(),
        ..Config::default()
    };
    let provider = Provider::new(&config, "m");
    let turn = provider
        .stream_chat(
            vec![user_message("hi")],
            None,
            None,
            None,
            &CancellationToken::new(),
            |_| {},
            |_, _| {},
        )
        .await
        .unwrap();
    assert!(
        !turn.tool_calls_complete,
        "truncated arguments must not look complete"
    );
    assert_eq!(turn.tool_calls.len(), 1);
    assert_eq!(turn.finish_reason, crate::provider::FinishReason::Length);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notice_turn_is_admitted() {
    let port = fake_text_stream().await;
    let dir = std::env::temp_dir().join(format!("pish-notice-turn-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = test_paths(&dir);
    paths.ensure().unwrap();
    let workspace = dir.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let config = Config {
        api_base: format!("http://127.0.0.1:{port}/v1"),
        api_key: "test".to_string(),
        model: "m".to_string(),
        context_window: 128_000,
        workspace: workspace.clone(),
        ..Config::default()
    };
    let store = Store::open(&paths).await.unwrap();
    let cron = test_cron(&paths, &config).await;
    let state = Arc::new(AppState {
        sessions: SessionManager::new(store, workspace, dir.join("shell"), dir.join("attachments")),
        cron,
        config,
        paths: paths.clone(),
        memory_bank: crate::memory_bank::MemoryBank::new(&paths),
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
    let session = state
        .sessions
        .create("m", "system".to_string())
        .await
        .unwrap();
    session.push_notice(SessionNotice {
        session_id: session.id.clone(),
        origin: None,
        text: "[IMPORTANT: test notice]".to_string(),
        delivery_id: None,
    });
    let _ = start_notice_turn(state.clone(), session.clone()).await;

    // Generous: the full suite runs many timing-sensitive tests in parallel.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let mut saw_notice = false;
    let mut saw_reply = false;
    while tokio::time::Instant::now() < deadline {
        let messages = session.messages_snapshot();
        saw_notice = messages
            .iter()
            .any(|message| message.role == "user" && message.content.contains("test notice"));
        saw_reply = messages
            .iter()
            .any(|message| message.role == "assistant" && message.content.contains("notice-reply"));
        if saw_notice && saw_reply && !session.is_busy() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(saw_notice, "通知没有作为 user 消息进入会话");
    assert!(saw_reply, "通知回合没有产生 assistant 回复");
    assert!(!session.is_busy(), "通知回合结束后 session 仍为 busy");

    drop(state);
    drop(session);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_process_publishes_notice() {
    let dir = std::env::temp_dir().join(format!("pish-notice-test-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = test_paths(&dir);
    paths.ensure().unwrap();
    let workspace = dir.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let store = Store::open(&paths).await.unwrap();
    let sessions = SessionManager::new(
        store.clone(),
        workspace.clone(),
        dir.join("shell"),
        dir.join("attachments"),
    );
    let session = sessions.create("m", "system".to_string()).await.unwrap();
    let cwd = dir.join("bg-cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    let (cwd, env, script_dir) = {
        let mut shell = session.shell.lock().await;
        let command = if cfg!(windows) {
            format!(
                "Set-Location -LiteralPath '{}'; $env:PISH_BG_TEST='ok'",
                cwd.display()
            )
        } else {
            format!("cd '{}' && export PISH_BG_TEST=ok", cwd.display())
        };
        let out = shell
            .run(&command, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out.exit_code, Some(0), "{}", out.output);
        (shell.cwd(), shell.env_snapshot(), shell.state_dir())
    };
    assert_eq!(
        env.as_ref()
            .and_then(|env| env.get("PISH_BG_TEST").cloned()),
        Some("ok".to_string())
    );
    let (tx, mut rx) = mpsc::unbounded_channel();
    let registry = ProcessRegistry::with_notice_sender(tx);
    let command = if cfg!(windows) {
        "Write-Output pish-notice; Write-Output $env:PISH_BG_TEST; (Get-Location).Path"
    } else {
        "echo pish-notice; printf '%s' \"$PISH_BG_TEST\"; pwd"
    };
    let info = registry
        .start(
            crate::process::ProcessRequest {
                command: command.to_string(),
                cwd,
                env,
                script_dir,
                notify: true,
            },
            session.clone(),
            store.clone(),
            Some(crate::channel::ChannelRoute::Telegram { chat_id: 42 }),
        )
        .await
        .unwrap();

    let notice = tokio::time::timeout(Duration::from_secs(15), rx.recv())
        .await
        .unwrap()
        .expect("后台进程应发出完成通知");
    assert_eq!(notice.session_id, session.id);
    assert_eq!(
        notice.origin,
        Some(crate::channel::ChannelRoute::Telegram { chat_id: 42 })
    );
    assert!(notice.text.contains(&info.id), "{}", notice.text);
    assert!(notice.text.contains("pish-notice"), "{}", notice.text);
    assert!(notice.text.contains("ok"), "{}", notice.text);
    assert!(notice.text.contains("bg-cwd"), "{}", notice.text);

    drop(store);
    drop(session);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn memory_tool_warns_on_near_duplicate_add() {
    let (state, session) = test_app(0).await;
    let runtime = test_runtime(&state, &session);
    std::fs::write(
        state.paths.memories.join("MEMORY.md"),
        "User prefers vim for Rust development",
    )
    .unwrap();

    let result = tools::execute(
        &runtime,
        "memory",
        json!({"operations": [{"action": "add", "content": "User prefers vim"}]}),
    )
    .await;
    let parsed: serde_json::Value = serde_json::from_str(&result).expect("memory tool JSON");
    assert_eq!(parsed["success"], json!(true), "{result}");
    assert!(
        parsed["warning"]
            .as_str()
            .unwrap_or_default()
            .contains("overlaps"),
        "{result}"
    );
    let similar = parsed["similar_entries"]
        .as_array()
        .expect("similar_entries array");
    assert!(
        similar
            .iter()
            .any(|entry| entry.as_str().unwrap_or_default().contains("vim for Rust")),
        "{result}"
    );

    state.sessions.delete(&session.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

#[tokio::test]
async fn terminal_workdir_does_not_change_session_cwd() {
    let (state, session) = test_app(0).await;
    let runtime = test_runtime(&state, &session);
    let sub = state.config.workspace.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let command = if cfg!(windows) {
        "(Get-Location).Path"
    } else {
        "pwd"
    };

    let result = tools::execute(
        &runtime,
        "terminal",
        json!({"command": command, "workdir": sub.display().to_string()}),
    )
    .await;
    assert!(result.contains("sub"), "{result}");
    assert_eq!(session.shell.lock().await.cwd(), state.config.workspace);

    let result = tools::execute(&runtime, "terminal", json!({"command": command})).await;
    let workspace_name = state
        .config
        .workspace
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    assert!(result.contains(&workspace_name), "{result}");
    assert!(!result.contains("sub"), "{result}");

    state.sessions.delete(&session.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_process_notify_false_is_silent() {
    let dir = std::env::temp_dir().join(format!("pish-notify-false-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = test_paths(&dir);
    paths.ensure().unwrap();
    let workspace = dir.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let store = Store::open(&paths).await.unwrap();
    let sessions = SessionManager::new(
        store.clone(),
        workspace,
        dir.join("shell"),
        dir.join("attachments"),
    );
    let session = sessions.create("m", "system".to_string()).await.unwrap();
    let (cwd, env, script_dir) = {
        let shell = session.shell.lock().await;
        (shell.cwd(), shell.env_snapshot(), shell.state_dir())
    };
    let (tx, mut rx) = mpsc::unbounded_channel();
    let registry = ProcessRegistry::with_notice_sender(tx);
    let command = if cfg!(windows) {
        "Write-Output silent-done"
    } else {
        "echo silent-done"
    };
    let info = registry
        .start(
            crate::process::ProcessRequest {
                command: command.to_string(),
                cwd,
                env,
                script_dir,
                notify: false,
            },
            session.clone(),
            store.clone(),
            None,
        )
        .await
        .unwrap();

    // No notice channel signal can be used to detect completion; poll the
    // registry until the watcher records the exit.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let finished =
            registry.list().await.iter().any(|row| {
                row.id == info.id && row.status != crate::process::ProcessStatus::Running
            });
        if finished {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "后台进程未在 20 秒内退出"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(500), rx.recv())
            .await
            .is_err(),
        "notify=false 不应发送完成通知"
    );

    drop(store);
    drop(session);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_process_wait_poll_and_stdin() {
    let dir = std::env::temp_dir().join(format!("pish-proc-actions-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = test_paths(&dir);
    paths.ensure().unwrap();
    let workspace = dir.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let store = Store::open(&paths).await.unwrap();
    let sessions = SessionManager::new(
        store.clone(),
        workspace,
        dir.join("shell"),
        dir.join("attachments"),
    );
    let session = sessions.create("m", "system".to_string()).await.unwrap();
    let (cwd, env, script_dir) = {
        let shell = session.shell.lock().await;
        (shell.cwd(), shell.env_snapshot(), shell.state_dir())
    };
    let registry = ProcessRegistry::default();

    let command = if cfg!(windows) {
        "Start-Sleep -Milliseconds 300; Write-Output bg-done"
    } else {
        "sleep 0.3; echo bg-done"
    };
    let info = registry
        .start(
            crate::process::ProcessRequest {
                command: command.to_string(),
                cwd: cwd.clone(),
                env: env.clone(),
                script_dir: script_dir.clone(),
                notify: false,
            },
            session.clone(),
            store.clone(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        registry.poll(&info.id).await.unwrap().info.status,
        crate::process::ProcessStatus::Running
    );
    let (output, timed_out) = registry
        .wait(&info.id, Duration::from_secs(20), &CancellationToken::new())
        .await
        .unwrap();
    assert!(!timed_out, "wait 超时: {}", output.output);
    assert_eq!(output.info.status, crate::process::ProcessStatus::Exited);
    assert!(output.output.contains("bg-done"), "{}", output.output);
    let log = registry.log(&info.id, Some(0), Some(50)).await.unwrap();
    assert!(log.output.contains("bg-done"), "{}", log.output);

    let stdin_command = if cfg!(windows) {
        "[Console]::In.ReadLine()"
    } else {
        "read line; echo \"$line\""
    };
    let info = registry
        .start(
            crate::process::ProcessRequest {
                command: stdin_command.to_string(),
                cwd,
                env,
                script_dir,
                notify: false,
            },
            session.clone(),
            store.clone(),
            None,
        )
        .await
        .unwrap();
    registry.write(&info.id, "hello", true).await.unwrap();
    let (output, timed_out) = registry
        .wait(&info.id, Duration::from_secs(20), &CancellationToken::new())
        .await
        .unwrap();
    assert!(!timed_out, "stdin 命令未在超时内退出");
    assert!(output.output.contains("hello"), "{}", output.output);
    registry.close(&info.id).await.unwrap();

    drop(store);
    drop(session);
    let _ = std::fs::remove_dir_all(&dir);
}

async fn start_sleep_process(
    state: &Arc<AppState>,
    session: &Arc<Session>,
) -> crate::process::ProcessInfo {
    let (cwd, env, script_dir) = {
        let shell = session.shell.lock().await;
        (shell.cwd(), shell.env_snapshot(), shell.state_dir())
    };
    let command = if cfg!(windows) {
        "Start-Sleep -Seconds 30"
    } else {
        "sleep 30"
    };
    state
        .processes
        .start(
            crate::process::ProcessRequest {
                command: command.to_string(),
                cwd,
                env,
                script_dir,
                notify: false,
            },
            session.clone(),
            state.sessions.store().clone(),
            None,
        )
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_kills_session_background_processes() {
    let (state, session) = test_app(0).await;
    let info = start_sleep_process(&state, &session).await;
    assert!(matches!(
        session.interrupt(None),
        crate::session::InterruptOutcome::NotRunning
    ));
    let killed = state.processes.kill_session(&session.id).await;
    assert_eq!(killed, 1);
    let polled = state.processes.poll(&info.id).await.unwrap();
    assert_eq!(polled.info.status, crate::process::ProcessStatus::Killed);
    state.sessions.delete(&session.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_session_kills_background_processes() {
    let (state, session) = test_app(0).await;
    let info = start_sleep_process(&state, &session).await;
    state.delete_session(&session.id).await.unwrap();
    let polled = state.processes.poll(&info.id).await.unwrap();
    assert_eq!(polled.info.status, crate::process::ProcessStatus::Killed);
    assert!(
        state
            .sessions
            .store()
            .get_session(&session.id)
            .await
            .unwrap()
            .is_none(),
        "the row is gone with the process"
    );
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn process_wait_honors_cancel() {
    let (state, session) = test_app(0).await;
    let info = start_sleep_process(&state, &session).await;
    let runtime = test_runtime(&state, &session);
    runtime.cancel.cancel();
    let started = std::time::Instant::now();
    let result = tools::execute(
        &runtime,
        "process",
        json!({"action": "wait", "id": info.id, "timeout": 30}),
    )
    .await;
    assert!(result.contains("命令已中断"), "{result}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "cancelled wait must return immediately"
    );
    let _ = state.processes.kill(&info.id).await;
    state.sessions.delete(&session.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

async fn wait_idle(session: &Arc<Session>) {
    for _ in 0..100 {
        if !session.is_busy() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn duplicate_submit_does_not_duplicate_live_receiver() {
    let port = fake_text_stream().await;
    let (state, session) = test_app(port).await;
    let (block_events, _block_rx) = turn_events();
    assert!(matches!(
        session
            .begin_or_enqueue(
                queued_prompt("blocker", &block_events),
                QueuePlacement::Back,
                32,
            )
            .unwrap(),
        StartOutcome::Started(_)
    ));
    let (events1, mut rx1) = turn_events();
    let first = submit_turn(
        state.clone(),
        session.clone(),
        TurnInput::text("queued"),
        CancellationToken::new(),
        events1,
        PromptKind::User,
        QueuePlacement::Back,
        Some("sub-1".to_string()),
    )
    .await
    .unwrap();
    assert!(first.queued);
    let (events2, _rx2) = turn_events();
    let second = submit_turn(
        state.clone(),
        session.clone(),
        TurnInput::text("queued"),
        CancellationToken::new(),
        events2,
        PromptKind::User,
        QueuePlacement::Back,
        Some("sub-1".to_string()),
    )
    .await
    .unwrap();
    assert!(!second.attached);
    assert!(
        second.already_attached,
        "a live receiver must not be duplicated"
    );
    assert_eq!(second.status, "queued");

    let next = session.finish_turn().expect("queued prompt");
    spawn_run_queue(state.clone(), session.clone(), next);
    let saw_text = tokio::time::timeout(Duration::from_secs(15), async {
        while let Ok(event) = rx1.recv().await {
            match event {
                TurnEvent::Text { .. } => return true,
                TurnEvent::Failed { error, .. } => panic!("turn failed: {error}"),
                TurnEvent::Completed { .. } => return false,
                _ => {}
            }
        }
        false
    })
    .await;
    assert_eq!(saw_text.ok(), Some(true));
    wait_idle(&session).await;
    state.sessions.delete(&session.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn duplicate_submit_attaches_when_unattached() {
    let port = fake_text_stream().await;
    let (state, session) = test_app(port).await;
    let (block_events, _block_rx) = turn_events();
    assert!(matches!(
        session
            .begin_or_enqueue(
                queued_prompt("blocker", &block_events),
                QueuePlacement::Back,
                32,
            )
            .unwrap(),
        StartOutcome::Started(_)
    ));
    let (events1, rx1) = turn_events();
    let first = submit_turn(
        state.clone(),
        session.clone(),
        TurnInput::text("queued"),
        CancellationToken::new(),
        events1,
        PromptKind::User,
        QueuePlacement::Back,
        Some("sub-1".to_string()),
    )
    .await
    .unwrap();
    drop(rx1);
    let (events2, _rx2) = turn_events();
    let second = submit_turn(
        state.clone(),
        session.clone(),
        TurnInput::text("queued"),
        CancellationToken::new(),
        events2,
        PromptKind::User,
        QueuePlacement::Back,
        Some("sub-1".to_string()),
    )
    .await
    .unwrap();
    assert!(!second.attached);
    assert!(!second.already_attached);
    let attach = session.attach(Some(&first.admission_id), Some(&first.turn_id));
    let crate::session::AttachResult::Attached {
        events,
        receiver_count,
        ..
    } = attach
    else {
        panic!("queued admission must attach");
    };
    assert_eq!(receiver_count, 0);
    let mut rx = events.subscribe();
    let next = session.finish_turn().expect("queued prompt");
    spawn_run_queue(state.clone(), session.clone(), next);
    let mut saw_started = false;
    let mut saw_text = false;
    let result = tokio::time::timeout(Duration::from_secs(15), async {
        while let Ok(event) = rx.recv().await {
            match event {
                TurnEvent::Started { .. } => saw_started = true,
                TurnEvent::Text { .. } => saw_text = true,
                TurnEvent::Completed { .. } => break,
                TurnEvent::Failed { error, .. } => panic!("turn failed: {error}"),
                _ => {}
            }
        }
    })
    .await;
    assert!(result.is_ok());
    assert!(saw_started && saw_text);
    wait_idle(&session).await;
    state.sessions.delete(&session.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attach_running_turn_receives_future_text() {
    let port = fake_slow_stream().await;
    let (state, session) = test_app(port).await;
    let (events, mut rx) = turn_events();
    let outcome = submit_turn(
        state.clone(),
        session.clone(),
        TurnInput::text("hello"),
        CancellationToken::new(),
        events,
        PromptKind::User,
        QueuePlacement::Back,
        None,
    )
    .await
    .unwrap();
    assert!(outcome.started);
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while let Ok(event) = rx.recv().await {
            if matches!(event, TurnEvent::Text { .. }) {
                break;
            }
        }
    })
    .await;
    let attach = session.attach(None, Some(&outcome.turn_id));
    let crate::session::AttachResult::Attached {
        events: attached_events,
        running,
        ..
    } = attach
    else {
        panic!("running turn must attach");
    };
    assert!(running);
    let mut attached_rx = attached_events.subscribe();
    let _ = session.interrupt(None);
    let interrupted = tokio::time::timeout(Duration::from_secs(2), async {
        while let Ok(event) = attached_rx.recv().await {
            if matches!(event, TurnEvent::Interrupted { .. }) {
                return true;
            }
        }
        false
    })
    .await;
    assert_eq!(interrupted.ok(), Some(true));
    wait_idle(&session).await;
    state.sessions.delete(&session.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

#[derive(Default)]
struct RecordingSender {
    sent: std::sync::Mutex<Vec<(i64, String, Option<teloxide::types::MessageId>)>>,
}

impl outbox::TelegramSender for RecordingSender {
    fn send<'a>(
        &'a self,
        chat_id: i64,
        text: &'a str,
        reply_to: Option<teloxide::types::MessageId>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<Option<i32>>> + Send + 'a>>
    {
        Box::pin(async move {
            self.sent
                .lock()
                .expect("lock poisoned")
                .push((chat_id, text.to_string(), reply_to));
            Ok(Some(1))
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restored_queue_restore_wiring_sends_final_answer() {
    let port = fake_text_stream().await;
    let telegram = TelegramConfig {
        bot_token: "test-token".to_string(),
        allowed_user_id: Some(1),
        ..TelegramConfig::default()
    };
    let (state, session) = test_app_with(port, telegram).await;
    let admission_id = Uuid::new_v4().to_string();
    state
        .sessions
        .store()
        .enqueue_admission(SubmitAdmission {
            id: &admission_id,
            session_id: &session.id,
            submission_id: "restored-1",
            text: "restored prompt",
            origin: Some("telegram:42"),
            kind: "user",
            delivery: "queue",
            images_json: "[]",
            files_json: None,
        })
        .await
        .unwrap();
    let rows = state
        .sessions
        .store()
        .queued_admissions(&session.id)
        .await
        .unwrap();
    let sender = Arc::new(RecordingSender::default());
    restore_queued_admissions_with(
        state.clone(),
        rows,
        Some(sender.clone() as Arc<dyn outbox::TelegramSender>),
    )
    .await
    .unwrap();
    let mut sent = Vec::new();
    for _ in 0..200 {
        sent = sender.sent.lock().expect("lock poisoned").clone();
        if !sent.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0], (42, "notice-reply".to_string(), None));
    wait_idle(&session).await;
    state.sessions.delete(&session.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restored_queue_delivers_final_only_once() {
    let (state, session) = test_app(0).await;
    let (events, rx) = turn_events();
    let sender = Arc::new(RecordingSender::default());
    let handle = {
        let state = state.clone();
        let session = session.clone();
        let sender = sender.clone();
        tokio::spawn(async move {
            telegram_queue_delivery_with(state, session, 42, rx, &*sender).await;
        })
    };
    let _ = events.send(TurnEvent::Text {
        turn_id: "t".to_string(),
        text: "part one ".to_string(),
    });
    let _ = events.send(TurnEvent::Text {
        turn_id: "t".to_string(),
        text: "part two".to_string(),
    });
    let _ = events.send(TurnEvent::Completed {
        turn_id: "t".to_string(),
        message_id: "m".to_string(),
        exit_reason: "completed".to_string(),
        usage: Default::default(),
        estimated_cost_usd: 0.0,
    });
    handle.await.unwrap();
    let sent = sender.sent.lock().expect("lock poisoned").clone();
    assert_eq!(sent.len(), 1, "only the final answer is sent: {sent:?}");
    assert_eq!(sent[0], (42, "part one part two".to_string(), None));
    let rows = state
        .sessions
        .store()
        .due_telegram_messages(&chrono::Utc::now().to_rfc3339(), 10)
        .await
        .unwrap();
    assert!(
        rows.iter().all(|row| row.status != "pending"),
        "the ledger row must be settled: {rows:?}"
    );
    state.sessions.delete(&session.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restored_queue_interrupted_delivers_status() {
    let (state, session) = test_app(0).await;
    let (events, rx) = turn_events();
    let sender = Arc::new(RecordingSender::default());
    let handle = {
        let state = state.clone();
        let session = session.clone();
        let sender = sender.clone();
        tokio::spawn(async move {
            telegram_queue_delivery_with(state, session, 7, rx, &*sender).await;
        })
    };
    let _ = events.send(TurnEvent::Text {
        turn_id: "t".to_string(),
        text: "partial".to_string(),
    });
    let _ = events.send(TurnEvent::Interrupted {
        turn_id: "t".to_string(),
        reason: "user_stop".to_string(),
    });
    handle.await.unwrap();
    let sent = sender.sent.lock().expect("lock poisoned").clone();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].1.contains("partial"), "{sent:?}");
    assert!(sent[0].1.contains("已中断: user_stop"), "{sent:?}");
    state.sessions.delete(&session.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

async fn drain_to_idle(session: &Arc<Session>) {
    session.clear_queue();
    while session.finish_turn().is_some() {}
    wait_idle(session).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queue_list_cancel_clear() {
    let (state, session) = test_app(0).await;
    let (block_events, _block_rx) = turn_events();
    assert!(matches!(
        session
            .begin_or_enqueue(
                queued_prompt("blocker", &block_events),
                QueuePlacement::Back,
                32
            )
            .unwrap(),
        StartOutcome::Started(_)
    ));
    let mut admissions = Vec::new();
    for text in ["one", "two"] {
        let (events, _rx) = turn_events();
        let outcome = submit_turn(
            state.clone(),
            session.clone(),
            TurnInput::text(text),
            CancellationToken::new(),
            events,
            PromptKind::User,
            QueuePlacement::Back,
            None,
        )
        .await
        .unwrap();
        assert!(outcome.queued);
        admissions.push(outcome.admission_id);
    }
    let items = session.queue_snapshot();
    assert_eq!(items.len(), 2);
    assert_eq!(session.queued_len(), 2);

    let Some((_, prompt)) = session.remove_queued(&admissions[0]) else {
        panic!("first admission must still be queued");
    };
    let cancelled = state
        .sessions
        .store()
        .cancel_admission(&prompt.admission_id, "user cancelled")
        .await
        .unwrap();
    assert!(cancelled);
    turn_loop::admission::delete_queue_images(&state.paths, &session.id, &prompt.admission_id);
    assert_eq!(session.queued_len(), 1);

    let prompts = session.clear_queue();
    let mut cleared = 0usize;
    for (position, prompt) in prompts.into_iter().enumerate() {
        if state
            .sessions
            .store()
            .cancel_admission(&prompt.admission_id, "queue cleared")
            .await
            .unwrap()
        {
            cleared += 1;
        } else {
            session.restore_queued_at(position, prompt);
        }
    }
    assert_eq!(cleared, 1);
    assert_eq!(session.queued_len(), 0);
    for admission in &admissions {
        let row = state
            .sessions
            .store()
            .get_admission(admission)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.status, "cancelled", "{row:?}");
    }
    drain_to_idle(&session).await;
    state.sessions.delete(&session.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queue_cancel_restores_on_db_race() {
    let (state, session) = test_app(0).await;
    let (block_events, _block_rx) = turn_events();
    assert!(matches!(
        session
            .begin_or_enqueue(
                queued_prompt("blocker", &block_events),
                QueuePlacement::Back,
                32
            )
            .unwrap(),
        StartOutcome::Started(_)
    ));
    let (events, _rx) = turn_events();
    let outcome = submit_turn(
        state.clone(),
        session.clone(),
        TurnInput::text("racy"),
        CancellationToken::new(),
        events,
        PromptKind::User,
        QueuePlacement::Back,
        None,
    )
    .await
    .unwrap();
    state
        .sessions
        .store()
        .mark_admission_started(&outcome.admission_id, "turn-race")
        .await
        .unwrap();
    let Some((index, prompt)) = session.remove_queued(&outcome.admission_id) else {
        panic!("admission must be queued");
    };
    let cancelled = state
        .sessions
        .store()
        .cancel_admission(&prompt.admission_id, "user cancelled")
        .await
        .unwrap();
    assert!(!cancelled);
    session.restore_queued_at(index, prompt);
    assert_eq!(session.queued_len(), 1, "the prompt must be restored");
    drain_to_idle(&session).await;
    state.sessions.delete(&session.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steer_fallback_records_queue_delivery_and_duplicate_reports_queue() {
    let (state, session) = test_app(0).await;
    assert!(session.begin_compaction());
    let (events, _rx) = turn_events();
    let outcome = submit_turn_with_delivery(
        state.clone(),
        session.clone(),
        TurnInput::text("fallback"),
        CancellationToken::new(),
        events,
        PromptKind::User,
        QueuePlacement::Back,
        Some("sub-fallback".to_string()),
        crate::session::DeliveryMode::Steer,
    )
    .await
    .unwrap();
    assert!(!outcome.steered);
    assert!(outcome.queued);
    let row = state
        .sessions
        .store()
        .get_admission(&outcome.admission_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.delivery, "queue");
    let (events, _rx) = turn_events();
    let duplicate = submit_turn_with_delivery(
        state.clone(),
        session.clone(),
        TurnInput::text("fallback"),
        CancellationToken::new(),
        events,
        PromptKind::User,
        QueuePlacement::Back,
        Some("sub-fallback".to_string()),
        crate::session::DeliveryMode::Steer,
    )
    .await
    .unwrap();
    assert!(!duplicate.steered);
    assert!(duplicate.queued);
    session.clear_queue();
    session.finish_compaction();
    state.sessions.delete(&session.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notice_steer_delivers_at_safe_boundary() {
    let (state, session) = test_app(0).await;
    let (block_events, _block_rx) = turn_events();
    assert!(matches!(
        session
            .begin_or_enqueue(
                queued_prompt("blocker", &block_events),
                QueuePlacement::Back,
                32
            )
            .unwrap(),
        StartOutcome::Started(_)
    ));
    session.push_notice(SessionNotice {
        session_id: session.id.clone(),
        origin: None,
        text: "[IMPORTANT: background done]".to_string(),
        delivery_id: None,
    });
    let _ = start_notice_turn(state.clone(), session.clone()).await;
    let steers = session.steer_snapshot();
    assert_eq!(steers.len(), 1);
    let admission_id = steers[0].admission_id.clone();
    let drained = session
        .drain_steering(state.sessions.store(), &state.paths, "turn-1")
        .await
        .unwrap();
    assert_eq!(drained.len(), 1);
    assert!(drained[0].notice);
    let messages = session.messages_snapshot();
    let last = messages.last().expect("notice row inserted");
    assert_eq!(last.role, "user");
    assert_eq!(last.finish_reason.as_deref(), Some("notice"));
    assert!(last.content.contains("background done"));
    assert!(session.steer_snapshot().is_empty());
    let admission = state
        .sessions
        .store()
        .get_admission(&admission_id)
        .await
        .unwrap()
        .expect("notice admission exists");
    assert_eq!(admission.status, "completed");
    assert_eq!(admission.exit_reason.as_deref(), Some("steered"));
    assert_eq!(admission.delivery, "steer");
    let queued = state
        .sessions
        .store()
        .queued_admissions(&session.id)
        .await
        .unwrap();
    assert!(queued.iter().all(|row| row.kind != "notice"));
    session.finish_turn();
    state.sessions.delete(&session.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notice_preempts_user_queue() {
    let (state, session) = test_app(0).await;
    let (block_events, _block_rx) = turn_events();
    assert!(matches!(
        session
            .begin_or_enqueue(
                queued_prompt("blocker", &block_events),
                QueuePlacement::Back,
                32
            )
            .unwrap(),
        StartOutcome::Started(_)
    ));
    let (events, _rx) = turn_events();
    submit_turn(
        state.clone(),
        session.clone(),
        TurnInput::text("user-1"),
        CancellationToken::new(),
        events,
        PromptKind::User,
        QueuePlacement::Back,
        None,
    )
    .await
    .unwrap();
    session.push_notice(SessionNotice {
        session_id: session.id.clone(),
        origin: None,
        text: "background done".to_string(),
        delivery_id: None,
    });
    let _ = start_notice_turn(state.clone(), session.clone()).await;
    let steers = session.steer_snapshot();
    assert_eq!(steers.len(), 1, "{steers:?}");
    assert_eq!(steers[0].kind, "notice");
    let items = session.queue_snapshot();
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].kind, "user");
    drain_to_idle(&session).await;
    state.sessions.delete(&session.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compact_does_not_block_other_requests() {
    let (state, session) = test_app(0).await;
    let started = std::time::Instant::now();
    let (events, _rx) = turn_events();
    let turn_id = crate::compression::start_compaction(state.clone(), session.clone(), events)
        .await
        .unwrap();
    assert!(turn_id.starts_with("compact-"), "{turn_id}");
    let describe = crate::report::RuntimeReport::collect(&state).await.unwrap();
    assert_eq!(describe.telegram_health.state, "disabled");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "compaction must not block the dispatch loop"
    );
    wait_idle(&session).await;
    state.sessions.delete(&session.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

#[cfg(windows)]
#[test]
fn ipc_token_matches_only_identical_values() {
    assert!(token_matches("abc123", "abc123"));
    assert!(!token_matches("abc123", "abc124"));
    assert!(!token_matches("abc123", "abc12"));
    assert!(!token_matches("abc123", ""));
}

#[tokio::test]
async fn session_messages_returns_recent_with_limit() {
    let (state, session) = test_app(0).await;
    for index in 0..5 {
        session
            .push_message(state.sessions.store(), "user", &format!("message-{index}"))
            .await
            .unwrap();
    }
    let (messages, total, _filtered) = session.page_messages(2, None);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].content, "message-3");
    assert_eq!(messages[1].content, "message-4");
    assert_eq!(total, 5);
}

fn queued_prompt(text: &str, events: &TurnEvents) -> crate::session::QueuedPrompt {
    crate::session::QueuedPrompt {
        admission_id: Uuid::new_v4().to_string(),
        turn_id: Uuid::new_v4().to_string(),
        input: TurnInput::text(text),
        kind: crate::session::PromptKind::User,
        created_at: chrono::Utc::now().to_rfc3339(),
        cancel: CancellationToken::new(),
        events: events.clone(),
        from_steer: false,
    }
}

#[tokio::test]
async fn busy_delete_is_rejected_and_queue_returns_to_idle() {
    let (state, session) = test_app(0).await;
    let (events, _rx) = turn_events();
    let first = queued_prompt("first", &events);
    assert!(matches!(
        session
            .begin_or_enqueue(first, QueuePlacement::Back, 32)
            .unwrap(),
        StartOutcome::Started(_)
    ));
    assert!(state.sessions.delete(&session.id).await.is_err());
    assert!(
        matches!(
            session
                .begin_or_enqueue(queued_prompt("second", &events), QueuePlacement::Back, 32)
                .unwrap(),
            StartOutcome::Queued
        ),
        "a running session queues instead of starting a second drain"
    );
    assert!(session.finish_turn().is_some());
    assert!(session.finish_turn().is_none());
    assert!(!session.is_busy());
    state.sessions.delete(&session.id).await.unwrap();
    assert!(
        session
            .begin_or_enqueue(queued_prompt("third", &events), QueuePlacement::Back, 32)
            .is_err()
    );
}

#[tokio::test]
async fn delete_removes_attachments_and_route() {
    let (state, session) = test_app(0).await;
    let attachment_dir = state.paths.attachments.join(&session.id);
    std::fs::create_dir_all(&attachment_dir).unwrap();
    std::fs::write(attachment_dir.join("photo.jpg"), b"image").unwrap();
    state
        .sessions
        .set_route("test-route", &session.id)
        .await
        .unwrap();

    state.sessions.delete(&session.id).await.unwrap();

    assert!(!attachment_dir.exists(), "attachments must be removed");
    assert!(
        state
            .sessions
            .store()
            .get_route("test-route")
            .await
            .unwrap()
            .is_none(),
        "routes must be removed with the session"
    );
    assert!(state.sessions.delete(&session.id).await.is_err());
}

#[tokio::test]
async fn session_delete_tool_removes_idle_sessions_and_refuses_busy() {
    let (state, current) = test_app(0).await;
    let victim = state
        .sessions
        .create("m", "system".to_string())
        .await
        .unwrap();
    let runtime = test_runtime(&state, &current);

    let deleted =
        tools::execute(&runtime, "session_delete", json!({"session_id": victim.id})).await;
    let deleted: Value = serde_json::from_str(&deleted).unwrap();
    assert_eq!(deleted["deleted"], true, "{deleted}");
    assert!(state.sessions.get(&victim.id).await.is_err());

    let (events, _rx) = turn_events();
    assert!(matches!(
        current
            .begin_or_enqueue(queued_prompt("blocker", &events), QueuePlacement::Back, 32)
            .unwrap(),
        StartOutcome::Started(_)
    ));
    let busy = tools::execute(
        &runtime,
        "session_delete",
        json!({"session_id": current.id}),
    )
    .await;
    assert!(busy.contains("会话正忙"), "{busy}");
    assert!(state.sessions.get(&current.id).await.is_ok());

    let _ = current.finish_turn();
    state.sessions.delete(&current.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

#[tokio::test]
async fn compaction_hands_queued_prompt_to_running_state() {
    let (state, session) = test_app(0).await;
    assert!(session.begin_compaction());
    let (events, _rx) = turn_events();
    assert!(matches!(
        session
            .begin_or_enqueue(
                queued_prompt("queued during compact", &events),
                QueuePlacement::Back,
                32,
            )
            .unwrap(),
        StartOutcome::Queued
    ));
    assert!(session.finish_compaction().is_some());
    assert!(session.is_busy());
    assert!(session.finish_turn().is_none());
    assert!(!session.is_busy());
    state.sessions.delete(&session.id).await.unwrap();
}

#[tokio::test]
async fn runtime_describe_reports_telegram_health() {
    let (state, _session) = test_app(0).await;
    let (tx, mut rx) = mpsc::unbounded_channel();
    dispatch(&state, 11, "runtime.describe", json!({}), tx)
        .await
        .unwrap();
    let WireMsg::Response { result, .. } = rx.recv().await.unwrap() else {
        panic!("expected response");
    };
    assert_eq!(result["telegram_health"]["state"], "disabled");
    assert!(result["telegram_health"]["updated_at"].as_str().is_some());
    state.sessions.delete(&_session.id).await.unwrap();
}

#[tokio::test]
async fn session_usage_reports_context_and_counts() {
    let (state, session) = test_app(0).await;
    session
        .push_message(state.sessions.store(), "user", "hi")
        .await
        .unwrap();
    let report = crate::report::session_report(&state, &session)
        .await
        .unwrap();
    assert_eq!(report.session.model, "m");
    assert_eq!(report.messages, 1);
    assert_eq!(report.compressions, 0);
    assert_eq!(report.context.window, 128_000);
    assert!(report.context.used > 0);
    assert_eq!(report.context.threshold, 0.5);
    assert_eq!(report.context.keep_last, 20);
    assert!(!report.model_priced);
    assert!(!report.busy);
    assert_eq!(report.queued, 0);
    state.sessions.delete(&session.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

#[tokio::test]
async fn write_file_requires_read() {
    let (state, session) = test_app(0).await;
    let runtime = test_runtime(&state, &session);
    let path = state.config.workspace.join("guard.txt");
    let path_arg = path.display().to_string();
    let body = (1..=20)
        .map(|line| format!("line-{line}\n"))
        .collect::<String>();
    std::fs::write(&path, &body).unwrap();

    let partial = tools::execute(
        &runtime,
        "read_file",
        json!({"path": path_arg, "offset": 1, "limit": 5}),
    )
    .await;
    let partial: Value = serde_json::from_str(&partial).unwrap();
    assert_eq!(partial["full_read"], false, "{partial}");

    let refused = tools::execute(
        &runtime,
        "write_file",
        json!({"path": path_arg.clone(), "content": "v2"}),
    )
    .await;
    assert!(refused.contains("尚未完整读取"), "{refused}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), body);

    let full = tools::execute(&runtime, "read_file", json!({"path": path_arg.clone()})).await;
    let full: Value = serde_json::from_str(&full).unwrap();
    assert_eq!(full["full_read"], true, "{full}");
    let written = tools::execute(
        &runtime,
        "write_file",
        json!({"path": path_arg.clone(), "content": "v2"}),
    )
    .await;
    assert!(!written.contains("\"error\":"), "{written}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "v2");

    // patch leaves the model holding a partial view: no write baseline.
    std::fs::write(&path, &body).unwrap();
    let _ = tools::execute(&runtime, "read_file", json!({"path": path_arg.clone()})).await;
    let patched = tools::execute(
        &runtime,
        "patch",
        json!({"path": path_arg.clone(), "old": "line-3", "new": "line-three"}),
    )
    .await;
    assert!(!patched.contains("\"error\":"), "{patched}");
    let refused = tools::execute(
        &runtime,
        "write_file",
        json!({"path": path_arg.clone(), "content": "v3"}),
    )
    .await;
    assert!(refused.contains("完整 read_file"), "{refused}");
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("line-three"),
        "the refused write must not touch the file"
    );

    let _ = tools::execute(&runtime, "read_file", json!({"path": path_arg.clone()})).await;
    let written = tools::execute(
        &runtime,
        "write_file",
        json!({"path": path_arg.clone(), "content": "v3"}),
    )
    .await;
    assert!(!written.contains("\"error\":"), "{written}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "v3");

    std::fs::write(&path, b"outside").unwrap();
    let stale = tools::execute(
        &runtime,
        "write_file",
        json!({"path": path_arg.clone(), "content": "v4"}),
    )
    .await;
    assert!(stale.contains("已变化"), "{stale}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "outside");

    state.sessions.delete(&session.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

fn write_test_png(path: &std::path::Path) {
    let image = image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 20, 30, 255]));
    image.save(path).unwrap();
}

#[tokio::test]
async fn view_image_queues_image_for_next_round() {
    let (state, session) = test_app(0).await;
    let path = state.config.workspace.join("shot.png");
    write_test_png(&path);
    let runtime = test_runtime(&state, &session);
    let result = tools::execute(
        &runtime,
        "view_image",
        json!({"path": path.display().to_string()}),
    )
    .await;
    let result: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["mode"], "main", "{result}");
    let pending = runtime.take_pending_images();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].mime, "image/png");
    assert!(
        !pending[0].sha256.is_empty(),
        "stored under its content hash"
    );
    assert_eq!(result["image"]["sha256"], pending[0].sha256.as_str());
    let json = serde_json::to_string(&pending).unwrap();
    let loaded =
        crate::attachments::load_images(&state.paths.attachments, &session.id, Some(&json))
            .expect("the stored image is readable by hash");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].mime, "image/png");
    state.sessions.delete(&session.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

async fn fake_vision_completion(text: &'static str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = crate::turn_loop::test_support::read_request(&mut socket).await;
        let body = crate::turn_loop::test_support::text_stream(text);
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        socket.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = socket.shutdown().await;
    });
    port
}

#[tokio::test]
async fn view_image_uses_aux_vision_when_configured() {
    let port = fake_vision_completion("a red square").await;
    let (state, session) = test_app(port).await;
    let path = state.config.workspace.join("shot.png");
    write_test_png(&path);
    let mut runtime = test_runtime(&state, &session);
    runtime.vision = Some(provider_for(&state, "vision-model"));
    let result = tools::execute(
        &runtime,
        "view_image",
        json!({"path": path.display().to_string()}),
    )
    .await;
    let result: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(result["mode"], "aux", "{result}");
    assert_eq!(result["description"], "a red square", "{result}");
    assert!(
        runtime.take_pending_images().is_empty(),
        "aux vision must not attach the image to the main model"
    );
    assert!(
        !state
            .paths
            .attachments
            .join(&session.id)
            .join("images")
            .exists(),
        "aux vision must not persist the image"
    );
    state.sessions.delete(&session.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}

#[tokio::test]
async fn view_image_rejects_undecodable_bytes() {
    let (state, session) = test_app(0).await;
    let path = state.config.workspace.join("broken.png");
    std::fs::write(&path, b"\x89PNG\r\n\x1a\nnot really").unwrap();
    let runtime = test_runtime(&state, &session);
    let result = tools::execute(
        &runtime,
        "view_image",
        json!({"path": path.display().to_string()}),
    )
    .await;
    assert!(result.contains("图片解码失败"), "{result}");
    assert!(runtime.take_pending_images().is_empty());
    state.sessions.delete(&session.id).await.unwrap();
    let _ = std::fs::remove_dir_all(state.paths.home.clone());
}
