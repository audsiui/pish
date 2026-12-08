use anyhow::{Context, Result, bail};
use futures::FutureExt;
use interprocess::local_socket::{
    ListenerOptions,
    tokio::{Stream, prelude::*},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, WriteHalf};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::compression;
use crate::config::Config;
#[cfg(test)]
use crate::config::TelegramConfig;
use crate::cron::service::CronService;
use crate::ipc::socket_name;
use crate::memory::{self, MemoryTarget};
use crate::paths::PishPaths;
use crate::process::ProcessRegistry;
use crate::prompt::build_system_prompt;
use crate::protocol::WireMsg;
use crate::provider::Provider;
use crate::session::{
    PromptKind, QueuePlacement, QueuedPrompt, Session, SessionManager, SessionNotice, StartOutcome,
};
use crate::store::{AdmissionRow, AdmissionStatus, MessageRow, Store, SubmitAdmission};
use crate::telegram_outbox;
use crate::turn::{TurnEvent, TurnEvents, TurnInput, turn_events};
use crate::turn_loop::{self, TurnContext, TurnOptions};
use crate::update::{self, UpdateInfo};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct AdapterHealth {
    pub state: String,
    pub error: Option<String>,
    pub updated_at: String,
}

impl AdapterHealth {
    fn new(state: &str, error: Option<String>) -> Self {
        Self {
            state: state.to_string(),
            error,
            updated_at: chrono::Local::now().to_rfc3339(),
        }
    }

    pub(crate) fn disabled() -> Self {
        Self::new("disabled", None)
    }
}

pub(crate) struct AppState {
    pub(crate) config: Config,
    pub(crate) paths: PishPaths,
    pub(crate) sessions: SessionManager,
    pub(crate) cron: Arc<CronService>,
    pub(crate) shutdown: CancellationToken,
    pub(crate) processes: ProcessRegistry,
    pub(crate) update: Arc<std::sync::Mutex<UpdateInfo>>,
    pub(crate) instance_id: String,
    pub(crate) providers: std::sync::Mutex<HashMap<String, Arc<Provider>>>,
    /// Tool definitions and their token cost, keyed by toolsets + exclusions.
    /// Built once per distinct tool surface instead of once per round-trip.
    pub(crate) tool_payloads: std::sync::Mutex<HashMap<String, Arc<ToolPayload>>>,
    /// Process-wide Telegram client: one connection pool, one `Bot`.
    pub(crate) telegram_client: std::sync::OnceLock<Arc<crate::telegram::TelegramClient>>,
    pub(crate) telegram_health: std::sync::Mutex<AdapterHealth>,
    /// Media groups buffered per chat while their items arrive.
    pub(crate) telegram_albums: crate::telegram_album::Albums,
    #[cfg_attr(unix, allow(dead_code))]
    pub(crate) ipc_token: Option<String>,
    pub(crate) handoff_requested: AtomicBool,
}

/// The request-side tool surface and its token cost.
pub(crate) struct ToolPayload {
    /// Shared with the request builder, which needs an owned `Vec`. The cache
    /// hands the same `Arc` to every turn; only the per-request intake copies.
    pub definitions: Arc<Vec<openai_dive::v1::resources::chat::ChatCompletionTool>>,
    /// Name lookup plus parameter schemas for validation and argument coercion.
    pub catalog: Arc<crate::tools::ToolCatalog>,
    pub tokens: usize,
}

impl AppState {
    /// Shared Telegram client, built once when the daemon starts.
    pub(crate) fn telegram_client(&self) -> anyhow::Result<&Arc<crate::telegram::TelegramClient>> {
        self.telegram_client.get().ok_or_else(|| {
            anyhow::anyhow!("Telegram 客户端未初始化（daemon 启动时 telegram 未启用）")
        })
    }

    pub(crate) fn begin_handoff(&self) -> bool {
        self.handoff_requested
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub(crate) fn abort_handoff(&self) {
        self.handoff_requested.store(false, Ordering::Release);
    }

    pub(crate) fn set_telegram_health(&self, state: &str, error: Option<String>) {
        if let Ok(mut health) = self.telegram_health.lock() {
            *health = AdapterHealth::new(state, error);
        }
    }

    pub(crate) fn telegram_health(&self) -> AdapterHealth {
        self.telegram_health
            .lock()
            .map(|health| health.clone())
            .unwrap_or_else(|_| AdapterHealth::new("error", Some("健康状态锁已损坏".to_string())))
    }
}

/// Tool definitions for one tool surface, cached with their token cost.
///
/// The definitions are the largest constant part of every request and the token
/// estimate is a stable function of them, so both are computed once per distinct
/// `(toolsets, excluded)` pair instead of once per model round-trip.
pub(crate) fn tool_payload_for(
    state: &AppState,
    toolsets: Option<&[String]>,
    excluded: &[&'static str],
) -> Arc<ToolPayload> {
    let key = format!("{toolsets:?}|{}", excluded.join(","));
    if let Ok(cache) = state.tool_payloads.lock()
        && let Some(payload) = cache.get(&key)
    {
        return payload.clone();
    }
    #[cfg(test)]
    crate::perf::bump_tool_payload_build();
    let definitions = crate::tools::definitions_for(toolsets, excluded).unwrap_or_else(|err| {
        log::warn!("toolset 解析失败，回退到全部工具: {err}");
        crate::tools::definitions_for(None, excluded).unwrap_or_default()
    });
    let tokens = match serde_json::to_string(&definitions) {
        Ok(json) => crate::compress::estimate_tokens_rough(&json),
        Err(err) => {
            log::warn!("序列化工具定义失败: {err}");
            0
        }
    };
    let catalog = Arc::new(crate::tools::ToolCatalog::from_definitions(&definitions));
    let payload = Arc::new(ToolPayload {
        definitions: Arc::new(definitions),
        catalog,
        tokens,
    });
    if let Ok(mut cache) = state.tool_payloads.lock() {
        cache.insert(key, payload.clone());
    }
    payload
}

pub(crate) fn provider_for(state: &AppState, model: &str) -> Arc<Provider> {
    let mut providers = state.providers.lock().unwrap();
    providers
        .entry(model.to_string())
        .or_insert_with(|| Arc::new(Provider::new(&state.config, model)))
        .clone()
}

/// Rebuild and persist the system prompt from the current files, skills,
/// memory and model. The next turn reads the new prompt without resetting the
/// transcript, so the prefix cache is broken once, not every turn.
pub(crate) async fn refresh_system_prompt(state: &AppState, session: &Arc<Session>) -> Result<()> {
    let prompt = build_system_prompt(
        &state.paths,
        &state.config,
        &session.workspace(),
        &session.model(),
        session.toolsets().as_deref(),
        Some(&session.info().created_at),
    );
    let store = state.sessions.store();
    session.set_system_prompt(store, &prompt).await?;
    session.clear_usage_anchor(store).await?;
    Ok(())
}

pub async fn run(paths: PishPaths, config: Config) -> Result<()> {
    let _lock = acquire_lock(&paths)?;
    #[cfg(unix)]
    check_private_home(&paths)?;
    #[cfg(windows)]
    let ipc_token = Some(write_ipc_token(&paths)?);
    #[cfg(unix)]
    let ipc_token: Option<String> = None;
    let store = Store::open(&paths).await?;
    // One daemon owns all leases; recovery already purged stale rows, but keep
    // the explicit reset for the startup contract.
    store.clear_all_turn_leases().await?;
    let recovery = store.recover_turn_runtime().await?;
    if !recovery.paused_sessions.is_empty() {
        log::warn!(
            "已将 {} 个会话标记为待 /discard（上一回合未完成）",
            recovery.paused_sessions.len()
        );
    }
    if !recovery.queued.is_empty() {
        log::info!("恢复 {} 个排队的回合", recovery.queued.len());
    }
    let (notice_tx, notice_rx) = mpsc::unbounded_channel::<SessionNotice>();
    crate::cron::legacy::remove_os_tick_tasks(&paths);
    // One Telegram client for the whole process: cron delivery, the outbox
    // worker, and the adapter all share its connection pool.
    let telegram_client = if config.telegram.enabled() {
        Some(crate::telegram::TelegramClient::new(&config.telegram)?)
    } else {
        None
    };
    let (cron, trigger_rx) =
        CronService::new(&paths, &config, notice_tx.clone(), telegram_client.as_ref()).await?;
    let telegram_health = std::sync::Mutex::new(if config.telegram.enabled() {
        AdapterHealth::new("starting", None)
    } else {
        AdapterHealth::disabled()
    });
    let state = Arc::new(AppState {
        sessions: SessionManager::new_with_limits(
            store,
            config.workspace.clone(),
            paths.home.join("shell"),
            paths.attachments.clone(),
            config.max_cached_sessions,
            config.max_cached_session_bytes,
        ),
        cron,
        config,
        paths: paths.clone(),
        shutdown: CancellationToken::new(),
        processes: ProcessRegistry::with_notice_sender(notice_tx),
        update: Arc::new(std::sync::Mutex::new(update::load_info(&paths))),
        instance_id: Uuid::new_v4().to_string(),
        providers: std::sync::Mutex::new(HashMap::new()),
        tool_payloads: std::sync::Mutex::new(HashMap::new()),
        telegram_client: std::sync::OnceLock::new(),
        telegram_albums: crate::telegram_album::Albums::default(),
        telegram_health,
        ipc_token,
        handoff_requested: AtomicBool::new(false),
    });
    if let Some(client) = telegram_client {
        let _ = state.telegram_client.set(client);
    }
    start_update_check(state.clone());
    tokio::spawn(notice_consumer(state.clone(), notice_rx));
    restore_queued_admissions(state.clone(), recovery.queued).await?;
    // Trim cron sessions left behind by a previous process before the
    // scheduler starts issuing new runs.
    if let Err(err) = state
        .sessions
        .prune_cron_sessions(state.config.cron.session_retention)
        .await
    {
        log::warn!("清理旧 cron 会话失败: {err:#}");
    }
    tokio::spawn(crate::janitor::maintenance_loop(state.clone()));
    match state.cron.store.recover_interrupted().await {
        Ok(recovered) if recovered > 0 => {
            log::warn!("已将 {recovered} 个上次未完成的 cron 运行标记为 unknown");
        }
        Ok(_) => {}
        Err(err) => log::warn!("恢复 cron 执行台账失败: {err:#}"),
    }
    tokio::spawn(crate::cron::scheduler::run_ticker(
        state.clone(),
        trigger_rx,
    ));

    let name = socket_name(&paths)?;
    let listener = ListenerOptions::new()
        .name(name)
        .try_overwrite(true)
        .create_tokio()
        .context("创建本地 socket 失败（可能已有 daemon 在运行）")?;

    if let Err(err) =
        crate::paths::write_private(&paths.pid_file(), std::process::id().to_string().as_bytes())
    {
        log::warn!("写入 daemon.pid 失败: {err:#}");
    }
    println!("pish daemon listening ({})", paths.home.display());
    log::info!("daemon listening on {}", paths.home.display());

    if state.config.telegram.enabled() {
        if let Err(err) = crate::telegram_outbox::recover_on_start(&state).await {
            log::warn!("telegram outbox recovery failed: {err:#}");
        }
        tokio::spawn(crate::telegram_outbox::run_worker(state.clone()));
    }

    if state.config.telegram.enabled() {
        let telegram_state = state.clone();
        let telegram_config = state.config.telegram.clone();
        tokio::spawn(async move {
            let result = crate::telegram::run(telegram_state.clone(), telegram_config).await;
            match result {
                Ok(()) => {
                    telegram_state.set_telegram_health("stopped", None);
                }
                Err(err) => {
                    log::error!("telegram adapter stopped: {err:#}");
                    telegram_state.set_telegram_health("error", Some(format!("{err:#}")));
                }
            }
        });
    }

    loop {
        tokio::select! {
            _ = state.shutdown.cancelled() => break,
            accepted = listener.accept() => {
                match accepted {
                    Ok(connection) => {
                        let state = state.clone();
                        tokio::spawn(async move {
                            if let Err(err) = handle_connection(connection, state).await {
                                log::warn!("client connection ended: {err:#}");
                            }
                        });
                    }
                    Err(err) => log::warn!("accept failed: {err}"),
                }
            }
        }
    }

    log::info!("daemon stopped");
    let _ = std::fs::remove_file(paths.pid_file());
    #[cfg(windows)]
    let _ = std::fs::remove_file(paths.ipc_token());
    Ok(())
}

fn acquire_lock(paths: &PishPaths) -> Result<std::fs::File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&paths.lock)
        .with_context(|| format!("打开锁文件失败: {}", paths.lock.display()))?;
    file.try_lock().context("另一个 pish daemon 已在运行")?;
    Ok(file)
}

#[cfg(unix)]
fn check_private_home(paths: &PishPaths) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let metadata = std::fs::metadata(&paths.home)
        .with_context(|| format!("读取 PISH_HOME 权限失败: {}", paths.home.display()))?;
    let uid = unsafe { libc::geteuid() };
    if metadata.uid() != uid {
        bail!("PISH_HOME 不属于当前用户: {}", paths.home.display());
    }
    if metadata.permissions().mode() & 0o077 != 0 {
        bail!(
            "PISH_HOME 权限不安全（{:o}），请 chmod 700 {}",
            metadata.permissions().mode() & 0o777,
            paths.home.display()
        );
    }
    Ok(())
}

#[cfg(unix)]
fn check_peer(stream: &Stream) -> Result<()> {
    let credentials = stream.peer_creds().context("读取 IPC peer 凭据失败")?;
    let uid = credentials.euid().context("IPC peer 没有可用的 uid 凭据")?;
    let current = unsafe { libc::geteuid() };
    if uid != current {
        bail!("拒绝非同用户 IPC 连接（peer uid={uid}, current={current}）");
    }
    Ok(())
}

#[cfg(windows)]
fn write_ipc_token(paths: &PishPaths) -> Result<String> {
    let token = Uuid::new_v4().simple().to_string();
    crate::paths::write_private(&paths.ipc_token(), token.as_bytes())
        .with_context(|| format!("写入 IPC token 失败: {}", paths.ipc_token().display()))?;
    Ok(token)
}

#[cfg(windows)]
fn token_matches(expected: &str, provided: &str) -> bool {
    let expected = expected.as_bytes();
    let provided = provided.as_bytes();
    if expected.len() != provided.len() {
        return false;
    }
    expected
        .iter()
        .zip(provided)
        .fold(0u8, |diff, (left, right)| diff | (left ^ right))
        == 0
}

fn start_update_check(state: Arc<AppState>) {
    let Some(repo) = state.config.update_repo.clone() else {
        return;
    };
    tokio::spawn(async move {
        loop {
            if !update::cache_fresh(&state.paths) {
                let paths = state.paths.clone();
                let repo = repo.clone();
                let result =
                    tokio::task::spawn_blocking(move || update::check_and_cache(&paths, &repo))
                        .await;
                match result {
                    Ok(Ok(info)) => {
                        if info.available {
                            log::info!(
                                "发现新版本 {}（当前 {}）",
                                info.latest_version.as_deref().unwrap_or("?"),
                                info.current_version
                            );
                        }
                        if let Ok(mut guard) = state.update.lock() {
                            *guard = info;
                        }
                    }
                    Ok(Err(err)) => log::warn!("检查更新失败: {err:#}"),
                    Err(err) => log::warn!("检查更新任务失败: {err}"),
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        }
    });
}

async fn handle_connection(stream: Stream, state: Arc<AppState>) -> Result<()> {
    #[cfg(unix)]
    check_peer(&stream)?;
    #[cfg(windows)]
    let mut authenticated = false;
    let (read, write) = tokio::io::split(stream);
    let (tx, rx) = mpsc::unbounded_channel::<WireMsg>();
    let writer = tokio::spawn(writer_loop(write, rx));
    let mut reader = BufReader::new(read);
    let mut line = String::new();

    loop {
        line.clear();
        let bytes = reader.read_line(&mut line).await?;
        if bytes == 0 {
            break;
        }
        let message: WireMsg = serde_json::from_str(line.trim_end()).context("解析请求失败")?;

        match message {
            WireMsg::Request { id, method, params } => {
                #[cfg(windows)]
                if !authenticated {
                    if method != "runtime.authenticate" {
                        let _ = tx.send(WireMsg::Error {
                            id,
                            code: "unauthorized".to_string(),
                            message: "IPC 连接尚未认证".to_string(),
                        });
                        break;
                    }
                    let provided = params
                        .get("token")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if !token_matches(state.ipc_token.as_deref().unwrap_or_default(), provided) {
                        let _ = tx.send(WireMsg::Error {
                            id,
                            code: "unauthorized".to_string(),
                            message: "IPC token 无效".to_string(),
                        });
                        break;
                    }
                    authenticated = true;
                    send_result(&tx, id, json!({"ok": true}));
                    continue;
                }
                if let Err(err) = dispatch(&state, id, &method, params, tx.clone()).await {
                    let _ = tx.send(WireMsg::Error {
                        id,
                        code: "error".to_string(),
                        message: format!("{err:#}"),
                    });
                }
            }
            _ => {
                let _ = tx.send(WireMsg::Error {
                    id: 0,
                    code: "protocol".to_string(),
                    message: "期待 request".to_string(),
                });
            }
        }
    }

    drop(tx);
    let _ = writer.await;
    Ok(())
}

async fn writer_loop(mut writer: WriteHalf<Stream>, mut rx: UnboundedReceiver<WireMsg>) {
    while let Some(message) = rx.recv().await {
        let Ok(mut bytes) = serde_json::to_vec(&message) else {
            continue;
        };
        bytes.push(b'\n');
        if writer.write_all(&bytes).await.is_err() {
            break;
        }
        if writer.flush().await.is_err() {
            break;
        }
    }
}

async fn dispatch(
    state: &Arc<AppState>,
    id: u64,
    method: &str,
    params: Value,
    tx: UnboundedSender<WireMsg>,
) -> Result<()> {
    match method {
        "runtime.describe" => {
            let report = crate::report::RuntimeReport::collect(state).await?;
            send_result(&tx, id, serde_json::to_value(report)?);
        }
        "runtime.busy" => {
            let sessions = state.sessions.busy_sessions();
            send_result(&tx, id, json!({ "sessions": sessions }));
        }
        "session.usage" => {
            let session_id = required_str(&params, "session_id")?;
            let session = state.sessions.get(session_id).await?;
            let report = crate::report::session_report(state, &session).await?;
            send_result(&tx, id, serde_json::to_value(report)?);
        }
        "session.ack_interrupted" => {
            let session_id = required_str(&params, "session_id")?;
            let session = state.sessions.get(session_id).await?;
            session.clear_interrupted(state.sessions.store()).await?;
            send_result(&tx, id, json!({"ok": true}));
        }
        "runtime.shutdown" => {
            send_result(&tx, id, json!({"ok": true}));
            state.shutdown.cancel();
        }
        "runtime.restart" => {
            let force = params
                .get("force")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !force {
                let busy = state.sessions.busy_sessions();
                if !busy.is_empty() {
                    bail!(
                        "{}；用 /restart force 强制重启",
                        crate::handoff::format_busy(&busy)
                    );
                }
            }
            if !state.begin_handoff() {
                bail!("重启或更新已在进行中，请稍候");
            }
            let launched = crate::handoff::prepare(
                &state.paths,
                &state.config,
                None,
                force,
                crate::handoff::HandoffAction::Restart,
                None,
            )
            .and_then(|request| crate::handoff::launch(&state.paths, request));
            if let Err(err) = launched {
                state.abort_handoff();
                return Err(err);
            }
            send_result(&tx, id, json!({"ok": true, "message": "正在重启 daemon…"}));
            let state = Arc::clone(state);
            tokio::spawn(async move {
                // 让 IPC 响应先 flush；本地 socket 上 250ms 足够。
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                state.shutdown.cancel();
            });
        }
        "session.create" => {
            let model = params
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or(&state.config.model)
                .to_string();
            let system_prompt = build_system_prompt(
                &state.paths,
                &state.config,
                &state.config.workspace,
                &model,
                None,
                None,
            );
            // Only these two are client-selectable; `cron` is reserved for the
            // scheduler so a caller cannot smuggle a session past retention.
            let kind = match params.get("kind").and_then(Value::as_str) {
                Some("ephemeral") => "ephemeral",
                _ => "user",
            };
            let session = state
                .sessions
                .create_kind(&model, system_prompt, kind)
                .await?;
            send_result(&tx, id, json!({"session": session.info()}));
        }
        "session.resume" => {
            let session_id = required_str(&params, "session_id")?;
            let session = state.sessions.resume(session_id).await?;
            send_result(&tx, id, json!({"session": session.info()}));
        }
        "session.messages" => {
            let session_id = required_str(&params, "session_id")?;
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(20)
                .clamp(1, 100) as usize;
            let before_seq = params.get("before_seq").and_then(Value::as_i64);
            let session = state.sessions.get(session_id).await?;
            let (selected, total, filtered_total) = session.page_messages(limit, before_seq);
            let messages: Vec<Value> = selected
                .iter()
                .map(|message| message_payload(message.as_ref()))
                .collect();
            send_result(
                &tx,
                id,
                json!({
                    "messages": messages,
                    "total": total,
                    "filtered_total": filtered_total,
                    "limit": limit,
                }),
            );
        }
        "session.list" => {
            let include_cron = params.get("all").and_then(Value::as_bool).unwrap_or(false);
            let sessions = state.sessions.list(50, include_cron).await?;
            send_result(&tx, id, json!({"sessions": sessions}));
        }
        "session.search" => {
            let query = required_str(&params, "query")?;
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(20)
                .clamp(1, 50) as i64;
            let results = state
                .sessions
                .store()
                .search_messages(query, limit, crate::store::SearchOptions::default())
                .await?;
            send_result(&tx, id, json!({"results": results}));
        }
        "session.read_around" => {
            let message_id = required_str(&params, "message_id")?;
            let window = params
                .get("window")
                .and_then(Value::as_u64)
                .unwrap_or(5)
                .clamp(1, 20) as usize;
            let Some(message) = state
                .sessions
                .store()
                .load_message_by_id(message_id)
                .await?
            else {
                bail!("消息不存在: {message_id}");
            };
            let messages = state
                .sessions
                .store()
                .load_messages_around(&message.session_id, message_id, window)
                .await?;
            if messages.is_empty() {
                bail!("该消息没有可读取的上下文: {message_id}");
            }
            send_result(
                &tx,
                id,
                json!({
                    "session_id": message.session_id,
                    "anchor_id": message_id,
                    "window": window,
                    "messages": messages.iter().map(message_payload).collect::<Vec<_>>(),
                }),
            );
        }
        "session.set_model" => {
            let session_id = required_str(&params, "session_id")?;
            let model = required_str(&params, "model")?;
            let session = state.sessions.get(session_id).await?;
            session.set_model(state.sessions.store(), model).await?;
            // The prompt names the model and carries model-specific guidance.
            // Rebuild it now; the next turn reads the new bytes.
            refresh_system_prompt(state, &session).await?;
            send_result(&tx, id, json!({"ok": true}));
        }
        "session.refresh_prompt" => {
            let session_id = required_str(&params, "session_id")?;
            let session = state.sessions.get(session_id).await?;
            refresh_system_prompt(state, &session).await?;
            send_result(&tx, id, json!({"ok": true}));
        }
        "session.steer" => {
            let session_id = required_str(&params, "session_id")?;
            let text = required_str(&params, "text")?;
            let session = state.sessions.get(session_id).await?;
            if session.active_turn_id().is_none() {
                bail!("当前没有进行中的回合");
            }
            let queued = session.queue_steering(text);
            send_result(&tx, id, json!({"ok": true, "queued": queued}));
        }
        "session.set_reasoning" => {
            let session_id = required_str(&params, "session_id")?;
            let level = required_str(&params, "level")?;
            let session = state.sessions.get(session_id).await?;
            let trimmed = level.trim();
            let level = if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("auto")
                || trimmed.eq_ignore_ascii_case("reset")
            {
                None
            } else {
                Some(
                    crate::reasoning::ReasoningLevel::parse(trimmed)
                        .map_err(|err| anyhow::anyhow!(err))?,
                )
            };
            session
                .set_reasoning_effort(state.sessions.store(), level)
                .await?;
            send_result(&tx, id, json!({"ok": true}));
        }
        "session.set_title" => {
            let session_id = required_str(&params, "session_id")?;
            let title = required_str(&params, "title")?;
            let session = state.sessions.get(session_id).await?;
            session.set_title(state.sessions.store(), title).await?;
            send_result(&tx, id, json!({"ok": true}));
        }
        "session.interrupt" => {
            let session_id = required_str(&params, "session_id")?;
            let session = state.sessions.get(session_id).await?;
            let expected = params.get("turn_id").and_then(Value::as_str);
            let outcome = session.interrupt(expected);
            let killed = state.processes.kill_session(&session.id).await;
            send_result(
                &tx,
                id,
                json!({"interrupt": outcome, "background_killed": killed}),
            );
        }
        "session.delete" => {
            let session_id = required_str(&params, "session_id")?;
            state.sessions.delete(session_id).await?;
            send_result(&tx, id, json!({"ok": true}));
        }
        "session.clarify_respond" => {
            let session_id = required_str(&params, "session_id")?;
            let clarify_id = required_str(&params, "clarify_id")?;
            let values = params
                .get("values")
                .and_then(Value::as_array)
                .map(|values| {
                    values
                        .iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let session = state.sessions.get(session_id).await?;
            if params
                .get("cancel")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                // Abandoned (session switched away): drop the sender so the
                // tool reports `cancelled` instead of a skip it never got.
                session.cancel_clarify(clarify_id);
            } else {
                session
                    .answer_clarify(clarify_id, values)
                    .map_err(anyhow::Error::msg)?;
            }
            send_result(&tx, id, json!({"ok": true}));
        }
        "session.attach_turn" => {
            let session_id = required_str(&params, "session_id")?.to_string();
            let session = state.sessions.get(&session_id).await?;
            // An attaching viewer declares whether it answers clarify
            // questions; only then do the questions reach its stream.
            let interactive = params
                .get("interactive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if interactive {
                session.set_clarify_available(true);
            }
            let clarify = WireClarify::for_client(interactive);
            let current = session.current_turn_events();
            let queued = session.queued_turn_events();
            for (_, events) in current.iter().chain(queued.iter()) {
                let rx = events.subscribe();
                tokio::spawn(wire_forward(session_id.clone(), rx, tx.clone(), clarify));
            }
            let queued_ids = queued
                .iter()
                .map(|(turn_id, _)| turn_id.clone())
                .collect::<Vec<_>>();
            send_result(
                &tx,
                id,
                json!({
                    "attached": current.is_some() || !queued.is_empty(),
                    "turn_id": current.as_ref().map(|(turn_id, _)| turn_id),
                    "queued": queued_ids,
                }),
            );
        }
        "session.pending_clarify" => {
            let session_id = required_str(&params, "session_id")?;
            let session = state.sessions.get(session_id).await?;
            send_result(&tx, id, json!({"pending": session.pending_clarify_info()}));
        }
        "session.queue" => {
            let session_id = required_str(&params, "session_id")?;
            let session = state.sessions.get(session_id).await?;
            send_result(
                &tx,
                id,
                json!({
                    "session_id": session.id,
                    "paused": session.is_queue_paused(),
                    "queued": session.queued_len(),
                    "items": session.queue_snapshot(),
                }),
            );
        }
        "session.queue_cancel" => {
            let session_id = required_str(&params, "session_id")?;
            let admission_id = required_str(&params, "admission_id")?;
            let session = state.sessions.get(session_id).await?;
            match session.remove_queued(admission_id) {
                Some((index, prompt)) => {
                    let cancelled = state
                        .sessions
                        .store()
                        .cancel_admission(&prompt.admission_id, "user cancelled")
                        .await?;
                    if cancelled {
                        turn_loop::admission::delete_queue_images(
                            &state.paths,
                            &session.id,
                            &prompt.admission_id,
                        );
                        if !session.is_queue_paused() && !session.is_busy() {
                            start_next_queued(state, &session);
                        }
                        send_result(&tx, id, json!({"cancelled": true, "reason": "cancelled"}));
                    } else {
                        session.restore_queued_at(index, prompt);
                        if !session.is_queue_paused() && !session.is_busy() {
                            start_next_queued(state, &session);
                        }
                        send_result(
                            &tx,
                            id,
                            json!({"cancelled": false, "reason": "already_started"}),
                        );
                    }
                }
                None => {
                    let status = state
                        .sessions
                        .store()
                        .get_admission(admission_id)
                        .await?
                        .map(|row| row.status)
                        .unwrap_or_else(|| "not_found".to_string());
                    send_result(&tx, id, json!({"cancelled": false, "reason": status}));
                }
            }
        }
        "session.queue_clear" => {
            let session_id = required_str(&params, "session_id")?;
            let session = state.sessions.get(session_id).await?;
            let prompts = session.clear_queue();
            let mut cancelled = 0usize;
            for (index, prompt) in prompts.into_iter().enumerate() {
                match state
                    .sessions
                    .store()
                    .cancel_admission(&prompt.admission_id, "queue cleared")
                    .await
                {
                    Ok(true) => {
                        turn_loop::admission::delete_queue_images(
                            &state.paths,
                            &session.id,
                            &prompt.admission_id,
                        );
                        cancelled += 1;
                    }
                    Ok(false) => session.restore_queued_at(index, prompt),
                    Err(err) => {
                        log::warn!("清空队列时取消失败: {err:#}");
                        session.restore_queued_at(index, prompt);
                    }
                }
            }
            send_result(&tx, id, json!({"cancelled": cancelled}));
        }
        "session.compact" => {
            let session_id = required_str(&params, "session_id")?.to_string();
            let session = state.sessions.get(&session_id).await?;
            let (events, rx) = turn_events();
            tokio::spawn(wire_forward(
                session_id,
                rx,
                tx.clone(),
                WireClarify::Interactive,
            ));
            let turn_id = compression::start_compaction(state.clone(), session, events).await?;
            send_result(&tx, id, json!({"started": true, "turn_id": turn_id}));
        }
        "session.resolve_unknown" => {
            let session_id = required_str(&params, "session_id")?;
            let resolved = state.sessions.resolve_unknown(session_id).await?;
            if let Ok(session) = state.sessions.resume(session_id).await {
                start_next_queued(state, &session);
            }
            send_result(&tx, id, json!({"resolved": resolved}));
        }
        "memory.get" => {
            let memory = memory::read(&state.paths, MemoryTarget::Memory)?;
            let user = memory::read(&state.paths, MemoryTarget::User)?;
            send_result(&tx, id, json!({"memory": memory, "user": user}));
        }
        "memory.append" => {
            let target = MemoryTarget::parse(required_str(&params, "target")?)?;
            let content = required_str(&params, "content")?;
            let text = memory::append(&state.paths, target, content)?;
            send_result(&tx, id, json!({"content": text}));
        }
        "prompt.attach" => {
            let session_id = required_str(&params, "session_id")?.to_string();
            let admission_id = params.get("admission_id").and_then(Value::as_str);
            let turn_id = params.get("turn_id").and_then(Value::as_str);
            // Same contract as `prompt.submit`: the attacher says whether it
            // renders and answers clarify questions.
            let interactive = params
                .get("interactive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if admission_id.is_none() && turn_id.is_none() {
                bail!("需要 admission_id 或 turn_id");
            }
            let session = state.sessions.get(&session_id).await?;
            if interactive {
                session.set_clarify_available(true);
            }
            let attach = match session.attach(admission_id, turn_id) {
                crate::session::AttachResult::NotFound => match admission_id {
                    Some(admission_id) => {
                        match state.sessions.store().get_admission(admission_id).await? {
                            Some(row) => crate::session::AttachResult::Finished {
                                status: row.status,
                                turn_id: row.turn_id,
                            },
                            None if session.is_queue_paused() => {
                                crate::session::AttachResult::Paused
                            }
                            None => crate::session::AttachResult::NotFound,
                        }
                    }
                    None if session.is_queue_paused() => crate::session::AttachResult::Paused,
                    None => crate::session::AttachResult::NotFound,
                },
                other => other,
            };
            match attach {
                crate::session::AttachResult::Attached {
                    events: attach_events,
                    running,
                    turn_id,
                    admission_id,
                    receiver_count,
                } => {
                    let mut count = receiver_count;
                    if count == 0 {
                        let rx = attach_events.subscribe();
                        count = 1;
                        let clarify = WireClarify::for_client(interactive);
                        tokio::spawn(wire_forward(session_id.clone(), rx, tx.clone(), clarify));
                    }
                    send_result(
                        &tx,
                        id,
                        json!({
                            "attached": true,
                            "running": running,
                            "turn_id": turn_id,
                            "admission_id": admission_id,
                            "receiver_count": count,
                        }),
                    );
                }
                crate::session::AttachResult::Finished { status, turn_id } => send_result(
                    &tx,
                    id,
                    json!({"attached": false, "status": status, "turn_id": turn_id}),
                ),
                crate::session::AttachResult::Paused => {
                    send_result(&tx, id, json!({"attached": false, "status": "paused"}))
                }
                crate::session::AttachResult::NotFound => {
                    send_result(&tx, id, json!({"attached": false, "status": "not_found"}))
                }
            }
        }
        "prompt.submit" => {
            let session_id = required_str(&params, "session_id")?.to_string();
            let text = required_str(&params, "text")?.to_string();
            let submission_id = params
                .get("submission_id")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            // The submitting client declares whether its event loop renders
            // and answers clarify questions; a headless `pish "<prompt>"`
            // loop does not, so its turns must not park a question.
            let interactive = params
                .get("interactive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let session = state.sessions.get(&session_id).await?;
            let origin = params
                .get("origin")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let input = TurnInput {
                text,
                images: Vec::new(),
                origin,
                clarify: interactive,
            };

            let (events, event_rx) = turn_events();
            tokio::spawn(wire_forward(
                session_id.clone(),
                event_rx,
                tx.clone(),
                WireClarify::for_client(interactive),
            ));

            let outcome = submit_turn(
                state.clone(),
                session.clone(),
                input,
                CancellationToken::new(),
                events,
                PromptKind::User,
                QueuePlacement::Back,
                submission_id,
            )
            .await
            .map_err(anyhow::Error::msg)?;
            let mut attached = outcome.attached;
            let mut already_attached = outcome.already_attached;
            // The interactive client that just attached is the live viewer; let
            // queued turns ask questions from here on.
            if interactive {
                session.set_clarify_available(true);
            }
            if !attached
                && matches!(outcome.status.as_str(), "queued" | "started")
                && let crate::session::AttachResult::Attached {
                    events: attach_events,
                    receiver_count,
                    ..
                } = session.attach(Some(&outcome.admission_id), Some(&outcome.turn_id))
            {
                if receiver_count == 0 {
                    let rx = attach_events.subscribe();
                    // An interactive client needs the stream without the
                    // delivery-only filter; anything else keeps the filter.
                    let clarify = WireClarify::for_client(interactive);
                    tokio::spawn(wire_forward(session_id.clone(), rx, tx.clone(), clarify));
                    attached = true;
                } else {
                    already_attached = true;
                }
            }
            send_result(
                &tx,
                id,
                json!({
                    "accepted": true,
                    "started": outcome.started,
                    "queued": outcome.queued,
                    "paused": outcome.paused,
                    "admission_id": outcome.admission_id,
                    "turn_id": outcome.turn_id,
                    "position": outcome.position,
                    "attached": attached,
                    "already_attached": already_attached,
                    "status": outcome.status,
                }),
            );
        }
        "cron.trigger" => {
            let job_id = required_str(&params, "job_id")?.to_string();
            let prompt = params
                .get("prompt")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let source = params
                .get("source")
                .and_then(Value::as_str)
                .unwrap_or("cli")
                .to_string();
            let trigger = crate::cron::service::CronTrigger {
                job_id,
                prompt,
                source,
                notify_session: None,
            };
            let result = crate::cron::scheduler::dispatch_trigger(state, trigger).await?;
            send_result(&tx, id, result);
        }
        "cron.cancel" => {
            let job_id = required_str(&params, "job_id")?;
            let cancelled = state.cron.cancel(job_id);
            send_result(&tx, id, json!({"ok": cancelled, "job_id": job_id}));
        }
        "cron.tick" => {
            let executed = crate::cron::scheduler::tick(state).await?;
            send_result(&tx, id, json!({"executed": executed}));
        }
        "cron.status" => {
            let status = crate::cron::scheduler::status(state).await?;
            send_result(&tx, id, status);
        }
        _ => bail!("未知方法: {method}"),
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_turn_once(
    state: Arc<AppState>,
    session: Arc<Session>,
    input: TurnInput,
    cancel: CancellationToken,
    events: TurnEvents,
    turn_id: String,
    admission_id: Option<String>,
) -> turn_loop::TurnOutcome {
    let scheduling = state.config.cron.allow_agent_scheduling;
    let excluded_tools: Vec<&'static str> = if scheduling {
        Vec::new()
    } else {
        vec!["cronjob_manage"]
    };
    // Snapshot before the move: both the runtime and the input need it.
    let clarify = input.clarify && session.clarify_available();
    let ctx = TurnContext {
        state: state.clone(),
        session: session.clone(),
        turn_id: turn_id.clone(),
        input,
        admission_id: admission_id.clone(),
        cancel,
        cancel_reason: Arc::new(std::sync::Mutex::new(None)),
        events: events.clone(),
        clarify_available: clarify,
        options: TurnOptions {
            max_iterations: state.config.max_turn_iterations,
            excluded_tools,
        },
    };
    let result = AssertUnwindSafe(turn_loop::run_turn(ctx))
        .catch_unwind()
        .await;
    match result {
        Ok(outcome) => {
            log::debug!(
                "turn {turn_id} finished: status={:?} exit={:?} message={:?}",
                outcome.status,
                outcome.exit_reason,
                outcome.message_id
            );
            outcome
        }
        Err(_) => {
            log::error!("turn {turn_id} panicked");
            finish_turn_panic(&state, &session, &turn_id, admission_id.as_deref(), &events).await
        }
    }
}

/// Terminal cleanup for a panicked turn: no lease, no started admission, a
/// visible assistant notice and a failed event.
pub(crate) async fn finish_turn_panic(
    state: &Arc<AppState>,
    session: &Arc<Session>,
    turn_id: &str,
    admission_id: Option<&str>,
    events: &TurnEvents,
) -> turn_loop::TurnOutcome {
    let store = state.sessions.store();
    let error = "回合发生 panic".to_string();
    if let Some(admission_id) = admission_id {
        let _ = store
            .finish_admission(
                admission_id,
                AdmissionStatus::Failed,
                "turn_panic",
                Some(&error),
            )
            .await;
    }
    let _ = store.clear_turn_lease(&session.id).await;
    let _ = store
        .set_session_exit(&session.id, "turn_panic", Some(&error))
        .await;
    let _ = store.set_active_turn(&session.id, None).await;
    session.finish_turn_state(turn_id);
    let _ = session
        .push_message_meta(
            store,
            "assistant",
            "[pish] 回合发生 panic",
            None,
            None,
            None,
            crate::store::MessageMeta {
                finish_reason: Some("failed".to_string()),
                ..Default::default()
            },
        )
        .await;
    let _ = events.send(TurnEvent::Failed {
        turn_id: turn_id.to_string(),
        error: error.clone(),
        exit_reason: "failed".to_string(),
    });
    turn_loop::TurnOutcome {
        status: turn_loop::TurnStatus::Failed,
        exit_reason: turn_loop::TurnExitReason::Failed,
        final_response: None,
        message_id: None,
        usage: Default::default(),
        estimated_cost_usd: 0.0,
    }
}

pub(crate) async fn run_queue(state: Arc<AppState>, session: Arc<Session>, first: QueuedPrompt) {
    let mut next = Some(first);
    while let Some(queued) = next {
        let QueuedPrompt {
            admission_id,
            turn_id,
            input,
            cancel,
            events,
            kind,
            ..
        } = queued;
        // Foreground priority: a user turn preempts a review from the previous
        // turn, bounded so a wedged provider call cannot delay the prompt.
        if kind == PromptKind::User {
            session.preempt_review(crate::review::CANCEL_TIMEOUT).await;
        }
        let outcome = AssertUnwindSafe(run_turn_once(
            state.clone(),
            session.clone(),
            input,
            cancel,
            events,
            turn_id,
            Some(admission_id),
        ))
        .catch_unwind()
        .await;
        if outcome.is_err() {
            log::error!("run_queue panicked for session {}", session.id);
            let _ = state
                .sessions
                .store()
                .set_active_turn(&session.id, None)
                .await;
        }
        next = session.finish_turn();
    }
    start_notice_turn(state, session).await;
}

/// Type-erased spawn for `run_queue`.
///
/// `run_queue -> start_notice_turn -> submit_turn -> run_queue` is a real
/// cycle; erasing the future at this boundary keeps the auto-trait/opaque-type
/// computation finite without changing behavior.
pub(crate) fn spawn_run_queue(state: Arc<AppState>, session: Arc<Session>, prompt: QueuedPrompt) {
    let future: futures::future::BoxFuture<'static, ()> =
        Box::pin(run_queue(state, session, prompt));
    tokio::spawn(future);
}

#[derive(Debug, Clone)]
pub(crate) struct SubmitOutcome {
    pub admission_id: String,
    pub turn_id: String,
    pub started: bool,
    pub queued: bool,
    pub paused: bool,
    pub position: usize,
    pub attached: bool,
    pub already_attached: bool,
    pub status: String,
}

/// Persist the admission before it enters the in-memory queue, so a crash keeps
/// the prompt and a duplicate `submission_id` is idempotent.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn submit_turn(
    state: Arc<AppState>,
    session: Arc<Session>,
    input: TurnInput,
    cancel: CancellationToken,
    events: TurnEvents,
    kind: PromptKind,
    placement: QueuePlacement,
    submission_id: Option<String>,
) -> std::result::Result<SubmitOutcome, String> {
    let submission_id = submission_id.unwrap_or_else(|| Uuid::new_v4().to_string());
    let admission_id = Uuid::new_v4().to_string();
    let turn_id = Uuid::new_v4().to_string();
    let images_json = if input.images.is_empty() {
        "[]".to_string()
    } else {
        turn_loop::admission::persist_queue_images(
            &state.paths,
            &session.id,
            &admission_id,
            &input.images,
        )
        .map_err(|err| format!("{err:#}"))?
    };
    let paused = session.is_queue_paused();
    let (row, created) = state
        .sessions
        .store()
        .enqueue_admission(SubmitAdmission {
            id: &admission_id,
            session_id: &session.id,
            submission_id: &submission_id,
            text: &input.text,
            origin: input.origin.as_deref(),
            kind: kind.as_str(),
            images_json: &images_json,
        })
        .await
        .map_err(|err| format!("{err:#}"))?;
    if !created {
        if images_json != "[]" {
            turn_loop::admission::delete_queue_images(&state.paths, &session.id, &admission_id);
        }
        let (already_attached, attached_turn) =
            match session.attach(Some(&row.id), row.turn_id.as_deref()) {
                crate::session::AttachResult::Attached {
                    receiver_count,
                    turn_id,
                    ..
                } => (receiver_count > 0, turn_id),
                _ => (false, row.turn_id.clone().unwrap_or_default()),
            };
        return Ok(SubmitOutcome {
            admission_id: row.id.clone(),
            turn_id: attached_turn,
            started: row.status == "started",
            queued: row.status == "queued",
            paused,
            position: session.queued_len(),
            attached: false,
            already_attached,
            status: row.status.clone(),
        });
    }

    let prompt = QueuedPrompt {
        admission_id: row.id.clone(),
        turn_id: turn_id.clone(),
        input,
        kind,
        created_at: row.created_at.clone(),
        cancel,
        events,
    };
    match session.begin_or_enqueue(prompt, placement, state.config.max_queued_prompts) {
        Ok(StartOutcome::Started(prompt)) => {
            spawn_run_queue(state, session.clone(), prompt);
            Ok(SubmitOutcome {
                admission_id: row.id,
                turn_id,
                started: true,
                queued: false,
                paused,
                position: 0,
                attached: true,
                already_attached: false,
                status: "started".to_string(),
            })
        }
        Ok(StartOutcome::Queued) => Ok(SubmitOutcome {
            admission_id: row.id,
            turn_id,
            started: false,
            queued: true,
            paused,
            position: session.queued_len(),
            attached: true,
            already_attached: false,
            status: "queued".to_string(),
        }),
        Err(err) => {
            let _ = state
                .sessions
                .store()
                .finish_admission(
                    &row.id,
                    AdmissionStatus::Cancelled,
                    "enqueue_failed",
                    Some(&err),
                )
                .await;
            if images_json != "[]" {
                turn_loop::admission::delete_queue_images(&state.paths, &session.id, &row.id);
            }
            Err(err)
        }
    }
}

/// Rebuild the in-memory queue from durable admissions after a restart.
pub(crate) async fn restore_queued_admissions(
    state: Arc<AppState>,
    admissions: Vec<AdmissionRow>,
) -> Result<()> {
    restore_queued_admissions_with(state, admissions, None).await
}

/// `sender` lets tests inject the Telegram transport; production passes `None`
/// and the delivery path uses `BotSender`.
pub(crate) async fn restore_queued_admissions_with(
    state: Arc<AppState>,
    admissions: Vec<AdmissionRow>,
    sender: Option<Arc<dyn telegram_outbox::TelegramSender>>,
) -> Result<()> {
    for admission in admissions {
        let session = match state.sessions.resume(&admission.session_id).await {
            Ok(session) => session,
            Err(err) => {
                log::warn!("恢复排队回合失败（会话 {}）: {err:#}", admission.session_id);
                let _ = state
                    .sessions
                    .store()
                    .finish_admission(
                        &admission.id,
                        AdmissionStatus::Failed,
                        "missing_queued_session",
                        Some(&format!("{err:#}")),
                    )
                    .await;
                continue;
            }
        };
        let images = match turn_loop::admission::load_queue_images(
            &state.paths,
            &admission.session_id,
            &admission.images_json,
        ) {
            Ok(images) => images,
            Err(err) => {
                log::warn!("恢复排队图片失败: {err:#}");
                let _ = state
                    .sessions
                    .store()
                    .finish_admission(
                        &admission.id,
                        AdmissionStatus::Failed,
                        "missing_queued_image",
                        Some(&format!("{err:#}")),
                    )
                    .await;
                continue;
            }
        };
        let (events, rx) = turn_events();
        if let Some(chat_id) = admission
            .origin
            .as_deref()
            .and_then(|origin| origin.strip_prefix("telegram:"))
            .and_then(|chat| chat.parse::<i64>().ok())
            && state.config.telegram.enabled()
        {
            tokio::spawn(telegram_queue_delivery_owned(
                state.clone(),
                chat_id,
                rx,
                sender.clone(),
            ));
        }
        let kind = PromptKind::parse(&admission.kind);
        let placement = match kind {
            PromptKind::Notice => QueuePlacement::FrontNotice,
            PromptKind::User => QueuePlacement::Back,
        };
        // Restored turns come from a durable queue: only a Telegram origin has a
        // live surface (the bot), and only while it is enabled.
        let restored_interactive = admission
            .origin
            .as_deref()
            .is_some_and(|origin| origin.starts_with("telegram:"))
            && state.config.telegram.enabled();
        if restored_interactive {
            session.set_clarify_available(true);
        }
        let prompt = QueuedPrompt {
            admission_id: admission.id.clone(),
            turn_id: Uuid::new_v4().to_string(),
            input: TurnInput {
                text: admission.text.clone(),
                images,
                origin: admission.origin.clone(),
                clarify: restored_interactive,
            },
            kind,
            created_at: admission.created_at.clone(),
            cancel: CancellationToken::new(),
            events,
        };
        match session.begin_or_enqueue(prompt, placement, state.config.max_queued_prompts) {
            Ok(StartOutcome::Started(prompt)) => {
                spawn_run_queue(state.clone(), session.clone(), prompt);
            }
            Ok(StartOutcome::Queued) => {}
            Err(err) => {
                let _ = state
                    .sessions
                    .store()
                    .finish_admission(
                        &admission.id,
                        AdmissionStatus::Cancelled,
                        "enqueue_failed",
                        Some(&err),
                    )
                    .await;
            }
        }
    }
    Ok(())
}

pub(crate) fn start_next_queued(state: &Arc<AppState>, session: &Arc<Session>) {
    if session.is_queue_paused() {
        return;
    }
    if let Some(next) = session.take_next_if_idle() {
        spawn_run_queue(state.clone(), session.clone(), next);
    }
}

/// Which clarify events this stream carries. A delivery-only consumer keeps
/// `Unavailable`: the question never reaches it, and the turn is told up front
/// that nobody will answer.
#[derive(Clone, Copy)]
enum WireClarify {
    Unavailable,
    Interactive,
}

impl WireClarify {
    fn for_client(interactive: bool) -> Self {
        match interactive {
            true => Self::Interactive,
            false => Self::Unavailable,
        }
    }
}

async fn wire_forward(
    session_id: String,
    mut rx: tokio::sync::broadcast::Receiver<TurnEvent>,
    tx: UnboundedSender<WireMsg>,
    clarify: WireClarify,
) {
    loop {
        let event = match rx.recv().await {
            Ok(event) => event,
            Err(RecvError::Lagged(missed)) => {
                log::warn!("事件流落后，丢弃 {missed} 条增量（会话 {session_id}）");
                let message =
                    wire_event_with(&session_id, "stream.lagged", json!({"missed": missed}));
                if tx.send(message).is_err() {
                    break;
                }
                continue;
            }
            Err(RecvError::Closed) => break,
        };
        let message = match event {
            TurnEvent::Started {
                turn_id,
                admission_id,
            } => wire_event_with(
                &session_id,
                "turn.started",
                json!({"turn_id": turn_id, "admission_id": admission_id}),
            ),
            TurnEvent::Step {
                turn_id,
                iteration,
                max_iterations,
            } => wire_event_with(
                &session_id,
                "turn.step",
                json!({
                    "turn_id": turn_id,
                    "iteration": iteration,
                    "max_iterations": max_iterations,
                }),
            ),
            TurnEvent::Text { turn_id, text } => wire_event_with(
                &session_id,
                "text.delta",
                json!({"turn_id": turn_id, "text": text}),
            ),
            TurnEvent::Reasoning { turn_id, text } => wire_event_with(
                &session_id,
                "reasoning.delta",
                json!({"turn_id": turn_id, "text": text}),
            ),
            TurnEvent::ToolStarted {
                turn_id,
                call_id,
                name,
                index,
                total,
            } => wire_event_with(
                &session_id,
                "tool.started",
                json!({
                    "turn_id": turn_id,
                    "call_id": call_id,
                    "name": name,
                    "index": index,
                    "total": total,
                }),
            ),
            TurnEvent::ToolCompleted {
                turn_id,
                call_id,
                name,
                status,
                duration_ms,
                preview,
            } => wire_event_with(
                &session_id,
                "tool.completed",
                json!({
                    "turn_id": turn_id,
                    "call_id": call_id,
                    "name": name,
                    "status": status,
                    "duration_ms": duration_ms,
                    "preview": preview,
                }),
            ),
            TurnEvent::ClarifyRequested { .. } if matches!(clarify, WireClarify::Unavailable) => {
                continue;
            }
            TurnEvent::ClarifySettled { .. } if matches!(clarify, WireClarify::Unavailable) => {
                continue;
            }
            TurnEvent::ClarifyRequested {
                session_id: clarify_session_id,
                clarify_id,
                question,
                choices,
                multi_select,
                index,
                total,
                chat_id,
            } => wire_event_with(
                &session_id,
                "clarify.requested",
                json!({
                    "clarify_id": clarify_id,
                    "session_id": clarify_session_id,
                    "question": question,
                    "choices": choices,
                    "multi_select": multi_select,
                    "index": index,
                    "total": total,
                    "chat_id": chat_id,
                }),
            ),
            TurnEvent::ClarifySettled {
                clarify_id,
                reason,
                detail,
            } => wire_event_with(
                &session_id,
                "clarify.settled",
                json!({"clarify_id": clarify_id, "reason": reason, "detail": detail}),
            ),
            TurnEvent::Retrying {
                turn_id,
                attempt,
                max_attempts,
                delay_ms,
                reason,
            } => wire_event_with(
                &session_id,
                "retrying",
                json!({
                    "turn_id": turn_id,
                    "attempt": attempt,
                    "max_attempts": max_attempts,
                    "delay_ms": delay_ms,
                    "reason": reason,
                }),
            ),
            TurnEvent::Compaction {
                turn_id,
                phase,
                status,
                before_tokens,
                after_tokens,
                attempt,
                max_attempts,
                error,
            } => wire_event_with(
                &session_id,
                "compaction",
                json!({
                    "turn_id": turn_id,
                    "phase": phase,
                    "status": status,
                    "before_tokens": before_tokens,
                    "after_tokens": after_tokens,
                    "attempt": attempt,
                    "max_attempts": max_attempts,
                    "error": error,
                }),
            ),
            TurnEvent::Usage {
                turn_id,
                usage,
                estimated_cost_usd,
            } => wire_event_with(
                &session_id,
                "usage",
                json!({
                    "turn_id": turn_id,
                    "usage": usage,
                    "estimated_cost_usd": estimated_cost_usd,
                }),
            ),
            TurnEvent::Completed {
                turn_id,
                message_id,
                exit_reason,
                usage,
                estimated_cost_usd,
            } => wire_event_with(
                &session_id,
                "turn.completed",
                json!({
                    "turn_id": turn_id,
                    "message_id": message_id,
                    "exit_reason": exit_reason,
                    "usage": usage,
                    "estimated_cost_usd": estimated_cost_usd,
                }),
            ),
            TurnEvent::Interrupted { turn_id, reason } => wire_event_with(
                &session_id,
                "turn.interrupted",
                json!({"turn_id": turn_id, "reason": reason}),
            ),
            TurnEvent::Failed {
                turn_id,
                error,
                exit_reason,
            } => wire_event_with(
                &session_id,
                "turn.failed",
                json!({"turn_id": turn_id, "error": error, "exit_reason": exit_reason}),
            ),
        };
        if tx.send(message).is_err() {
            break;
        }
    }
}

fn wire_event_with(session_id: &str, event: &str, data: Value) -> WireMsg {
    wire_event(event, session_id, data)
}

fn wire_event(event: &str, session_id: &str, data: Value) -> WireMsg {
    let mut data = data;
    if let Value::Object(map) = &mut data {
        map.insert(
            "session_id".to_string(),
            Value::String(session_id.to_string()),
        );
    }
    WireMsg::Event {
        event: event.to_string(),
        data,
    }
}

async fn notice_consumer(state: Arc<AppState>, mut rx: mpsc::UnboundedReceiver<SessionNotice>) {
    while let Some(notice) = rx.recv().await {
        let session = match state.sessions.get(&notice.session_id).await {
            Ok(session) => session,
            Err(err) => {
                log::warn!("后台通知找不到会话 {}: {err:#}", notice.session_id);
                continue;
            }
        };
        session.push_notice(notice);
        start_notice_turn(state.clone(), session).await;
    }
}

pub(crate) async fn start_notice_turn(state: Arc<AppState>, session: Arc<Session>) {
    let notices = session.take_notices();
    if notices.is_empty() {
        return;
    }
    let origin = notices.iter().find_map(|notice| notice.origin.clone());
    let text = format_notice_batch(&notices);
    let input = TurnInput {
        text: text.clone(),
        images: Vec::new(),
        origin: origin.clone(),
        // A notice turn has no viewer that could answer (see PromptKind::Notice).
        clarify: false,
    };
    // A paused session has an unresolved turn: queue the notice durably and
    // skip delivery, because no live frontend is waiting for it.
    if session.is_queue_paused() {
        let (events, _rx) = turn_events();
        if let Err(err) = submit_turn(
            state.clone(),
            session.clone(),
            input,
            CancellationToken::new(),
            events,
            PromptKind::Notice,
            QueuePlacement::FrontNotice,
            None,
        )
        .await
        {
            log::warn!("后台通知入队失败: {err}");
            for notice in notices {
                session.push_notice(notice);
            }
        }
        return;
    }
    let (events, rx) = turn_events();
    tokio::spawn(deliver_notice_events(state.clone(), origin, text, rx));
    if let Err(err) = submit_turn(
        state.clone(),
        session.clone(),
        input,
        CancellationToken::new(),
        events,
        PromptKind::Notice,
        QueuePlacement::FrontNotice,
        None,
    )
    .await
    {
        log::warn!("启动后台通知回合失败: {err}");
        for notice in notices {
            session.push_notice(notice);
        }
    }
}

fn format_notice_batch(notices: &[SessionNotice]) -> String {
    let bodies = notices
        .iter()
        .map(|notice| notice.text.as_str())
        .collect::<Vec<_>>();
    if bodies.len() == 1 {
        return bodies[0].to_string();
    }
    format!(
        "[IMPORTANT: {} 个后台进程已完成。请把这些结果作为一个批次处理，保留失败和可执行的输出。]\n\n{}",
        bodies.len(),
        bodies.join("\n\n")
    )
}

/// A restored queued turn has no live wire consumer. Deliver its final answer
/// through the Telegram outbox exactly once; a lagged delta is fine because the
/// final text is buffered from the same stream the outbox receives.
pub(crate) async fn telegram_queue_delivery(
    state: Arc<AppState>,
    chat_id: i64,
    rx: tokio::sync::broadcast::Receiver<TurnEvent>,
) {
    let client = match state.telegram_client() {
        Ok(client) => client.clone(),
        Err(err) => {
            log::warn!("Telegram 队列投递不可用: {err:#}");
            return;
        }
    };
    let sender = telegram_outbox::BotSender {
        client,
        config: state.config.telegram.clone(),
    };
    telegram_queue_delivery_with(state, chat_id, rx, &sender).await
}

pub(crate) async fn telegram_queue_delivery_owned(
    state: Arc<AppState>,
    chat_id: i64,
    rx: tokio::sync::broadcast::Receiver<TurnEvent>,
    sender: Option<Arc<dyn telegram_outbox::TelegramSender>>,
) {
    match sender {
        Some(sender) => telegram_queue_delivery_with(state, chat_id, rx, &*sender).await,
        None => telegram_queue_delivery(state, chat_id, rx).await,
    }
}

pub(crate) async fn telegram_queue_delivery_with(
    state: Arc<AppState>,
    chat_id: i64,
    mut rx: tokio::sync::broadcast::Receiver<TurnEvent>,
    sender: &dyn telegram_outbox::TelegramSender,
) {
    let mut text = String::new();
    loop {
        let event = match rx.recv().await {
            Ok(event) => event,
            Err(RecvError::Lagged(missed)) => {
                log::warn!("Telegram 队列投递落后，丢弃 {missed} 条增量");
                continue;
            }
            Err(RecvError::Closed) => return,
        };
        match event {
            TurnEvent::Text { text: delta, .. } => text.push_str(&delta),
            TurnEvent::Completed { .. } => {
                let answer = if text.trim().is_empty() {
                    "完成".to_string()
                } else {
                    text.trim().to_string()
                };
                if let Err(err) =
                    telegram_outbox::enqueue_and_send_with(&state, chat_id, &answer, sender).await
                {
                    log::warn!("Telegram 队列最终答案投递失败: {err:#}");
                }
                return;
            }
            TurnEvent::Interrupted { reason, .. } => {
                let answer = if text.trim().is_empty() {
                    format!("[已中断: {reason}]")
                } else {
                    format!("{}\n\n[已中断: {reason}]", text.trim())
                };
                if let Err(err) =
                    telegram_outbox::enqueue_and_send_with(&state, chat_id, &answer, sender).await
                {
                    log::warn!("Telegram 队列中断状态投递失败: {err:#}");
                }
                return;
            }
            TurnEvent::Failed { error, .. } => {
                let answer = format!("失败: {error}");
                if let Err(err) =
                    telegram_outbox::enqueue_and_send_with(&state, chat_id, &answer, sender).await
                {
                    log::warn!("Telegram 队列失败状态投递失败: {err:#}");
                }
                return;
            }
            _ => {}
        }
    }
}

async fn deliver_notice_events(
    state: Arc<AppState>,
    origin: Option<String>,
    fallback: String,
    mut rx: tokio::sync::broadcast::Receiver<TurnEvent>,
) {
    let Some(chat_id) = origin
        .as_deref()
        .and_then(|origin| origin.strip_prefix("telegram:"))
        .and_then(|chat| chat.parse::<i64>().ok())
    else {
        while let Ok(_) | Err(RecvError::Lagged(_)) = rx.recv().await {}
        log::info!("后台进程通知（无 Telegram 投递）: {fallback}");
        return;
    };

    let mut text = String::new();
    loop {
        let event = match rx.recv().await {
            Ok(event) => event,
            Err(RecvError::Lagged(missed)) => {
                log::warn!("通知事件流落后，丢弃 {missed} 条增量");
                continue;
            }
            Err(RecvError::Closed) => break,
        };
        match event {
            TurnEvent::Text { text: delta, .. } => text.push_str(&delta),
            TurnEvent::Completed { .. } => {
                let answer = if text.trim().is_empty() {
                    fallback.as_str()
                } else {
                    text.trim()
                };
                deliver_notice(&state, chat_id, answer).await;
                return;
            }
            TurnEvent::Failed { error, .. } => {
                let message = format!("{fallback}\n\n[后台通知回合失败] {error}");
                deliver_notice(&state, chat_id, &message).await;
                return;
            }
            TurnEvent::Interrupted { .. } => {
                let message = format!("{fallback}\n\n[后台通知回合被中断]");
                deliver_notice(&state, chat_id, &message).await;
                return;
            }
            _ => {}
        }
    }
    deliver_notice(&state, chat_id, &fallback).await;
}

/// Notices use the same ledger as final replies; a DB failure still tries one
/// direct send so a broken outbox cannot swallow the notification.
async fn deliver_notice(state: &AppState, chat_id: i64, text: &str) {
    if let Err(err) = crate::telegram_outbox::enqueue_and_send(state, chat_id, text).await {
        log::warn!("后台通知入队失败，直接发送: {err:#}");
        if let Err(err) = match state.telegram_client() {
            Ok(client) => {
                crate::telegram::send_text_with_id(client, &state.config.telegram, chat_id, text)
                    .await
            }
            Err(err) => Err(err),
        } {
            log::warn!("发送后台进程通知失败: {err:#}");
        }
    }
}

/// Review summaries are display-only: they use the outbox directly instead of
/// becoming a notice turn (which would spend another model call). CLI origins
/// have no display channel here, so their summary goes to the log.
pub(crate) async fn deliver_review_summary(state: &AppState, origin: Option<&str>, text: &str) {
    if let Some(chat_id) = origin
        .and_then(|origin| origin.strip_prefix("telegram:"))
        .and_then(|chat| chat.parse::<i64>().ok())
    {
        deliver_notice(state, chat_id, text).await;
    } else {
        log::info!("自审摘要（无投递通道）: {text}");
    }
}

fn send_result(tx: &UnboundedSender<WireMsg>, id: u64, result: Value) {
    let _ = tx.send(WireMsg::Response { id, result });
}

fn required_str<'a>(params: &'a Value, key: &str) -> Result<&'a str> {
    params
        .get(key)
        .and_then(Value::as_str)
        .with_context(|| format!("缺少参数 {key}"))
}

const MAX_MESSAGE_CHARS: usize = 4000;

fn message_payload(message: &MessageRow) -> Value {
    let (content, content_truncated) = truncate_chars(&message.content, MAX_MESSAGE_CHARS);
    let (tool_calls, tool_calls_truncated) = message
        .tool_calls
        .as_deref()
        .map(|calls| truncate_chars(calls, MAX_MESSAGE_CHARS))
        .map(|(calls, truncated)| (Some(calls), truncated))
        .unwrap_or((None, false));
    json!({
        "id": message.id,
        "role": message.role,
        "content": content,
        "tool_calls": tool_calls,
        "tool_call_id": message.tool_call_id,
        "name": message.name,
        "seq": message.seq,
        "created_at": message.created_at,
        "finish_reason": message.finish_reason,
        "tool_status": message.tool_status,
        "tool_duration_ms": message.tool_duration_ms,
        "has_attachments": message.attachments_json.is_some(),
        "truncated": content_truncated || tool_calls_truncated,
    })
}

fn truncate_chars(text: &str, max: usize) -> (String, bool) {
    if text.chars().count() <= max {
        return (text.to_string(), false);
    }
    (
        format!(
            "{}\n[truncated]",
            text.chars().take(max).collect::<String>()
        ),
        true,
    )
}

#[cfg(test)]
mod cancel_tests {
    use super::*;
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
        let (notice_tx, _notice_rx) = mpsc::unbounded_channel();
        let delivery = Arc::new(crate::cron::delivery::RecordingDelivery::default());
        let (cron, _trigger_rx) =
            CronService::new_with_delivery(paths, config, notice_tx, delivery)
                .await
                .unwrap();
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
            origin: None,
            cancel: CancellationToken::new(),
            processes: state.processes.clone(),
            file_sender: None,
            cron: state.cron.clone(),
            vision: None,
            pending_images: std::sync::Mutex::new(Vec::new()),
            memory_failures: std::sync::Mutex::new(0),
            activity: std::sync::Arc::new(std::sync::Mutex::new(std::time::Instant::now())),
            events: crate::turn::turn_events().0,
            clarify_timeout: std::time::Duration::from_secs(300),
            clarify_available: true,
        }
    }

    async fn test_app(api_port: u16) -> (Arc<AppState>, Arc<Session>) {
        test_app_with(api_port, TelegramConfig::default()).await
    }

    async fn test_app_with(
        api_port: u16,
        telegram: TelegramConfig,
    ) -> (Arc<AppState>, Arc<Session>) {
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
            sessions: SessionManager::new(
                store,
                workspace,
                dir.join("shell"),
                dir.join("attachments"),
            ),
            cron,
            config,
            paths,
            shutdown: CancellationToken::new(),
            processes: ProcessRegistry::default(),
            update: Arc::new(std::sync::Mutex::new(UpdateInfo::default())),
            instance_id: Uuid::new_v4().to_string(),
            providers: std::sync::Mutex::new(HashMap::new()),
            tool_payloads: std::sync::Mutex::new(HashMap::new()),
            telegram_client: std::sync::OnceLock::new(),
            telegram_albums: crate::telegram_album::Albums::default(),
            telegram_health: std::sync::Mutex::new(AdapterHealth::disabled()),
            ipc_token: None,
            handoff_requested: AtomicBool::new(false),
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
            sessions: SessionManager::new(
                store,
                workspace,
                dir.join("shell"),
                dir.join("attachments"),
            ),
            cron,
            config,
            paths: paths.clone(),
            shutdown: CancellationToken::new(),
            processes: ProcessRegistry::default(),
            update: Arc::new(std::sync::Mutex::new(UpdateInfo::default())),
            instance_id: Uuid::new_v4().to_string(),
            providers: std::sync::Mutex::new(HashMap::new()),
            tool_payloads: std::sync::Mutex::new(HashMap::new()),
            telegram_client: std::sync::OnceLock::new(),
            telegram_albums: crate::telegram_album::Albums::default(),
            telegram_health: std::sync::Mutex::new(AdapterHealth::disabled()),
            ipc_token: None,
            handoff_requested: AtomicBool::new(false),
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
            while let Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) =
                rx.recv().await
            {}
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
            sessions: SessionManager::new(
                store,
                workspace,
                dir.join("shell"),
                dir.join("attachments"),
            ),
            cron,
            config,
            paths: paths.clone(),
            shutdown: CancellationToken::new(),
            processes: ProcessRegistry::default(),
            update: Arc::new(std::sync::Mutex::new(UpdateInfo::default())),
            instance_id: Uuid::new_v4().to_string(),
            providers: std::sync::Mutex::new(HashMap::new()),
            tool_payloads: std::sync::Mutex::new(HashMap::new()),
            telegram_client: std::sync::OnceLock::new(),
            telegram_albums: crate::telegram_album::Albums::default(),
            telegram_health: std::sync::Mutex::new(AdapterHealth::disabled()),
            ipc_token: None,
            handoff_requested: AtomicBool::new(false),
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
        });
        start_notice_turn(state.clone(), session.clone()).await;

        // Generous: the full suite runs many timing-sensitive tests in parallel.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        let mut saw_notice = false;
        let mut saw_reply = false;
        while tokio::time::Instant::now() < deadline {
            let messages = session.messages_snapshot();
            saw_notice = messages
                .iter()
                .any(|message| message.role == "user" && message.content.contains("test notice"));
            saw_reply = messages.iter().any(|message| {
                message.role == "assistant" && message.content.contains("notice-reply")
            });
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
                Some("telegram:42".to_string()),
            )
            .await
            .unwrap();

        let notice = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .expect("后台进程应发出完成通知");
        assert_eq!(notice.session_id, session.id);
        assert_eq!(notice.origin.as_deref(), Some("telegram:42"));
        assert!(notice.text.contains(&info.id), "{}", notice.text);
        assert!(notice.text.contains("pish-notice"), "{}", notice.text);
        assert!(notice.text.contains("ok"), "{}", notice.text);
        assert!(notice.text.contains("bg-cwd"), "{}", notice.text);

        drop(store);
        drop(session);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn terminal_workdir_does_not_change_session_cwd() {
        let (state, session) = test_app(0).await;
        let runtime = crate::daemon::cancel_tests::test_runtime(&state, &session);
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
            let finished = registry.list().await.iter().any(|row| {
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
        let (tx, mut rx) = mpsc::unbounded_channel();
        super::dispatch(
            &state,
            1,
            "session.interrupt",
            json!({"session_id": session.id}),
            tx,
        )
        .await
        .unwrap();
        let WireMsg::Response { result, .. } = rx.recv().await.unwrap() else {
            panic!("expected response");
        };
        assert_eq!(result["interrupt"]["status"], "not_running", "{result}");
        assert_eq!(result["background_killed"], 1, "{result}");
        let polled = state.processes.poll(&info.id).await.unwrap();
        assert_eq!(polled.info.status, crate::process::ProcessStatus::Killed);
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
            while rx.recv().await.is_some() {}
        })
        .await;
        state.sessions.delete(&session.id).await.unwrap();
        let _ = std::fs::remove_dir_all(state.paths.home.clone());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn process_wait_honors_cancel() {
        let (state, session) = test_app(0).await;
        let info = start_sleep_process(&state, &session).await;
        let runtime = crate::daemon::cancel_tests::test_runtime(&state, &session);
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
        sent: std::sync::Mutex<Vec<(i64, String)>>,
    }

    impl telegram_outbox::TelegramSender for RecordingSender {
        fn send<'a>(
            &'a self,
            chat_id: i64,
            text: &'a str,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = anyhow::Result<Option<i32>>> + Send + 'a>,
        > {
            Box::pin(async move {
                self.sent.lock().unwrap().push((chat_id, text.to_string()));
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
                images_json: "[]",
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
            Some(sender.clone() as Arc<dyn telegram_outbox::TelegramSender>),
        )
        .await
        .unwrap();
        let mut sent = Vec::new();
        for _ in 0..200 {
            sent = sender.sent.lock().unwrap().clone();
            if !sent.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0], (42, "notice-reply".to_string()));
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
            let sender = sender.clone();
            tokio::spawn(async move {
                super::telegram_queue_delivery_with(state, 42, rx, &*sender).await;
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
        let sent = sender.sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 1, "only the final answer is sent: {sent:?}");
        assert_eq!(sent[0], (42, "part one part two".to_string()));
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
            let sender = sender.clone();
            tokio::spawn(async move {
                super::telegram_queue_delivery_with(state, 7, rx, &*sender).await;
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
        let sent = sender.sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].1.contains("partial"), "{sent:?}");
        assert!(sent[0].1.contains("已中断: user_stop"), "{sent:?}");
        state.sessions.delete(&session.id).await.unwrap();
        let _ = std::fs::remove_dir_all(state.paths.home.clone());
    }

    async fn next_response(rx: &mut UnboundedReceiver<WireMsg>) -> Value {
        loop {
            match rx.recv().await.expect("daemon message") {
                WireMsg::Response { result, .. } => return result,
                WireMsg::Event { .. } => continue,
                other => panic!("unexpected message: {other:?}"),
            }
        }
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
        let (tx, mut rx) = mpsc::unbounded_channel();
        super::dispatch(
            &state,
            1,
            "session.queue",
            json!({"session_id": session.id}),
            tx,
        )
        .await
        .unwrap();
        let listed = next_response(&mut rx).await;
        assert_eq!(listed["queued"], 2, "{listed}");
        assert_eq!(listed["items"].as_array().unwrap().len(), 2);

        let (tx, mut rx) = mpsc::unbounded_channel();
        super::dispatch(
            &state,
            2,
            "session.queue_cancel",
            json!({"session_id": session.id, "admission_id": admissions[0]}),
            tx,
        )
        .await
        .unwrap();
        let cancelled = next_response(&mut rx).await;
        assert_eq!(cancelled["cancelled"], true, "{cancelled}");
        assert_eq!(session.queued_len(), 1);

        let (tx, mut rx) = mpsc::unbounded_channel();
        super::dispatch(
            &state,
            3,
            "session.queue_clear",
            json!({"session_id": session.id}),
            tx,
        )
        .await
        .unwrap();
        let cleared = next_response(&mut rx).await;
        assert_eq!(cleared["cancelled"], 1, "{cleared}");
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
        let (tx, mut rx) = mpsc::unbounded_channel();
        super::dispatch(
            &state,
            1,
            "session.queue_cancel",
            json!({"session_id": session.id, "admission_id": outcome.admission_id}),
            tx,
        )
        .await
        .unwrap();
        let result = next_response(&mut rx).await;
        assert_eq!(result["cancelled"], false, "{result}");
        assert_eq!(result["reason"], "already_started", "{result}");
        assert_eq!(session.queued_len(), 1, "the prompt must be restored");
        drain_to_idle(&session).await;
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
        });
        start_notice_turn(state.clone(), session.clone()).await;
        let items = session.queue_snapshot();
        assert_eq!(items.len(), 2, "{items:?}");
        assert_eq!(items[0].kind, "notice");
        assert_eq!(items[1].kind, "user");
        drain_to_idle(&session).await;
        state.sessions.delete(&session.id).await.unwrap();
        let _ = std::fs::remove_dir_all(state.paths.home.clone());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn compact_does_not_block_other_requests() {
        let (state, session) = test_app(0).await;
        let started = std::time::Instant::now();
        let (tx, mut rx) = mpsc::unbounded_channel();
        super::dispatch(
            &state,
            1,
            "session.compact",
            json!({"session_id": session.id}),
            tx,
        )
        .await
        .unwrap();
        let compact = next_response(&mut rx).await;
        assert_eq!(compact["started"], true, "{compact}");
        assert!(
            compact["turn_id"]
                .as_str()
                .is_some_and(|turn_id| turn_id.starts_with("compact-")),
            "{compact}"
        );
        let (tx, mut rx) = mpsc::unbounded_channel();
        super::dispatch(&state, 2, "runtime.describe", json!({}), tx)
            .await
            .unwrap();
        let describe = next_response(&mut rx).await;
        assert!(describe.get("telegram_health").is_some(), "{describe}");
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
        let (tx, mut rx) = mpsc::unbounded_channel();
        super::dispatch(
            &state,
            7,
            "session.messages",
            json!({"session_id": session.id, "limit": 2}),
            tx,
        )
        .await
        .unwrap();
        let WireMsg::Response { id, result } = rx.recv().await.unwrap() else {
            panic!("expected response");
        };
        assert_eq!(id, 7);
        let messages = result["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2, "{result}");
        assert_eq!(messages[0]["content"], "message-3");
        assert_eq!(messages[1]["content"], "message-4");
        assert_eq!(result["total"], 5);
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
        super::dispatch(&state, 11, "runtime.describe", json!({}), tx)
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
        let (tx, mut rx) = mpsc::unbounded_channel();
        super::dispatch(
            &state,
            12,
            "session.usage",
            json!({"session_id": session.id}),
            tx,
        )
        .await
        .unwrap();
        let result = next_response(&mut rx).await;
        assert_eq!(result["session"]["model"], "m");
        assert_eq!(result["messages"], 1);
        assert_eq!(result["compressions"], 0);
        assert_eq!(result["context"]["window"], 128_000);
        assert!(
            result["context"]["used"]
                .as_u64()
                .is_some_and(|used| used > 0),
            "{result}"
        );
        assert_eq!(result["context"]["threshold"], 0.5);
        assert_eq!(result["context"]["keep_last"], 20);
        assert_eq!(result["model_priced"], false);
        assert_eq!(result["busy"], false);
        assert_eq!(result["queued"], 0);
        state.sessions.delete(&session.id).await.unwrap();
        let _ = std::fs::remove_dir_all(state.paths.home.clone());
    }

    #[tokio::test]
    async fn session_messages_truncates_large_content() {
        let (state, session) = test_app(0).await;
        session
            .push_message(
                state.sessions.store(),
                "user",
                &"x".repeat(MAX_MESSAGE_CHARS + 10),
            )
            .await
            .unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        super::dispatch(
            &state,
            8,
            "session.messages",
            json!({"session_id": session.id, "limit": 1}),
            tx,
        )
        .await
        .unwrap();
        let WireMsg::Response { result, .. } = rx.recv().await.unwrap() else {
            panic!("expected response");
        };
        let message = &result["messages"][0];
        assert_eq!(message["truncated"], true);
        assert!(
            message["content"]
                .as_str()
                .unwrap()
                .ends_with("[truncated]")
        );
    }

    #[tokio::test]
    async fn write_file_requires_read() {
        let (state, session) = test_app(0).await;
        let runtime = crate::daemon::cancel_tests::test_runtime(&state, &session);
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
        assert!(refused.contains("完整 read_file"), "{refused}");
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
        let runtime = crate::daemon::cancel_tests::test_runtime(&state, &session);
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
        let mut runtime = crate::daemon::cancel_tests::test_runtime(&state, &session);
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
        let runtime = crate::daemon::cancel_tests::test_runtime(&state, &session);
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
}

#[cfg(test)]
mod cron_tests {
    use super::*;
    use crate::config::CronConfig;
    use crate::cron::delivery::RecordingDelivery;
    use crate::cron::jobs::{self, NewJob};
    use crate::cron::scheduler;
    use crate::cron::service::{CronService, CronTrigger};
    use crate::tools::{self, ToolRuntime};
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

    /// AppState with a recording delivery so tests can assert what was sent.
    async fn test_state(
        dir: &std::path::Path,
        api_port: u16,
        cron: CronConfig,
        telegram: TelegramConfig,
    ) -> (
        Arc<AppState>,
        Arc<RecordingDelivery>,
        mpsc::UnboundedReceiver<CronTrigger>,
    ) {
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
        let (notice_tx, _notice_rx) = mpsc::unbounded_channel();
        let delivery = Arc::new(RecordingDelivery::default());
        let (service, trigger_rx) =
            CronService::new_with_delivery(&paths, &config, notice_tx, delivery.clone())
                .await
                .unwrap();
        let state = Arc::new(AppState {
            sessions: SessionManager::new(
                store,
                workspace,
                dir.join("shell"),
                dir.join("attachments"),
            ),
            cron: service,
            config,
            paths,
            shutdown: CancellationToken::new(),
            processes: ProcessRegistry::default(),
            update: Arc::new(std::sync::Mutex::new(UpdateInfo::default())),
            instance_id: Uuid::new_v4().to_string(),
            providers: std::sync::Mutex::new(HashMap::new()),
            tool_payloads: std::sync::Mutex::new(HashMap::new()),
            telegram_client: std::sync::OnceLock::new(),
            telegram_albums: crate::telegram_album::Albums::default(),
            telegram_health: std::sync::Mutex::new(AdapterHealth::disabled()),
            ipc_token: None,
            handoff_requested: AtomicBool::new(false),
        });
        (state, delivery, trigger_rx)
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
                    .write_all(
                        format!("data: {chunk}\n\ndata: {done}\n\ndata: [DONE]\n\n").as_bytes(),
                    )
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
    async fn cron_tick_runs_agent_job() {
        let dir = temp_dir("cron-agent");
        let (port, requests) = fake_reply_stream("cron-reply").await;
        let (state, _delivery, _trigger_rx) =
            test_state(&dir, port, CronConfig::default(), TelegramConfig::default()).await;
        let job = jobs::create_job(
            &state.cron.jobs,
            false,
            NewJob {
                schedule: "every 5m".to_string(),
                prompt: Some("say hi".to_string()),
                ..NewJob::default()
            },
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

        let stored = state.cron.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(stored.last_status.as_deref(), Some("ok"));
        assert_eq!(stored.failure_streak, 0);
        assert!(
            stored.next_run_at.is_some(),
            "recurring job stays scheduled"
        );

        let sessions = state.sessions.list(50, true).await.unwrap();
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
            messages.iter().any(
                |message| message.role == "assistant" && message.content.contains("cron-reply")
            ),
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
        let (state, delivery, _trigger_rx) =
            test_state(&dir, port, CronConfig::default(), telegram).await;

        let script = write_script(
            &dir,
            "watchdog",
            "#!/usr/bin/env bash\necho watchdog-ok\n",
            "Write-Output watchdog-ok\n",
        );
        let job = jobs::create_job(
            &state.cron.jobs,
            true,
            NewJob {
                schedule: "every 5m".to_string(),
                script: Some(script),
                no_agent: true,
                deliver: Some("telegram".to_string()),
                ..NewJob::default()
            },
        )
        .unwrap();
        force_due(&state, &job.id);
        assert_eq!(scheduler::tick(&state).await.unwrap(), 1);
        wait_idle(&state, &job.id).await;

        let messages = delivery.messages();
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert_eq!(messages[0].0, 42);
        assert!(messages[0].1.contains("watchdog-ok"), "{}", messages[0].1);
        assert!(
            messages[0].1.contains("Cronjob Response"),
            "{}",
            messages[0].1
        );
        let stored = state.cron.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(stored.last_status.as_deref(), Some("ok"));

        // Empty stdout stays silent: no agent, no delivery.
        let quiet = write_script(&dir, "quiet", "#!/usr/bin/env bash\nexit 0\n", "exit 0\n");
        let quiet_job = jobs::create_job(
            &state.cron.jobs,
            true,
            NewJob {
                schedule: "every 5m".to_string(),
                script: Some(quiet),
                no_agent: true,
                deliver: Some("telegram".to_string()),
                ..NewJob::default()
            },
        )
        .unwrap();
        force_due(&state, &quiet_job.id);
        assert_eq!(scheduler::tick(&state).await.unwrap(), 1);
        wait_idle(&state, &quiet_job.id).await;
        assert_eq!(delivery.messages().len(), 1, "quiet script must not send");
        let quiet_rows = state
            .cron
            .store
            .list_executions(Some(&quiet_job.id), 5)
            .await
            .unwrap();
        assert_eq!(quiet_rows[0].status, "completed");
        assert_eq!(quiet_rows[0].delivery_outcome.as_deref(), Some("skipped"));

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
        let (state, _delivery, _trigger_rx) =
            test_state(&dir, port, cron, TelegramConfig::default()).await;
        let first = jobs::create_job(
            &state.cron.jobs,
            false,
            NewJob {
                schedule: "every 5m".to_string(),
                prompt: Some("first".to_string()),
                ..NewJob::default()
            },
        )
        .unwrap();
        let second = jobs::create_job(
            &state.cron.jobs,
            false,
            NewJob {
                schedule: "every 5m".to_string(),
                prompt: Some("second".to_string()),
                ..NewJob::default()
            },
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
    async fn cron_monitor_unchanged_suppresses_second_run() {
        let dir = temp_dir("cron-monitor");
        let (port, requests) = fake_reply_stream("report body").await;
        let (state, _delivery, _trigger_rx) =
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
            false,
            NewJob {
                schedule: "every 5m".to_string(),
                prompt: Some("report".to_string()),
                monitor: Some(script),
                ..NewJob::default()
            },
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
        let sessions = state.sessions.list(50, true).await.unwrap();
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
    async fn cronjob_tool_create_list_pause_run_cancel() {
        let dir = temp_dir("cron-tool");
        let (state, _delivery, _trigger_rx) =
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
            origin: None,
            cancel: CancellationToken::new(),
            processes: state.processes.clone(),
            file_sender: None,
            cron: state.cron.clone(),
            vision: None,
            pending_images: std::sync::Mutex::new(Vec::new()),
            memory_failures: std::sync::Mutex::new(0),
            activity: std::sync::Arc::new(std::sync::Mutex::new(std::time::Instant::now())),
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
        state.cron.finish(&job_id);

        let cancelled = tools::execute(
            &runtime,
            "cronjob_manage",
            json!({"action": "cancel", "job_id": job_id}),
        )
        .await;
        let cancelled: Value = serde_json::from_str(&cancelled).unwrap();
        assert_eq!(cancelled["ok"], false, "{cancelled}");

        let removed = tools::execute(
            &runtime,
            "cronjob_manage",
            json!({"action": "remove", "job_id": job_id}),
        )
        .await;
        assert!(removed.contains("removed"), "{removed}");

        drop(session);
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// End-to-end through `tools::execute`: the dispatch name, the toolset
    /// registration and the on-disk layout all have to line up.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn skill_manage_tool_writes_the_library_and_reads_it_back() {
        let dir = temp_dir("skill-tool");
        let (state, _delivery, _trigger_rx) =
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
            origin: None,
            cancel: CancellationToken::new(),
            processes: state.processes.clone(),
            file_sender: None,
            cron: state.cron.clone(),
            vision: None,
            pending_images: std::sync::Mutex::new(Vec::new()),
            memory_failures: std::sync::Mutex::new(0),
            activity: std::sync::Arc::new(std::sync::Mutex::new(std::time::Instant::now())),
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
        let (state, _delivery, _trigger_rx) =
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
            Some(vec!["A".to_string(), "B".to_string()]),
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
        let (state, _delivery, _trigger_rx) =
            test_state(&dir, 0, CronConfig::default(), TelegramConfig::default()).await;
        let session = state
            .sessions
            .create("m", "system".to_string())
            .await
            .unwrap();
        let runtime = crate::daemon::cancel_tests::test_runtime(&state, &session);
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
        let (state, _delivery, _trigger_rx) =
            test_state(&dir, 0, CronConfig::default(), TelegramConfig::default()).await;
        let session = state
            .sessions
            .create("m", "system".to_string())
            .await
            .unwrap();
        let mut runtime = crate::daemon::cancel_tests::test_runtime(&state, &session);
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
        let (state, _delivery, _trigger_rx) =
            test_state(&dir, 0, CronConfig::default(), TelegramConfig::default()).await;
        let session = state
            .sessions
            .create("m", "system".to_string())
            .await
            .unwrap();
        let runtime = crate::daemon::cancel_tests::test_runtime(&state, &session);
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
        let (state, _delivery, _trigger_rx) =
            test_state(&dir, 0, CronConfig::default(), TelegramConfig::default()).await;
        let session = state
            .sessions
            .create("m", "system".to_string())
            .await
            .unwrap();
        let runtime = crate::daemon::cancel_tests::test_runtime(&state, &session);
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
        let (state, _delivery, _trigger_rx) =
            test_state(&dir, 0, CronConfig::default(), TelegramConfig::default()).await;
        let session = state
            .sessions
            .create("m", "system".to_string())
            .await
            .unwrap();
        let mut runtime = crate::daemon::cancel_tests::test_runtime(&state, &session);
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
        let (state, _delivery, _trigger_rx) =
            test_state(&dir, 0, CronConfig::default(), TelegramConfig::default()).await;
        let session = state
            .sessions
            .create("m", "system".to_string())
            .await
            .unwrap();
        let runtime = crate::daemon::cancel_tests::test_runtime(&state, &session);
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
        // The first question settles before the next is asked.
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
}
