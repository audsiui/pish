//! Shared harness and fake OpenAI endpoint for turn-loop tests.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::config::Config;
use crate::cron::service::CronService;
use crate::daemon::{AdapterHealth, AppState};
use crate::paths::PishPaths;
use crate::process::ProcessRegistry;
use crate::session::{Session, SessionManager};
use crate::store::Store;
use crate::tools::ToolRuntime;
use crate::turn::{TurnEvent, TurnInput};
use crate::turn_loop::{self, TurnContext, TurnOptions, TurnOutcome};
use crate::update::UpdateInfo;

pub(crate) struct FakeServer {
    pub port: u16,
    pub requests: mpsc::UnboundedReceiver<String>,
}

pub(crate) async fn spawn(responses: Vec<(String, String, String)>) -> FakeServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, requests) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        for (status, content_type, body) in responses {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let request = read_request(&mut socket).await;
            let _ = tx.send(request);
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.flush().await;
            // Keep the socket open briefly: closing while the client reads the
            // body surfaces on Windows as a transport error.
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            let _ = socket.shutdown().await;
        }
    });
    FakeServer { port, requests }
}

pub(crate) struct Harness {
    pub state: Arc<AppState>,
    pub session: Arc<Session>,
    pub dir: std::path::PathBuf,
    /// Notices the daemon would have handed to `notice_consumer`.
    pub notice_rx: mpsc::UnboundedReceiver<crate::session::SessionNotice>,
}

pub(crate) async fn harness(api_port: u16, tweak: impl FnOnce(&mut Config)) -> Harness {
    let dir = std::env::temp_dir().join(format!("pish-turnloop-{}", Uuid::new_v4()));
    harness_at_dir(api_port, dir, tweak).await
}

/// Build the standard test harness around an existing home directory, so a
/// test can seed a legacy database there before `Store::open` migrates it.
pub(crate) async fn harness_at_dir(
    api_port: u16,
    dir: std::path::PathBuf,
    tweak: impl FnOnce(&mut Config),
) -> Harness {
    std::fs::create_dir_all(&dir).unwrap();
    let paths = test_paths(&dir);
    paths.ensure().unwrap();
    let workspace = dir.join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut config = Config {
        api_base: format!("http://127.0.0.1:{api_port}/v1"),
        api_key: "test".to_string(),
        model: "m".to_string(),
        workspace: workspace.clone(),
        ..Config::default()
    };
    tweak(&mut config);
    let store = Store::open(&paths).await.unwrap();
    let (notice_tx, notice_rx) = mpsc::unbounded_channel();
    let (cron, _trigger_rx) = CronService::new(&paths, &config).await.unwrap();
    let max_children = config.delegation.max_concurrent_children;
    let state = Arc::new(AppState {
        sessions: SessionManager::new(store, workspace, dir.join("shell"), dir.join("attachments")),
        cron,
        config,
        memory_bank: crate::memory_bank::MemoryBank::new(&paths),
        paths,
        shutdown: CancellationToken::new(),
        processes: ProcessRegistry::default(),
        subagents: crate::subagent::registry::SubagentRegistry::new(max_children, Some(notice_tx)),
        update: Arc::new(Mutex::new(UpdateInfo::default())),
        instance_id: Uuid::new_v4().to_string(),
        providers: Mutex::new(std::collections::HashMap::new()),
        tool_payloads: std::sync::Mutex::new(std::collections::HashMap::new()),
        telegram_client: std::sync::OnceLock::new(),
        telegram_albums: crate::telegram::album::Albums::default(),
        telegram_health: Mutex::new(AdapterHealth::disabled()),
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
    Harness {
        state,
        session,
        dir,
        notice_rx,
    }
}

impl Harness {
    pub(crate) fn runtime(&self) -> ToolRuntime {
        ToolRuntime {
            paths: self.state.paths.clone(),
            workspace: self.session.workspace(),
            store: self.state.sessions.store().clone(),
            session: self.session.clone(),
            state: self.state.clone(),
            excluded_tools: Vec::new(),
            origin: None,
            cancel: CancellationToken::new(),
            processes: self.state.processes.clone(),
            file_sender: None,
            cron: self.state.cron.clone(),
            vision: None,
            pending_images: Mutex::new(Vec::new()),
            pending_files: Mutex::new(Vec::new()),
            memory_failures: Mutex::new(0),
            activity: Arc::new(Mutex::new(tokio::time::Instant::now())),
            events: crate::turn::turn_events().0,
            clarify_timeout: std::time::Duration::from_secs(300),
            clarify_available: true,
        }
    }

    pub(crate) async fn run(
        &self,
        input: TurnInput,
        admission_id: Option<String>,
        options: TurnOptions,
    ) -> (TurnOutcome, Vec<TurnEvent>) {
        self.run_on(self.session.clone(), input, admission_id, options)
            .await
    }

    pub(crate) async fn run_on(
        &self,
        session: Arc<Session>,
        input: TurnInput,
        admission_id: Option<String>,
        options: TurnOptions,
    ) -> (TurnOutcome, Vec<TurnEvent>) {
        let (events, mut rx) = crate::turn::turn_events();
        let ctx = TurnContext {
            state: self.state.clone(),
            session,
            turn_id: Uuid::new_v4().to_string(),
            input,
            admission_id,
            cancel: CancellationToken::new(),
            cancel_reason: Arc::new(Mutex::new(None)),
            events,
            clarify_available: true,
            options,
            notice: false,
        };
        let outcome = turn_loop::run_turn(ctx).await;
        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        (outcome, events)
    }

    pub(crate) async fn run_text(&self, text: &str) -> (TurnOutcome, Vec<TurnEvent>) {
        self.run_on_text(self.session.clone(), text).await
    }

    pub(crate) async fn run_on_text(
        &self,
        session: Arc<Session>,
        text: &str,
    ) -> (TurnOutcome, Vec<TurnEvent>) {
        self.run_on(
            session,
            TurnInput::text(text),
            None,
            TurnOptions {
                max_iterations: self.state.config.max_turn_iterations,
                ..TurnOptions::default()
            },
        )
        .await
    }

    /// Insert a `queued` admission for a later run with `admission_id`.
    pub(crate) async fn enqueue_admission(&self, text: &str) -> String {
        let id = Uuid::new_v4().to_string();
        self.state
            .sessions
            .store()
            .enqueue_admission(crate::store::SubmitAdmission {
                id: &id,
                session_id: &self.session.id,
                submission_id: &Uuid::new_v4().to_string(),
                text,
                origin: None,
                kind: "user",
                delivery: "queue",
                images_json: "[]",
                files_json: None,
            })
            .await
            .unwrap();
        id
    }

    pub(crate) fn cleanup(self) {
        let _ = std::fs::remove_dir_all(self.dir);
    }
}

pub(crate) async fn read_request(socket: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = socket.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(position) = buf.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..position]);
            let content_length = head.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            });
            if buf.len() >= position + 4 + content_length.unwrap_or(0) {
                break;
            }
        }
    }
    String::from_utf8_lossy(&buf).to_string()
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

pub(crate) fn sse(chunks: &[&str]) -> String {
    let mut body = String::new();
    for chunk in chunks {
        body.push_str("data: ");
        body.push_str(chunk);
        body.push_str("\n\n");
    }
    body.push_str("data: [DONE]\n\n");
    body
}

pub(crate) fn chunk(delta: &str, finish_reason: &str) -> String {
    format!(
        "{{\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"m\",\"choices\":[{{\"index\":0,\"delta\":{delta},\"finish_reason\":{finish_reason}}}]}}"
    )
}

pub(crate) fn usage_chunk(prompt: u64, completion: u64, cached: u64, reasoning: u64) -> String {
    format!(
        "{{\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"m\",\"choices\":[],\"usage\":{{\"prompt_tokens\":{prompt},\"completion_tokens\":{completion},\"total_tokens\":{},\"prompt_tokens_details\":{{\"cached_tokens\":{cached}}},\"completion_tokens_details\":{{\"reasoning_tokens\":{reasoning}}}}}}}",
        prompt + completion
    )
}

pub(crate) fn text_stream(text: &str) -> String {
    let delta = serde_json::json!({ "content": text }).to_string();
    sse(&[
        &chunk(&delta, "null"),
        &chunk("{}", "\"stop\""),
        &usage_chunk(10, 5, 2, 1),
    ])
}

pub(crate) fn reasoning_stream(reasoning: &str, text: &str) -> String {
    let reasoning_delta = serde_json::json!({ "reasoning_content": reasoning }).to_string();
    let text_delta = serde_json::json!({ "content": text }).to_string();
    sse(&[
        &chunk(&reasoning_delta, "null"),
        &chunk(&text_delta, "null"),
        &chunk("{}", "\"stop\""),
        &usage_chunk(10, 5, 2, 3),
    ])
}

pub(crate) fn reasoning_only_stream(reasoning: &str, text: &str) -> String {
    let reasoning_delta = serde_json::json!({ "reasoning": reasoning }).to_string();
    let text_delta = serde_json::json!({ "content": text }).to_string();
    sse(&[
        &chunk(&reasoning_delta, "null"),
        &chunk(&text_delta, "null"),
        &chunk("{}", "\"stop\""),
        &usage_chunk(10, 5, 2, 3),
    ])
}

pub(crate) fn empty_stream() -> String {
    sse(&[
        &chunk("{}", "null"),
        &chunk("{}", "\"stop\""),
        &usage_chunk(10, 0, 0, 0),
    ])
}

pub(crate) fn tool_call_stream(name: &str, arguments: &str) -> String {
    let delta = serde_json::json!({
        "tool_calls": [{
            "index": 0,
            "id": "call-1",
            "function": {"name": name, "arguments": arguments}
        }]
    })
    .to_string();
    sse(&[
        &chunk(&delta, "null"),
        &chunk("{}", "\"tool_calls\""),
        &usage_chunk(10, 2, 0, 0),
    ])
}

pub(crate) fn stop_stream(body: &str) -> (String, String, String) {
    (
        "200 OK".to_string(),
        "text/event-stream".to_string(),
        body.to_string(),
    )
}

pub(crate) fn unauthorized() -> (String, String, String) {
    (
        "401 Unauthorized".to_string(),
        "application/json".to_string(),
        r#"{"error":{"message":"bad key","type":"invalid_request_error"}}"#.to_string(),
    )
}

pub(crate) fn server_error() -> (String, String, String) {
    (
        "500 Internal Server Error".to_string(),
        "application/json".to_string(),
        r#"{"error":{"message":"boom","type":"server_error"}}"#.to_string(),
    )
}
