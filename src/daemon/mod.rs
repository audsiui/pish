mod dispatch;
mod notices;
mod queue;
mod turn;

#[cfg(test)]
mod tests;

pub(crate) use dispatch::dispatch;
#[cfg(windows)]
pub(crate) use dispatch::send_result;
#[cfg(test)]
pub(crate) use notices::start_notice_turn;
pub(crate) use notices::{
    deliver_pending_notices, deliver_review_summary, notice_consumer, telegram_queue_delivery_owned,
};
pub(crate) use queue::{
    restore_queued_admissions, spawn_run_queue, start_next_queued, submit_turn,
    submit_turn_with_delivery,
};
pub(crate) use turn::{panic_message, run_turn_once};

#[cfg(test)]
pub(crate) use queue::run_queue;
#[cfg(test)]
pub(crate) use turn::finish_turn_panic;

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

/// How long session deletion waits for stopping subagents before refusing.
/// Production waits 5s; tests use a shorter bound so the refusal path does
/// not add five idle seconds to every suite run.
#[cfg(not(test))]
const SUBAGENT_STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
#[cfg(test)]
const SUBAGENT_STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

use crate::config::Config;
#[cfg(test)]
use crate::config::TelegramConfig;
use crate::cron::service::CronService;
use crate::ipc::socket_name;
use crate::paths::PishPaths;
use crate::process::ProcessRegistry;
use crate::prompt::build_system_prompt;
use crate::protocol::WireMsg;
use crate::provider::Provider;
use crate::session::{
    DeliveryMode, PromptKind, QueuePlacement, QueuedPrompt, Session, SessionManager, SessionNotice,
    StartOutcome, SteerItem,
};
use crate::store::{AdmissionRow, AdmissionStatus, Store, SubmitAdmission};
use crate::telegram::outbox;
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
    pub(crate) memory_bank: crate::memory_bank::MemoryBank,
    pub(crate) sessions: SessionManager,
    pub(crate) cron: Arc<CronService>,
    pub(crate) shutdown: CancellationToken,
    pub(crate) processes: ProcessRegistry,
    /// Live background subagents plus their concurrency gate.
    pub(crate) subagents: crate::subagent::registry::SubagentRegistry,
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
    pub(crate) telegram_albums: crate::telegram::album::Albums,
    /// WebUI per-conversation stream state and replay buffers.
    pub(crate) webui: Arc<crate::webui::WebuiHub>,
    #[cfg_attr(unix, allow(dead_code))]
    pub(crate) ipc_token: Option<String>,
    pub(crate) handoff_requested: AtomicBool,
    /// Background AI title naming; tests disable it so fake model servers only
    /// see the expected conversation requests.
    pub(crate) auto_title: bool,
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
        *self.telegram_health.lock().expect("lock poisoned") = AdapterHealth::new(state, error);
    }

    pub(crate) fn telegram_health(&self) -> AdapterHealth {
        self.telegram_health.lock().expect("lock poisoned").clone()
    }

    /// Remove a cron job together with all of its derived state: run sessions
    /// and their messages/attachments, execution ledger, incidents, notepad,
    /// notifications, and generated output files.
    pub(crate) async fn delete_cron_job(&self, job_id: &str) -> Result<()> {
        // Block new dispatches first; a tick or manual trigger that already
        // passed its own check will lose `begin()` and clean up its execution.
        self.cron.mark_deleting(job_id);
        let result = async {
            if self.cron.is_running(job_id)
                && !self
                    .cron
                    .cancel_and_wait(job_id, std::time::Duration::from_secs(5))
                    .await
            {
                bail!("cron 任务仍在运行，请稍后再删除: {job_id}");
            }
            crate::cron::jobs::remove_job(&self.cron.jobs, job_id)?;

            if let Err(err) = self.cron.store.delete_job_ledger(job_id).await {
                log::warn!("删除 cron 运行台账失败（{job_id}）: {err:#}");
            }
            if let Err(err) = self.cron.store.delete_notepad(job_id).await {
                log::warn!("删除 cron notepad 失败（{job_id}）: {err:#}");
            }
            if let Err(err) = self
                .sessions
                .store()
                .delete_notifications_for_job(job_id)
                .await
            {
                log::warn!("删除 cron 通知失败（{job_id}）: {err:#}");
            }
            match self.sessions.store().cron_session_ids_for_job(job_id).await {
                Ok(session_ids) => {
                    for session_id in session_ids {
                        if let Err(err) = self.delete_session(&session_id).await {
                            log::warn!("删除 cron 会话 {session_id} 失败: {err:#}");
                        }
                    }
                }
                Err(err) => log::warn!("查询 cron 会话失败（{job_id}）: {err:#}"),
            }
            let output_dir = crate::cron::runner::output_root(&self.paths).join(job_id);
            if let Err(err) = std::fs::remove_dir_all(&output_dir)
                && err.kind() != std::io::ErrorKind::NotFound
            {
                log::warn!(
                    "删除 cron 输出目录失败（{}）: {err:#}",
                    output_dir.display()
                );
            }
            Ok(())
        }
        .await;
        self.cron.unmark_deleting(job_id);
        result
    }

    /// Delete one session, stopping its background subagents first. The registry
    /// owns the cancel tokens and child processes, so every frontend must delete
    /// through here: removing the rows underneath a running child loses its work
    /// and leaves a process nobody can stop.
    pub(crate) async fn delete_session(&self, session_id: &str) -> Result<()> {
        log::info!("请求删除会话: 会话={session_id}");
        // Refuse before cancelling anything when the session has its own turn
        // running: the delete would fail anyway, and the children would have
        // been killed for nothing.
        let deleting_session = match self.sessions.get(session_id).await {
            Ok(session) => {
                if session.is_busy() {
                    bail!("会话正忙，请先停止当前回合或等待压缩结束");
                }
                if !session.begin_deleting() {
                    bail!("会话正在删除或正忙，请稍后再试");
                }
                Some(session)
            }
            Err(_) => None,
        };
        let result = async {
            self.subagents.cancel_session(session_id).await;
            if !self
                .subagents
                .wait_empty(session_id, SUBAGENT_STOP_WAIT)
                .await
            {
                bail!("子代理仍在停止中，请稍后再删除会话");
            }
            // Commit the row deletion first. If it fails, the session is still
            // usable and its background processes must not be collateral damage.
            let child_ids = self.sessions.delete(session_id).await?;
            self.webui.publish_removed(session_id.to_string()).await;
            for child_id in &child_ids {
                self.webui.publish_removed(child_id.clone()).await;
            }
            for id in std::iter::once(session_id).chain(child_ids.iter().map(String::as_str)) {
                if let Err(err) = self
                    .sessions
                    .store()
                    .clear_notification_session_refs(id)
                    .await
                {
                    log::warn!("清理会话 {id} 的通知引用失败: {err:#}");
                }
                if let Err(err) = self.cron.store.clear_execution_session(id).await {
                    log::warn!("清理会话 {id} 的 cron 执行引用失败: {err:#}");
                }
            }
            self.processes.kill_session(session_id).await;
            for child_id in &child_ids {
                self.processes.kill_session(child_id).await;
            }
            // The manager removed the directories before the processes were killed;
            // retry now that their script files can be released.
            self.sessions.cleanup_deleted_dirs(session_id, &child_ids);
            Ok(())
        }
        .await;
        if result.is_err()
            && let Some(session) = deleting_session.as_ref()
        {
            session.cancel_deleting();
        }
        result
    }

    /// Delete cron sessions beyond the retention window through the same
    /// tree-aware delete every other frontend uses, so a trimmed parent never
    /// leaves its child rows, directories or background processes behind.
    pub(crate) async fn prune_cron_sessions(&self, keep: usize) -> Result<usize> {
        if keep == 0 {
            return Ok(0);
        }
        let _guard = self.sessions.cron_prune_lock().lock().await;
        let ids = self
            .sessions
            .store()
            .cron_session_ids_beyond(keep as i64)
            .await?;
        let mut removed = 0;
        for id in ids {
            // Migration 0017 also marked user sessions whose title starts with
            // `cron: ` as cron. Such a session has no cron metadata, so only a
            // row with `cron_job_id` is provably safe to auto-delete. Older
            // real cron rows without metadata are kept rather than risk
            // deleting user data.
            match self.sessions.store().get_session(&id).await {
                Ok(Some(row)) if row.cron_job_id.is_some() => {}
                Ok(Some(_)) => {
                    log::debug!("跳过无 cron 元数据的会话 {id}（不自动清理）");
                    continue;
                }
                Ok(None) => continue,
                Err(err) => {
                    log::warn!("读取 cron 会话 {id} 失败: {err:#}");
                    continue;
                }
            }
            if self.sessions.cached_session_in_use(&id) {
                log::debug!("跳过仍在使用的缓存 cron 会话 {id}");
                continue;
            }
            if let Err(err) = self.delete_session(&id).await {
                log::warn!("删除过期 cron 会话失败 {id}: {err:#}");
                continue;
            }
            removed += 1;
        }
        if removed > 0 {
            log::info!("清理 {removed} 个超出保留窗口的 cron 会话");
        }
        Ok(removed)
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
    if let Some(payload) = state.tool_payloads.lock().expect("lock poisoned").get(&key) {
        return payload.clone();
    }
    #[cfg(test)]
    crate::perf::bump_tool_payload_build();
    let definitions = crate::tools::definitions_for(toolsets, excluded).unwrap_or_else(|err| {
        log::warn!("工具集解析失败，回退到全部工具: {err}");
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
    state
        .tool_payloads
        .lock()
        .expect("lock poisoned")
        .insert(key, payload.clone());
    payload
}

pub(crate) fn provider_for(state: &AppState, model: &str) -> Arc<Provider> {
    let mut providers = state.providers.lock().expect("lock poisoned");
    providers
        .entry(model.to_string())
        .or_insert_with(|| Arc::new(Provider::new(&state.config, model)))
        .clone()
}

/// Rebuild and persist the system prompt from the current files, skills,
/// memory and model. The next turn reads the new prompt without resetting the
/// transcript, so the prefix cache is broken once, not every turn.
pub(crate) async fn refresh_system_prompt(state: &AppState, session: &Arc<Session>) -> Result<()> {
    let prompt = if session.is_subagent() {
        crate::prompt::build_subagent_system_prompt(
            &state.paths,
            &session.workspace(),
            &session.model(),
            session.toolsets().as_deref(),
        )
    } else {
        build_system_prompt(
            &state.paths,
            &state.config,
            &session.workspace(),
            &session.model(),
            session.toolsets().as_deref(),
            Some(&session.info().created_at),
        )
    };
    let store = state.sessions.store();
    session.set_system_prompt(store, &prompt).await?;
    session.clear_usage_anchor(store).await?;
    Ok(())
}

/// State needed to undo a recovery resolution if the resend fails.
#[derive(Debug, Default)]
pub(crate) struct RecoveryResume {
    pub resolved: usize,
    pub was_paused: bool,
    pub unknown_ids: Vec<String>,
    pub interrupted_at: Option<String>,
}

/// Clear a recovery pause right before retrying the interrupted turn: the
/// unknown admission becomes `interrupted`, `interrupted_at` is cleared and
/// the queue resumes. Callers validate the target and rewind first so invalid
/// retries leave the pause intact.
pub(crate) async fn resolve_recovery_pause(
    state: &AppState,
    session: &Session,
) -> Result<RecoveryResume> {
    if !session.is_queue_paused() {
        return Ok(RecoveryResume::default());
    }
    let unknown_ids = state
        .sessions
        .store()
        .unknown_admission_ids(&session.id)
        .await?;
    let interrupted_at = session.info().interrupted_at.clone();
    let resolved = state.sessions.resolve_unknown(&session.id).await?;
    log::info!(
        "重试前解除恢复暂停: 会话={} 未知回合={resolved}",
        session.id
    );
    Ok(RecoveryResume {
        resolved,
        was_paused: true,
        unknown_ids,
        interrupted_at,
    })
}

/// Put the pause/unknown state back when the retried prompt could not be
/// submitted, after the caller restored the archived messages.
pub(crate) async fn rollback_recovery_pause(
    state: &AppState,
    session: &Session,
    resume: &RecoveryResume,
) -> Result<()> {
    if !resume.was_paused {
        return Ok(());
    }
    state
        .sessions
        .store()
        .restore_recovery_pause(
            &session.id,
            &resume.unknown_ids,
            resume.interrupted_at.as_deref(),
        )
        .await?;
    session.restore_recovery_paused(resume.interrupted_at.clone());
    log::warn!(
        "重试提交失败，已恢复恢复暂停: 会话={} 重新打开未知回合={}",
        session.id,
        resume.unknown_ids.len()
    );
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
    log::info!(
        "daemon 启动: 版本={} pid={} 主目录={} 配置={} 工作区={} 模型={} telegram={} webui={} 定时任务并发={:?}",
        env!("CARGO_PKG_VERSION"),
        std::process::id(),
        paths.home.display(),
        paths.config.display(),
        config.workspace.display(),
        config.model,
        config.telegram.enabled(),
        config.webui.enabled(),
        config.cron.max_parallel_jobs,
    );
    if !recovery.paused_sessions.is_empty() {
        log::warn!(
            "已将 {} 个会话标记为待恢复（上一回合未完成，可重试上一轮或丢弃未知回合）: sessions={}",
            recovery.paused_sessions.len(),
            recovery.paused_sessions.join(","),
        );
    }
    if !recovery.queued.is_empty() {
        log::info!(
            "恢复 {} 个排队的回合: sessions={}",
            recovery.queued.len(),
            recovery
                .queued
                .iter()
                .map(|row| row.session_id.as_str())
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    let (notice_tx, notice_rx) = mpsc::unbounded_channel::<SessionNotice>();
    let processes = ProcessRegistry::with_notice_sender(notice_tx.clone());
    let subagents = crate::subagent::registry::SubagentRegistry::new(
        config.delegation.max_concurrent_children,
        Some(notice_tx.clone()),
    )
    .with_processes(processes.clone());
    crate::cron::legacy::remove_os_tick_tasks(&paths);
    // One Telegram client for the whole process: cron delivery, the outbox
    // worker, and the adapter all share its connection pool.
    let telegram_client = if config.telegram.enabled() {
        Some(crate::telegram::TelegramClient::new(&config.telegram)?)
    } else {
        None
    };
    let (cron, trigger_rx) = CronService::new(&paths, &config).await?;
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
        memory_bank: crate::memory_bank::MemoryBank::new(&paths),
        shutdown: CancellationToken::new(),
        processes,
        subagents,
        update: Arc::new(std::sync::Mutex::new(update::load_info(&paths))),
        instance_id: Uuid::new_v4().to_string(),
        providers: std::sync::Mutex::new(HashMap::new()),
        tool_payloads: std::sync::Mutex::new(HashMap::new()),
        telegram_client: std::sync::OnceLock::new(),
        telegram_albums: crate::telegram::album::Albums::default(),
        webui: Arc::new(crate::webui::WebuiHub::new()),
        telegram_health,
        ipc_token,
        handoff_requested: AtomicBool::new(false),
        auto_title: true,
    });
    if let Some(client) = telegram_client {
        let _ = state.telegram_client.set(client);
    }
    if let Err(err) = state.memory_bank.prepare().await {
        log::warn!("初始化记忆库失败: {err:#}");
    }
    let embed_state = state.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(30));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = embed_state.shutdown.cancelled() => break,
                _ = ticker.tick() => {
                    let settings = &embed_state.config.memory.embedding;
                    if settings.enabled()
                        && let Err(err) = embed_state.memory_bank.embed_pending(settings).await
                    {
                        log::warn!("记忆库 embedding 失败: {err:#}");
                    }
                }
            }
        }
    });
    start_update_check(state.clone());
    tokio::spawn(notice_consumer(state.clone(), notice_rx));
    // Re-deliver subagent results that were never handed to the parent before
    // the last shutdown; the consumer must be running first.
    crate::subagent::recovery::recover(state.clone()).await;
    restore_queued_admissions(state.clone(), recovery.queued).await?;
    // Trim cron sessions left behind by a previous process before the
    // scheduler starts issuing new runs.
    if let Err(err) = state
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
    log::info!("daemon 监听中: {}", paths.home.display());

    if state.config.telegram.enabled() {
        if let Err(err) = crate::telegram::outbox::recover_on_start(&state).await {
            log::warn!("Telegram outbox 恢复失败: {err:#}");
        }
        tokio::spawn(crate::telegram::outbox::run_worker(state.clone()));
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
                    log::error!("Telegram 适配器停止: {err:#}");
                    telegram_state.set_telegram_health("error", Some(format!("{err:#}")));
                }
            }
        });
    }

    if state.config.webui.enabled() {
        let webui_state = state.clone();
        tokio::spawn(async move {
            if let Err(err) = crate::webui::serve(webui_state).await {
                log::error!("WebUI 服务停止: {err:#}");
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
                                log::warn!("客户端连接结束: {err:#}");
                            }
                        });
                    }
                    Err(err) => log::warn!("接受连接失败: {err}"),
                }
            }
        }
    }

    let busy_sessions = state.sessions.busy_sessions();
    log::info!(
        "daemon 已停止: 交接请求={} 定时任务运行中={} 忙碌会话={}",
        state.handoff_requested.load(Ordering::SeqCst),
        state.cron.running_ids().len(),
        busy_sessions.len(),
    );
    // Interrupt running turns and give them a bounded window to write their
    // terminal state, rather than exiting mid-turn and leaving the next start
    // to report them as unknown.
    for id in &busy_sessions {
        if let Some(session) = state.sessions.peek_cached(id) {
            let _ = session.interrupt(None);
        }
    }
    if !busy_sessions.is_empty() {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if state.sessions.busy_sessions().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let remaining = state.sessions.busy_sessions().len();
        if remaining > 0 {
            log::warn!("daemon 退出等待超时，仍有 {remaining} 个会话未收尾");
        }
    }
    // Ask every live child to stop. Anything that cannot finish is marked
    // `unknown` by the next startup's recovery, not re-run.
    state.subagents.cancel_all().await;
    // Every background process is a child of this daemon; none may survive it.
    state.processes.kill_all().await;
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
    // SAFETY: `geteuid` has no preconditions and only reads the calling
    // process's effective user id.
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
    // SAFETY: `geteuid` has no preconditions and only reads the calling
    // process's effective user id.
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
        const NORMAL_DELAY: std::time::Duration = std::time::Duration::from_secs(3600);
        const FAILURE_DELAY: std::time::Duration = std::time::Duration::from_secs(300);
        loop {
            let mut delay = NORMAL_DELAY;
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
                        *state.update.lock().expect("lock poisoned") = info;
                    }
                    Ok(Err(err)) => {
                        log::warn!("检查更新失败: {err:#}");
                        delay = FAILURE_DELAY;
                    }
                    Err(err) => {
                        log::warn!("检查更新任务失败: {err}");
                        delay = FAILURE_DELAY;
                    }
                }
            }
            tokio::time::sleep(delay).await;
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
