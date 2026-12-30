use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::attachments::StoredFile;
use crate::channel::{ChannelKind, ChannelRoute};
use crate::daemon::{self, AppState};
use crate::session::{
    DeliveryMode, InterruptOutcome, PromptKind, QueuePlacement, Session, retryable_text,
};
use crate::store::{MessageRow, SearchOptions, SearchSort};
use crate::turn::{ImageData, TurnInput};
use crate::webui::protocol::{
    BackgroundProcessInfo, ConnectParams, ConversationClarifyAnswerParams,
    ConversationCompactResult, ConversationDiscardResult, ConversationEvent, ConversationGetResult,
    ConversationHistoryParams, ConversationHistoryResult, ConversationIdParams,
    ConversationInterruptResult, ConversationModelSetParams, ConversationModelSetResult,
    ConversationReasoningSetParams, ConversationReasoningSetResult, ConversationRetryParams,
    ConversationRewindParams, ConversationRewindResult, ConversationSendParams,
    ConversationSendResult, ConversationSubscribeParams, ConversationSubscribeResult,
    ConversationsCreateResult, ConversationsListParams, ConversationsListResult,
    ConversationsRenameParams, ConversationsRenameResult, ConversationsSearchParams,
    ConversationsSearchResult, CronJobActionParams, CronListResult, CronRunDetailResult,
    CronRunGetParams, CronRunsListParams, CronRunsListResult, GatewayError, GatewayFeatures,
    GatewayPolicy, HelloAuth, HelloOk, HelloOkType, HelloSnapshot, MemoryEntryDeleteParams,
    MemoryEntryGetParams, MemoryEntrySaveParams, MemorySaveParams, ModelsListResult,
    NotificationMarkReadParams, NotificationsListParams, NotificationsListResult, OkResult,
    PROTOCOL_VERSION, PresetActivateParams, PresetDeleteParams, PresetGetParams, PresetSaveParams,
    ProcessActionParams, ProcessEntryResult, ProcessLogParams, ProcessLogResult,
    ProcessWriteParams, ProcessesListParams, ProcessesListResult, QueueRemoveParams, ResponseFrame,
    ResponseFrameType, RuntimeActionParams, RuntimeLogsParams, RuntimeRestartResult,
    RuntimeUpdateCheckResult, RuntimeUpdateResult, SearchHit, SendDelivery, ServerInfo,
    SettingsUpdateParams, SkillCreateParams, SkillDeleteParams, SkillFileParams, SkillGetParams,
    SkillSaveParams, SkillsListResult, SteerRemoveParams, SubagentDetailResult, SubagentGetParams,
    SubagentsListParams, SubagentsListResult,
};
use crate::webui::view;

mod bridge;
mod ws;
pub(crate) use bridge::{spawn_compaction_bridge, spawn_turn_bridge};
pub(crate) use ws::handle_socket;
#[cfg(test)]
use ws::{compressed_payload, outbound_message, resync_required_frame};

pub(crate) const MAX_PAYLOAD_BYTES: u64 = 8 * 1024 * 1024;
const MAX_USER_MESSAGE_BYTES: usize = 512 * 1024;
const MAX_CLARIFY_VALUES: usize = 32;
const MAX_CLARIFY_VALUE_BYTES: usize = 16 * 1024;
const TICK_INTERVAL_MS: u64 = 15_000;
/// A slow or half-open consumer must not block the connection loop forever.
const OUTBOUND_SEND_TIMEOUT: Duration = Duration::from_secs(5);
/// Bound the number of async requests one connection may run at once.
const MAX_INFLIGHT_ASYNC: usize = 16;
/// Outbound frames below this serialized JSON size stay plain text.
const WS_GZIP_THRESHOLD_BYTES: usize = 16 * 1024;
/// Methods that may touch the network or blocking work. Running them on the
/// connection loop would freeze event delivery and every other request on this
/// socket for up to their timeout, so they run in their own task and their
/// response is sent when it completes.
const ASYNC_METHODS: &[&str] = &[
    "models.list",
    "runtime.status",
    "runtime.logs",
    "runtime.restart",
    "runtime.update",
    "runtime.update.check",
    "settings.get",
    "settings.update",
    "settings.prune",
    "memory.get",
    "memory.save",
    "memory.entry.get",
    "memory.entry.save",
    "memory.entry.delete",
    "presets.list",
    "preset.get",
    "preset.save",
    "preset.delete",
    "preset.activate",
    "conversations.search",
    "conversation.retry",
    "skills.catalog",
    "skills.get",
    "skills.file",
    "skills.save",
    "skills.create",
    "skills.delete",
];

const METHODS: &[&str] = &[
    "ping",
    "conversations.list",
    "conversations.create",
    "conversations.delete",
    "conversations.rename",
    "conversation.get",
    "conversation.subscribe",
    "conversation.unsubscribe",
    "conversation.send",
    "conversation.rewind",
    "conversation.retry",
    "conversation.interrupt",
    "conversation.clarify.answer",
    "conversation.model.set",
    "conversation.reasoning.set",
    "conversation.compact",
    "queue.remove",
    "queue.clear",
    "steer.remove",
    "skills.list",
    "skills.catalog",
    "skills.get",
    "skills.file",
    "skills.save",
    "skills.create",
    "skills.delete",
    "models.list",
    "conversation.discard",
    "conversation.history",
    "conversations.search",
    "cron.list",
    "cron.run",
    "cron.cancel",
    "cron.pause",
    "cron.resume",
    "cron.remove",
    "cron.runs.list",
    "cron.run.get",
    "subagents.list",
    "subagent.get",
    "processes.list",
    "processes.log",
    "processes.kill",
    "processes.write",
    "processes.close",
    "notifications.list",
    "notifications.mark_read",
    "notifications.mark_all_read",
    "settings.get",
    "settings.update",
    "settings.prune",
    "memory.get",
    "memory.save",
    "memory.entry.get",
    "memory.entry.save",
    "memory.entry.delete",
    "presets.list",
    "preset.get",
    "preset.save",
    "preset.delete",
    "preset.activate",
    "runtime.status",
    "runtime.logs",
    "runtime.restart",
    "runtime.update",
    "runtime.update.check",
];

const EVENTS: &[&str] = &[
    "tick",
    "resync_required",
    "conversation.event",
    "conversation.upsert",
    "conversation.removed",
    "notification.created",
];

#[derive(Default)]
pub(crate) struct ConnState {
    /// conversation id -> highest event seq already delivered.
    subscriptions: HashMap<String, u64>,
    /// Client declared it understands delta-only `conversation.subscribe` replies.
    delta_subscribe: bool,
}

fn connect_supports_cap(params: &Value, capability: &str) -> bool {
    params
        .get("caps")
        .and_then(Value::as_array)
        .is_some_and(|caps| caps.iter().any(|cap| cap.as_str() == Some(capability)))
}

fn response_frame(id: String, result: Result<Value, GatewayError>) -> ResponseFrame {
    match result {
        Ok(payload) => ResponseFrame {
            kind: ResponseFrameType::Res,
            id,
            ok: true,
            payload: Some(payload),
            error: None,
        },
        Err(error) => ResponseFrame {
            kind: ResponseFrameType::Res,
            id,
            ok: false,
            payload: None,
            error: Some(error),
        },
    }
}

fn gateway_error(code: &str, message: impl Into<String>) -> GatewayError {
    GatewayError {
        code: code.to_string(),
        message: message.into(),
        details: None,
        retryable: None,
    }
}

fn internal_error(err: impl std::fmt::Display) -> GatewayError {
    GatewayError {
        code: "internal".to_string(),
        message: err.to_string(),
        details: None,
        retryable: Some(true),
    }
}

fn not_found(id: &str) -> GatewayError {
    GatewayError {
        code: "not_found".to_string(),
        message: format!("会话不存在: {id}"),
        details: None,
        retryable: None,
    }
}

fn parse_params<T: DeserializeOwned>(params: Value) -> Result<T, GatewayError> {
    serde_json::from_value(params).map_err(|err| GatewayError {
        code: "invalid_params".to_string(),
        message: err.to_string(),
        details: None,
        retryable: None,
    })
}

fn to_json<T: Serialize>(value: T) -> Result<Value, GatewayError> {
    serde_json::to_value(value).map_err(internal_error)
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

pub(super) fn now_iso() -> String {
    chrono::Local::now().to_rfc3339()
}

pub(super) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

async fn require_conversation(state: &AppState, id: &str) -> Result<Arc<Session>, GatewayError> {
    let session = state.sessions.resume(id).await.map_err(|_| not_found(id))?;
    let info = session.info();
    if !crate::channel::is_webui_conversation(&info.channel, &info.kind) {
        return Err(not_found(id));
    }
    Ok(session)
}

async fn handle_connect(state: &AppState, params: Value) -> Result<Value, GatewayError> {
    let params: ConnectParams = parse_params(params)?;
    if params.min_protocol > PROTOCOL_VERSION || params.max_protocol < PROTOCOL_VERSION {
        return Err(GatewayError {
            code: "protocol_unsupported".to_string(),
            message: format!(
                "不支持的协议版本范围 {}..={}，服务端为 {}",
                params.min_protocol, params.max_protocol, PROTOCOL_VERSION
            ),
            details: Some(json!({ "protocol": PROTOCOL_VERSION })),
            retryable: None,
        });
    }
    let (conversations, _) = view::list_conversations_page(state, 30, 0)
        .await
        .map_err(internal_error)?;
    let skills = view::skills_list(state);
    let hello = HelloOk {
        kind: HelloOkType::HelloOk,
        protocol: PROTOCOL_VERSION,
        server: ServerInfo {
            version: env!("CARGO_PKG_VERSION").to_string(),
            conn_id: Uuid::new_v4().to_string(),
        },
        features: GatewayFeatures {
            methods: METHODS.iter().map(|method| (*method).to_string()).collect(),
            events: EVENTS.iter().map(|event| (*event).to_string()).collect(),
        },
        snapshot: HelloSnapshot {
            conversations,
            skills,
        },
        auth: HelloAuth {
            method: "cookie".to_string(),
            role: "operator".to_string(),
            scopes: vec!["pish.webui".to_string()],
        },
        policy: GatewayPolicy {
            max_payload: MAX_PAYLOAD_BYTES,
            tick_interval_ms: TICK_INTERVAL_MS,
        },
    };
    to_json(hello)
}

pub(crate) async fn handle_request(
    state: &Arc<AppState>,
    conn: &mut ConnState,
    method: &str,
    params: Value,
) -> Result<Value, GatewayError> {
    match method {
        "ping" => Ok(json!({ "pong": true })),
        "conversations.list" => {
            let params: ConversationsListParams = if params.is_null() {
                ConversationsListParams::default()
            } else {
                parse_params(params)?
            };
            let limit = params.limit.unwrap_or(30);
            let offset = params.offset.unwrap_or(0);
            let (conversations, has_more) = view::list_conversations_page(state, limit, offset)
                .await
                .map_err(internal_error)?;
            to_json(ConversationsListResult {
                conversations,
                has_more,
            })
        }
        "conversations.create" => create_conversation(state).await,
        "conversations.delete" => delete_conversation(state, params).await,
        "conversations.rename" => rename_conversation(state, params).await,
        "conversation.get" => {
            let params: ConversationIdParams = parse_params(params)?;
            let conversation = view::conversation_detail_by_id(state, &params.id)
                .await
                .map_err(internal_error)?
                .ok_or_else(|| not_found(&params.id))?;
            to_json(ConversationGetResult { conversation })
        }
        "conversation.subscribe" => subscribe_conversation(state, conn, params).await,
        "conversation.unsubscribe" => {
            let params: ConversationIdParams = parse_params(params)?;
            conn.subscriptions.remove(&params.id);
            to_json(OkResult { ok: true })
        }
        "conversation.send" => send_message(state, params).await,
        "conversation.rewind" => rewind_conversation(state, params).await,
        "conversation.retry" => retry_conversation(state, params).await,
        "conversation.interrupt" => interrupt_conversation(state, params).await,
        "conversation.clarify.answer" => clarify_answer(state, params).await,
        "conversation.model.set" => set_model(state, params).await,
        "conversation.reasoning.set" => set_reasoning(state, params).await,
        "conversation.compact" => compact_conversation(state, params).await,
        "queue.remove" => remove_queue_item(state, params).await,
        "queue.clear" => clear_queue(state, params).await,
        "steer.remove" => remove_pending_steer(state, params).await,
        "skills.list" => to_json(SkillsListResult {
            skills: view::skills_list(state),
        }),
        "skills.catalog" => {
            let paths = state.paths.clone();
            let config = state.config.clone();
            let result =
                blocking_manage(move || Ok(super::skills::catalog(&paths, &config))).await?;
            to_json(result)
        }
        "skills.get" => {
            let params: SkillGetParams = parse_params(params)?;
            let paths = state.paths.clone();
            let config = state.config.clone();
            let result =
                blocking_manage(move || super::skills::detail(&paths, &config, &params.name))
                    .await?;
            to_json(result)
        }
        "skills.file" => {
            let params: SkillFileParams = parse_params(params)?;
            let paths = state.paths.clone();
            let result = blocking_manage(move || {
                super::skills::file(&paths, &params.name, &params.file_path)
            })
            .await?;
            to_json(result)
        }
        "skills.save" => {
            let params: SkillSaveParams = parse_params(params)?;
            let paths = state.paths.clone();
            let config = state.config.clone();
            let result = blocking_manage(move || {
                super::skills::save(
                    &paths,
                    &config,
                    &params.name,
                    params.file_path.as_deref(),
                    &params.content,
                )
            })
            .await?;
            to_json(result)
        }
        "skills.create" => {
            let params: SkillCreateParams = parse_params(params)?;
            let paths = state.paths.clone();
            let config = state.config.clone();
            let result = blocking_manage(move || {
                super::skills::create(
                    &paths,
                    &config,
                    &params.name,
                    params.category.as_deref(),
                    &params.content,
                )
            })
            .await?;
            to_json(result)
        }
        "skills.delete" => {
            let params: SkillDeleteParams = parse_params(params)?;
            let paths = state.paths.clone();
            let config = state.config.clone();
            blocking_manage(move || super::skills::delete(&paths, &config, &params.name)).await?;
            to_json(OkResult { ok: true })
        }
        "models.list" => list_models(state, params).await,
        "conversation.discard" => discard_conversation(state, params).await,
        "conversation.history" => history_conversation(state, params).await,
        "conversations.search" => search_conversations(state, params).await,
        "cron.list" => list_cron_jobs(state).await,
        "cron.run" => cron_job_action(state, params, CronAction::Run).await,
        "cron.cancel" => cron_job_action(state, params, CronAction::Cancel).await,
        "cron.pause" => cron_job_action(state, params, CronAction::Pause).await,
        "cron.resume" => cron_job_action(state, params, CronAction::Resume).await,
        "cron.remove" => cron_job_action(state, params, CronAction::Remove).await,
        "cron.runs.list" => list_cron_runs(state, params).await,
        "cron.run.get" => get_cron_run(state, params).await,
        "subagents.list" => list_subagents(state, params).await,
        "subagent.get" => get_subagent(state, params).await,
        "processes.list" => list_processes(state, params).await,
        "processes.log" => get_process_log(state, params).await,
        "processes.kill" => kill_process(state, params).await,
        "processes.write" => write_process(state, params).await,
        "processes.close" => close_process_stdin(state, params).await,
        "notifications.list" => list_notifications(state, params).await,
        "notifications.mark_read" => mark_notification_read(state, params).await,
        "notifications.mark_all_read" => mark_all_notifications_read(state).await,
        "settings.get" => settings_get(state).await,
        "settings.update" => settings_update(state, params).await,
        "settings.prune" => settings_prune(state).await,
        "memory.get" => memory_get(state).await,
        "memory.save" => memory_save(state, params).await,
        "memory.entry.get" => memory_entry_get(state, params).await,
        "memory.entry.save" => memory_entry_save(state, params).await,
        "memory.entry.delete" => memory_entry_delete(state, params).await,
        "presets.list" => presets_list(state).await,
        "preset.get" => preset_get(state, params).await,
        "preset.save" => preset_save(state, params).await,
        "preset.delete" => preset_delete(state, params).await,
        "preset.activate" => preset_activate(state, params).await,
        "runtime.status" => runtime_status(state).await,
        "runtime.logs" => runtime_logs(state, params).await,
        "runtime.restart" => runtime_restart(state, params).await,
        "runtime.update" => runtime_update(state, params).await,
        "runtime.update.check" => runtime_update_check(state).await,
        other => Err(GatewayError {
            code: "method_not_found".to_string(),
            message: format!("未知方法: {other}"),
            details: None,
            retryable: None,
        }),
    }
}

/// Recompute the conversation metadata while holding the per-conversation
/// publication gate, then broadcast it. Serializing compute+publish keeps a
/// concurrently finishing title/model update from broadcasting a stale
/// `running: true` after the turn queue has already settled the session.
/// Deleted sessions (or missing DB rows) are never broadcast, so a late turn
/// finish/title update cannot resurrect a removed conversation in the list.
pub(crate) async fn publish_upsert_with_meta(
    state: &AppState,
    session: &Arc<Session>,
) -> anyhow::Result<crate::webui::protocol::ConversationMeta> {
    let _gate = state.webui.begin_snapshot(&session.id).await;
    if !session.is_deleted()
        && let Some(meta) = view::conversation_meta_existing(state, session).await?
    {
        state.webui.publish_upsert(meta.clone());
        return Ok(meta);
    }
    view::conversation_meta(state, session).await
}

pub(crate) async fn publish_upsert(state: &AppState, session: &Arc<Session>) {
    let info = session.info();
    if !crate::channel::is_webui_conversation(&info.channel, &info.kind) {
        return;
    }
    let _ = publish_upsert_with_meta(state, session).await;
}

async fn create_conversation(state: &Arc<AppState>) -> Result<Value, GatewayError> {
    let model = state.config.model.clone();
    let preset = crate::preset::load_active(&state.paths, &state.config);
    let prompt = crate::prompt::build_system_prompt(
        &state.paths,
        &state.config,
        &state.config.workspace,
        &model,
        None,
        None,
    );
    let session = state
        .sessions
        .create_with_preset_channel(&model, prompt, preset.as_ref(), "webui")
        .await
        .map_err(internal_error)?;
    let conversation = publish_upsert_with_meta(state, &session)
        .await
        .map_err(internal_error)?;
    log::info!("WebUI 会话已创建: 会话={}", session.id);
    to_json(ConversationsCreateResult { conversation })
}

async fn delete_conversation(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: ConversationIdParams = parse_params(params)?;
    let session = require_conversation(state, &params.id).await?;
    state
        .delete_session(&session.id)
        .await
        .map_err(internal_error)?;
    log::info!("WebUI 会话已删除: 会话={}", session.id);
    to_json(OkResult { ok: true })
}

async fn rename_conversation(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: ConversationsRenameParams = parse_params(params)?;
    let title = params.title.trim();
    if title.is_empty() {
        return Err(gateway_error("invalid_params", "标题不能为空"));
    }
    let title = title.chars().take(120).collect::<String>();
    let session = require_conversation(state, &params.id).await?;
    session
        .set_title(state.sessions.store(), &title)
        .await
        .map_err(internal_error)?;
    let conversation = publish_upsert_with_meta(state, &session)
        .await
        .map_err(internal_error)?;
    to_json(ConversationsRenameResult { conversation })
}

async fn subscribe_conversation(
    state: &Arc<AppState>,
    conn: &mut ConnState,
    params: Value,
) -> Result<Value, GatewayError> {
    let params: ConversationSubscribeParams = parse_params(params)?;
    if !view::webui_conversation_exists(state, &params.id)
        .await
        .map_err(internal_error)?
    {
        return Err(not_found(&params.id));
    }
    // Block event publication while reading the snapshot and its cursor:
    // every event after this cursor is queued and delivered after the reply.
    let _snapshot = state.webui.begin_snapshot(&params.id).await;
    let (latest_seq, replay, replay_gap) =
        state
            .webui
            .subscribe_cursor(&params.id, params.since_seq, params.epoch.as_deref());
    let need_snapshot = !conn.delta_subscribe || params.since_seq.is_none() || replay_gap;
    let snapshot = if need_snapshot {
        match view::conversation_detail_by_id(state, &params.id)
            .await
            .map_err(internal_error)?
        {
            Some(detail) => Some(detail),
            None => {
                state.webui.release_gate_if_unused(&params.id);
                return Err(not_found(&params.id));
            }
        }
    } else {
        if !view::webui_conversation_exists(state, &params.id)
            .await
            .map_err(internal_error)?
        {
            state.webui.release_gate_if_unused(&params.id);
            return Err(not_found(&params.id));
        }
        None
    };
    state.webui.ensure_stream(&params.id);
    conn.subscriptions.insert(params.id.clone(), latest_seq);
    to_json(ConversationSubscribeResult {
        snapshot,
        latest_seq,
        replay,
        replay_gap,
        epoch: state.webui.epoch().to_string(),
    })
}

fn parse_model_ids(body: &str) -> std::result::Result<Vec<String>, String> {
    let value: Value = serde_json::from_str(body).map_err(|err| err.to_string())?;
    let mut models: Vec<String> = value
        .get("data")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item.get("id")
                        .and_then(Value::as_str)
                        .or_else(|| item.as_str())
                        .map(str::to_string)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    models.retain(|model| !model.trim().is_empty());
    models.sort();
    models.dedup();
    if models.is_empty() {
        return Err("/models 返回空列表".to_string());
    }
    Ok(models)
}

static MODELS_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .user_agent(crate::provider::CLIENT_ID)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
});

async fn list_models(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let refresh = params
        .get("refresh")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let api_base_override = params
        .get("apiBase")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let api_key_override = params
        .get("apiKey")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let using_override = api_base_override.is_some() || api_key_override.is_some();
    if !refresh
        && !using_override
        && let Some(cached) = state.webui.cached_models()
    {
        return Ok(cached);
    }
    // Settings saves write config.json before a daemon restart, so read the
    // saved provider config here; a draft override from the settings form wins.
    let configured = {
        let paths = state.paths.clone();
        tokio::task::spawn_blocking(move || crate::config::Config::load(&paths))
            .await
            .ok()
            .and_then(|result| result.ok())
            .unwrap_or_else(|| state.config.clone())
    };
    let api_base = api_base_override.unwrap_or(configured.api_base.as_str());
    let api_key = api_key_override.unwrap_or(configured.api_key.as_str());
    let default = configured.model.clone();
    let url = format!("{}/models", api_base.trim_end_matches('/'));
    let mut error: Option<String> = None;
    let mut models = Vec::new();
    match MODELS_CLIENT
        .get(&url)
        .bearer_auth(api_key)
        .header(
            crate::provider::CLIENT_ID_HEADER,
            crate::provider::CLIENT_ID,
        )
        .send()
        .await
    {
        Ok(response) => {
            let status = response.status();
            if status.is_success() {
                match response.text().await {
                    Ok(body) => match parse_model_ids(&body) {
                        Ok(list) => models = list,
                        Err(err) => error = Some(err),
                    },
                    Err(err) => error = Some(err.to_string()),
                }
            } else {
                error = Some(format!("HTTP {status}"));
            }
        }
        Err(err) => error = Some(err.to_string()),
    }
    let has_error = error.is_some();
    let value = to_json(ModelsListResult {
        models,
        default,
        error,
    })?;
    if !using_override {
        if has_error {
            if refresh {
                state.webui.invalidate_models();
            }
        } else {
            state.webui.cache_models(value.clone());
        }
    }
    Ok(value)
}

async fn discard_conversation(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: ConversationIdParams = parse_params(params)?;
    let session = require_conversation(state, &params.id).await?;
    let _lock = state.sessions.lock_session_ops(&session.id).await;
    let resolved = state
        .sessions
        .resolve_unknown(&session.id)
        .await
        .map_err(internal_error)?;
    let session = state
        .sessions
        .resume(&session.id)
        .await
        .map_err(internal_error)?;
    daemon::start_next_queued(state, &session);
    if let Ok(detail) = view::conversation_detail(state, &session).await {
        state
            .webui
            .publish_event(
                &session.id,
                ConversationEvent::Snapshot {
                    conversation: Box::new(detail),
                },
            )
            .await;
    }
    publish_upsert(state, &session).await;
    to_json(ConversationDiscardResult { ok: true, resolved })
}

async fn history_conversation(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: ConversationHistoryParams = parse_params(params)?;
    let allowed = if let Some(session) = state.sessions.peek_cached(&params.id) {
        let info = session.info();
        crate::channel::is_webui_conversation(&info.channel, &info.kind)
    } else {
        state
            .sessions
            .store()
            .get_session(&params.id)
            .await
            .map_err(internal_error)?
            .is_some_and(|row| crate::channel::is_webui_conversation(&row.channel, &row.kind))
    };
    if !allowed {
        return Err(not_found(&params.id));
    }
    let page = view::conversation_history_page(
        state.sessions.store(),
        &params.id,
        params.before_seq,
        params.limit,
    )
    .await
    .map_err(internal_error)?;
    to_json(ConversationHistoryResult {
        messages: page.messages,
        has_more: page.has_more,
        next_before_seq: page.next_before_seq,
    })
}

async fn search_conversations(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: ConversationsSearchParams = parse_params(params)?;
    let query = params.query.trim();
    if query.is_empty() {
        return to_json(ConversationsSearchResult { hits: Vec::new() });
    }
    let limit = params.limit.unwrap_or(20).clamp(1, 50) as i64;
    let offset = params.offset.unwrap_or(0).min(1000) as i64;
    let sort = match params.sort.as_deref() {
        Some("newest") => SearchSort::Newest,
        Some("oldest") => SearchSort::Oldest,
        _ => SearchSort::Relevance,
    };
    let rows = state
        .sessions
        .store()
        .search_messages(
            query,
            limit,
            SearchOptions {
                session_id: None,
                channel: Some("webui"),
                sort,
                offset,
            },
        )
        .await
        .map_err(internal_error)?;
    let hits = rows
        .into_iter()
        .map(|row| SearchHit {
            session_id: row.session_id,
            conversation_title: row.title,
            message_id: row.message_id,
            role: row.role,
            snippet: row.snippet,
            seq: row.seq,
            created_at: row.created_at,
        })
        .collect();
    to_json(ConversationsSearchResult { hits })
}

enum CronAction {
    Run,
    Cancel,
    Pause,
    Resume,
    Remove,
}

async fn list_cron_jobs(state: &Arc<AppState>) -> Result<Value, GatewayError> {
    let jobs = view::list_cron_jobs(state, ChannelKind::WebUi)
        .map_err(|err| gateway_error("cron_failed", format!("{err:#}")))?;
    to_json(CronListResult { jobs })
}

async fn cron_job_action(
    state: &Arc<AppState>,
    params: Value,
    action: CronAction,
) -> Result<Value, GatewayError> {
    let params: CronJobActionParams = parse_params(params)?;
    let jobs = &state.cron.jobs;
    let job = jobs
        .resolve_for_channel(&params.id, "webui")
        .map_err(|_| gateway_error("not_found", "计划任务不存在"))?;
    match action {
        CronAction::Run => {
            if job.is_completed() {
                return Err(gateway_error(
                    "invalid_params",
                    "计划任务已完成，请新建任务",
                ));
            }
            if state.cron.is_running(&job.id) {
                return Err(gateway_error("conflict", "计划任务正在运行中"));
            }
            crate::cron::scheduler::dispatch_trigger(
                state,
                crate::cron::service::CronTrigger {
                    job_id: job.id.clone(),
                    prompt: None,
                    source: "webui".to_string(),
                },
            )
            .await
            .map_err(|err| gateway_error("conflict", format!("计划任务无法启动：{err:#}")))?;
        }
        CronAction::Cancel => {
            state.cron.cancel(&job.id);
        }
        CronAction::Pause => {
            crate::cron::jobs::pause_job(jobs, &job.id, Some("通过 WebUI 暂停".to_string()))
                .map_err(|err| gateway_error("cron_failed", format!("{err:#}")))?;
        }
        CronAction::Resume => {
            crate::cron::jobs::resume_job(jobs, &job.id)
                .map_err(|err| gateway_error("cron_failed", format!("{err:#}")))?;
        }
        CronAction::Remove => {
            state
                .delete_cron_job(&job.id)
                .await
                .map_err(|err| gateway_error("cron_failed", format!("{err:#}")))?;
        }
    }
    to_json(OkResult { ok: true })
}

fn webui_cron_jobs(state: &AppState) -> Result<HashMap<String, String>, GatewayError> {
    let all = state
        .cron
        .jobs
        .all()
        .map_err(|err| gateway_error("cron_failed", format!("{err:#}")))?;
    Ok(all
        .into_iter()
        .filter(|job| job.origin_channel == "webui")
        .map(|job| (job.id, job.name))
        .collect())
}

async fn list_cron_runs(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: CronRunsListParams = parse_params(params)?;
    let jobs = webui_cron_jobs(state)?;
    if let Some(job_id) = params.job_id.as_deref()
        && !jobs.contains_key(job_id)
    {
        return Err(gateway_error("not_found", "计划任务不存在"));
    }
    let limit = params.limit.unwrap_or(50).clamp(1, 100) as usize;
    let rows = if let Some(job_id) = params.job_id.as_deref() {
        state.cron.store.list_executions(Some(job_id), limit).await
    } else {
        let mut job_ids: Vec<String> = jobs.keys().cloned().collect();
        job_ids.sort();
        state
            .cron
            .store
            .list_executions_for_jobs(&job_ids, limit)
            .await
    }
    .map_err(|err| gateway_error("cron_failed", format!("{err:#}")))?;
    let runs = rows
        .into_iter()
        .filter_map(|row| {
            jobs.get(&row.job_id)
                .map(|job_name| view::cron_run_info(&row, job_name))
        })
        .collect();
    to_json(CronRunsListResult { runs })
}

async fn get_cron_run(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: CronRunGetParams = parse_params(params)?;
    let row = state
        .cron
        .store
        .get_execution(&params.id)
        .await
        .map_err(|err| gateway_error("cron_failed", format!("{err:#}")))?
        .ok_or_else(|| gateway_error("not_found", "运行记录不存在"))?;
    let job = state
        .cron
        .jobs
        .get(&row.job_id)
        .map_err(|err| gateway_error("cron_failed", format!("{err:#}")))?
        .filter(|job| job.origin_channel == "webui")
        .ok_or_else(|| gateway_error("not_found", "计划任务不存在"))?;
    let run = view::cron_run_info(&row, &job.name);
    let result_text = row.result_text.clone();
    let page = match row.session_id.as_deref() {
        Some(session_id) => view::conversation_history_page(
            state.sessions.store(),
            session_id,
            params.before_seq,
            Some(params.limit.unwrap_or(50)),
        )
        .await
        .map_err(internal_error)?,
        None => view::HistoryPage {
            messages: Vec::new(),
            has_more: false,
            next_before_seq: None,
        },
    };
    to_json(CronRunDetailResult {
        run,
        messages: page.messages,
        has_more: page.has_more,
        next_before_seq: page.next_before_seq,
        result_text,
    })
}

async fn require_webui_parent(state: &AppState, id: &str) -> Result<(), GatewayError> {
    let surface = state
        .sessions
        .store()
        .session_surface(id)
        .await
        .map_err(internal_error)?
        .ok_or_else(|| not_found(id))?;
    if surface.0 != "webui" || surface.1 == "cron" {
        return Err(not_found(id));
    }
    Ok(())
}

fn subagent_not_found() -> GatewayError {
    gateway_error("not_found", "子代理不存在")
}

async fn list_subagents(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: SubagentsListParams = parse_params(params)?;
    require_webui_parent(state, &params.conversation_id).await?;
    let store = state.sessions.store();
    let delegations = store
        .list_subagent_delegations(&params.conversation_id)
        .await
        .map_err(internal_error)?;
    let all_runs = store
        .list_subagent_runs_for_parent(&params.conversation_id)
        .await
        .map_err(internal_error)?;
    let mut runs_by_delegation: std::collections::HashMap<String, Vec<_>> =
        std::collections::HashMap::new();
    let mut child_ids = Vec::with_capacity(all_runs.len());
    for run in all_runs {
        child_ids.push(run.child_session_id.clone());
        runs_by_delegation
            .entry(run.delegation_id.clone())
            .or_default()
            .push(run);
    }
    let cached_tokens = store
        .subagent_child_cached_tokens_map(&child_ids)
        .await
        .map_err(internal_error)?;
    let live = state.subagents.list(&params.conversation_id);
    let mut subagents = Vec::new();
    for delegation in delegations {
        let runs = runs_by_delegation
            .remove(&delegation.delegation_id)
            .unwrap_or_default();
        for run in runs {
            let snapshot = live
                .iter()
                .find(|snapshot| snapshot.subagent_id == run.subagent_id);
            let cached_fallback = cached_tokens
                .get(&run.child_session_id)
                .copied()
                .unwrap_or(0);
            subagents.push(view::subagent_info(
                &run,
                &delegation,
                snapshot,
                cached_fallback,
            ));
        }
    }
    let running_count = subagents
        .iter()
        .filter(|subagent| matches!(subagent.status.as_str(), "running" | "stopping"))
        .count() as u32;
    let total_count = subagents.len() as u32;
    to_json(SubagentsListResult {
        subagents,
        running_count,
        total_count,
    })
}

async fn get_subagent(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: SubagentGetParams = parse_params(params)?;
    require_webui_parent(state, &params.conversation_id).await?;
    let store = state.sessions.store();
    let run = store
        .get_subagent_run(&params.subagent_id)
        .await
        .map_err(internal_error)?
        .ok_or_else(subagent_not_found)?;
    let delegation = store
        .get_subagent_delegation(&run.delegation_id)
        .await
        .map_err(internal_error)?
        .ok_or_else(subagent_not_found)?;
    if delegation.parent_session_id != params.conversation_id {
        return Err(subagent_not_found());
    }
    let snapshot = state
        .subagents
        .list(&delegation.parent_session_id)
        .into_iter()
        .find(|snapshot| snapshot.subagent_id == run.subagent_id);
    let cached_fallback = store
        .subagent_child_cached_tokens(&run.child_session_id)
        .await
        .map_err(internal_error)?;
    let subagent = view::subagent_info(&run, &delegation, snapshot.as_ref(), cached_fallback);
    let page = view::conversation_history_page(
        store,
        &run.child_session_id,
        params.before_seq,
        Some(params.limit.unwrap_or(50)),
    )
    .await
    .map_err(internal_error)?;
    to_json(SubagentDetailResult {
        subagent,
        messages: page.messages,
        has_more: page.has_more,
        next_before_seq: page.next_before_seq,
    })
}

fn process_not_found() -> GatewayError {
    gateway_error("not_found", "后台进程不存在")
}

fn process_error(err: anyhow::Error) -> GatewayError {
    let message = format!("{err:#}");
    if message.contains("未找到后台进程") {
        process_not_found()
    } else {
        gateway_error("process_failed", message)
    }
}

async fn list_processes(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: ProcessesListParams = parse_params(params)?;
    require_webui_parent(state, &params.conversation_id).await?;
    let mut rows = state
        .processes
        .list_for_session(&params.conversation_id)
        .await;
    rows.sort_by(|left, right| {
        let left_running = left.status == crate::process::ProcessStatus::Running;
        let right_running = right.status == crate::process::ProcessStatus::Running;
        right_running
            .cmp(&left_running)
            .then_with(|| right.started_at.cmp(&left.started_at))
    });
    let running_count = rows
        .iter()
        .filter(|row| row.status == crate::process::ProcessStatus::Running)
        .count() as u32;
    let total_count = rows.len() as u32;
    let processes: Vec<BackgroundProcessInfo> =
        rows.iter().map(view::background_process_info).collect();
    to_json(ProcessesListResult {
        processes,
        running_count,
        total_count,
    })
}

async fn get_process_log(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: ProcessLogParams = parse_params(params)?;
    require_webui_parent(state, &params.conversation_id).await?;
    let tail = state
        .processes
        .log_tail_for_session(
            &params.conversation_id,
            &params.id,
            params.limit.map(|limit| limit as usize),
        )
        .await
        .map_err(process_error)?;
    to_json(ProcessLogResult {
        process: view::background_process_info(&tail.info),
        output: tail.output,
        truncated: tail.truncated,
    })
}

async fn kill_process(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: ProcessActionParams = parse_params(params)?;
    require_webui_parent(state, &params.conversation_id).await?;
    let info = state
        .processes
        .kill_for_session(&params.conversation_id, &params.id)
        .await
        .map_err(process_error)?;
    to_json(ProcessEntryResult {
        process: view::background_process_info(&info),
    })
}

async fn write_process(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: ProcessWriteParams = parse_params(params)?;
    require_webui_parent(state, &params.conversation_id).await?;
    if params.data.len() > 64 * 1024 {
        return Err(gateway_error("invalid_params", "输入内容不能超过 64 KiB"));
    }
    state
        .processes
        .write_for_session(
            &params.conversation_id,
            &params.id,
            &params.data,
            params.submit,
        )
        .await
        .map_err(process_error)?;
    to_json(OkResult { ok: true })
}

async fn close_process_stdin(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: ProcessActionParams = parse_params(params)?;
    require_webui_parent(state, &params.conversation_id).await?;
    state
        .processes
        .close_for_session(&params.conversation_id, &params.id)
        .await
        .map_err(process_error)?;
    to_json(OkResult { ok: true })
}

async fn list_notifications(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: NotificationsListParams = parse_params(params)?;
    let limit = params.limit.unwrap_or(50).clamp(1, 200) as i64;
    let offset = params.offset.unwrap_or(0).min(10_000) as i64;
    let store = state.sessions.store();
    let jobs = webui_cron_jobs(state)?;
    let job_ids: Vec<String> = jobs.keys().cloned().collect();
    if let Err(err) = store
        .delete_orphan_cron_notifications(ChannelKind::WebUi.as_str(), &job_ids)
        .await
    {
        log::warn!("清理失效通知失败: {err:#}");
    }
    let rows = store
        .list_notifications(
            ChannelKind::WebUi.as_str(),
            limit,
            offset,
            params.unread_only.unwrap_or(false),
        )
        .await
        .map_err(internal_error)?;
    let notifications = rows.iter().map(view::notification_info).collect();
    let unread_count = store
        .unread_notification_count(ChannelKind::WebUi.as_str())
        .await
        .map_err(internal_error)?
        .max(0) as u64;
    to_json(NotificationsListResult {
        notifications,
        unread_count,
    })
}

async fn mark_notification_read(
    state: &Arc<AppState>,
    params: Value,
) -> Result<Value, GatewayError> {
    let params: NotificationMarkReadParams = parse_params(params)?;
    let updated = state
        .sessions
        .store()
        .mark_notification_read(ChannelKind::WebUi.as_str(), &params.id)
        .await
        .map_err(internal_error)?;
    if !updated {
        return Err(gateway_error("not_found", "通知不存在"));
    }
    to_json(OkResult { ok: true })
}

async fn mark_all_notifications_read(state: &Arc<AppState>) -> Result<Value, GatewayError> {
    state
        .sessions
        .store()
        .mark_all_notifications_read(ChannelKind::WebUi.as_str())
        .await
        .map_err(internal_error)?;
    to_json(OkResult { ok: true })
}

async fn settings_get(state: &Arc<AppState>) -> Result<Value, GatewayError> {
    let paths = state.paths.clone();
    let config = state.config.clone();
    let snapshot =
        tokio::task::spawn_blocking(move || crate::webui::ops::snapshot(&paths, &config))
            .await
            .map_err(|err| gateway_error("settings_failed", err.to_string()))?
            .map_err(|err| gateway_error("settings_failed", format!("{err:#}")))?;
    to_json(snapshot)
}

async fn settings_update(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: SettingsUpdateParams = parse_params(params)?;
    let paths = state.paths.clone();
    let config = state.config.clone();
    let result = tokio::task::spawn_blocking(move || {
        crate::webui::ops::update(&paths, &config, &params.changes)
    })
    .await
    .map_err(|err| gateway_error("settings_failed", err.to_string()))?;
    match result {
        Ok(snapshot) => {
            state.webui.invalidate_models();
            to_json(snapshot)
        }
        Err(crate::webui::ops::SettingsError::Invalid(message)) => {
            Err(gateway_error("invalid_params", message))
        }
        Err(crate::webui::ops::SettingsError::Internal(err)) => Err(internal_error(err)),
    }
}

async fn settings_prune(state: &Arc<AppState>) -> Result<Value, GatewayError> {
    let paths = state.paths.clone();
    let config = state.config.clone();
    let result = tokio::task::spawn_blocking(move || crate::webui::ops::prune(&paths, &config))
        .await
        .map_err(|err| gateway_error("settings_failed", err.to_string()))?;
    match result {
        Ok(snapshot) => to_json(snapshot),
        Err(crate::webui::ops::SettingsError::Invalid(message)) => {
            Err(gateway_error("invalid_params", message))
        }
        Err(crate::webui::ops::SettingsError::Internal(err)) => Err(internal_error(err)),
    }
}

async fn blocking_manage<T, F>(task: F) -> Result<T, GatewayError>
where
    T: Send + 'static,
    F: FnOnce() -> anyhow::Result<T> + Send + 'static,
{
    tokio::task::spawn_blocking(task)
        .await
        .map_err(internal_error)?
        .map_err(|err| gateway_error("invalid_params", format!("{err:#}")))
}

async fn memory_get(state: &Arc<AppState>) -> Result<Value, GatewayError> {
    let snapshot = crate::webui::manage::memory_snapshot(
        &state.memory_bank,
        &state.paths,
        state.config.memory.embedding.enabled(),
    )
    .await
    .map_err(|err| gateway_error("invalid_params", format!("{err:#}")))?;
    to_json(snapshot)
}

async fn memory_save(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: MemorySaveParams = parse_params(params)?;
    let snapshot = crate::webui::manage::memory_save(
        &state.memory_bank,
        &state.paths,
        state.config.memory.embedding.enabled(),
        &params.target,
        &params.entries,
    )
    .await
    .map_err(|err| gateway_error("invalid_params", format!("{err:#}")))?;
    to_json(snapshot)
}

async fn memory_entry_get(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: MemoryEntryGetParams = parse_params(params)?;
    let detail = crate::webui::manage::memory_entry_detail(&state.memory_bank, &params.name)
        .await
        .map_err(|err| gateway_error("invalid_params", format!("{err:#}")))?;
    to_json(detail)
}

async fn memory_entry_save(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: MemoryEntrySaveParams = parse_params(params)?;
    crate::webui::manage::memory_entry_save(
        &state.memory_bank,
        &params.name,
        &params.description,
        &params.content,
    )
    .await
    .map_err(|err| gateway_error("invalid_params", format!("{err:#}")))?;
    crate::memory_bank::spawn_embed(&state.memory_bank, &state.config.memory.embedding);
    let snapshot = crate::webui::manage::memory_snapshot(
        &state.memory_bank,
        &state.paths,
        state.config.memory.embedding.enabled(),
    )
    .await
    .map_err(|err| gateway_error("invalid_params", format!("{err:#}")))?;
    to_json(snapshot)
}

async fn memory_entry_delete(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: MemoryEntryDeleteParams = parse_params(params)?;
    crate::webui::manage::memory_entry_delete(&state.memory_bank, &params.name)
        .await
        .map_err(|err| gateway_error("invalid_params", format!("{err:#}")))?;
    let snapshot = crate::webui::manage::memory_snapshot(
        &state.memory_bank,
        &state.paths,
        state.config.memory.embedding.enabled(),
    )
    .await
    .map_err(|err| gateway_error("invalid_params", format!("{err:#}")))?;
    to_json(snapshot)
}

async fn presets_list(state: &Arc<AppState>) -> Result<Value, GatewayError> {
    let paths = state.paths.clone();
    let running = state.config.clone();
    let result =
        blocking_manage(move || Ok(crate::webui::manage::presets_list(&paths, &running))).await?;
    to_json(result)
}

async fn preset_get(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: PresetGetParams = parse_params(params)?;
    let paths = state.paths.clone();
    let detail =
        blocking_manage(move || crate::webui::manage::preset_detail(&paths, &params.name)).await?;
    to_json(detail)
}

async fn preset_save(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: PresetSaveParams = parse_params(params)?;
    let paths = state.paths.clone();
    let running = state.config.clone();
    let result = blocking_manage(move || {
        crate::webui::manage::preset_save(&paths, &running, &params.name, &params.messages)
    })
    .await?;
    to_json(result)
}

async fn preset_delete(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: PresetDeleteParams = parse_params(params)?;
    let paths = state.paths.clone();
    let running = state.config.clone();
    let result = blocking_manage(move || {
        crate::webui::manage::preset_delete(&paths, &running, &params.name)
    })
    .await?;
    to_json(result)
}

async fn preset_activate(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: PresetActivateParams = parse_params(params)?;
    let paths = state.paths.clone();
    let running = state.config.clone();
    let result = blocking_manage(move || {
        crate::webui::manage::preset_activate(&paths, &running, &params.name)
    })
    .await?;
    to_json(result)
}

async fn runtime_status(state: &Arc<AppState>) -> Result<Value, GatewayError> {
    let status = crate::webui::ops::runtime_status(state)
        .await
        .map_err(internal_error)?;
    to_json(status)
}

async fn runtime_logs(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: RuntimeLogsParams = if params.is_null() {
        RuntimeLogsParams::default()
    } else {
        parse_params(params)?
    };
    let paths = state.paths.clone();
    let limit = params.limit;
    let result = tokio::task::spawn_blocking(move || crate::webui::ops::logs(&paths, limit))
        .await
        .map_err(internal_error)?
        .map_err(internal_error)?;
    to_json(result)
}

async fn refresh_update(
    state: &Arc<AppState>,
) -> Result<crate::webui::protocol::UpdateStatusInfo, GatewayError> {
    let config = crate::config::Config::load(&state.paths)
        .map_err(|err| gateway_error("config_failed", format!("读取配置失败：{err:#}")))?;
    let Some(repo) = config.update_repo.filter(|repo| !repo.trim().is_empty()) else {
        return Err(gateway_error(
            "update_unavailable",
            "未配置 update_repo；可在全局设置中填写 GitHub owner/name",
        ));
    };
    refresh_update_with_repo(state, repo).await
}

async fn refresh_update_with_repo(
    state: &Arc<AppState>,
    repo: String,
) -> Result<crate::webui::protocol::UpdateStatusInfo, GatewayError> {
    let paths = state.paths.clone();
    let checked =
        tokio::task::spawn_blocking(move || crate::update::check_and_cache(&paths, &repo))
            .await
            .map_err(|err| {
                gateway_error("update_check_failed", format!("检查更新任务失败：{err}"))
            })?;
    match checked {
        Ok(info) => {
            *state.update.lock().expect("lock poisoned") = info.clone();
            Ok(crate::webui::ops::update_status_info(&info))
        }
        Err(err) => Err(gateway_error(
            "update_check_failed",
            format!("检查更新失败：{err:#}"),
        )),
    }
}

async fn complete_config_for_update(state: &Arc<AppState>) -> Result<(), GatewayError> {
    let paths = state.paths.clone();
    let added = tokio::task::spawn_blocking(move || crate::config::Config::complete(&paths))
        .await
        .map_err(|err| gateway_error("config_failed", err.to_string()))?
        .map_err(|err| gateway_error("config_failed", format!("读取配置失败：{err:#}")))?;
    if !added.is_empty() {
        log::info!("已自动补全配置项: {}", added.join(", "));
    }
    Ok(())
}

async fn runtime_update_check(state: &Arc<AppState>) -> Result<Value, GatewayError> {
    complete_config_for_update(state).await?;
    let update = refresh_update(state).await?;
    to_json(RuntimeUpdateCheckResult { update })
}

fn schedule_shutdown(state: &Arc<AppState>) {
    let state = state.clone();
    tokio::spawn(async move {
        // Let the response frame leave the socket before the daemon drains.
        tokio::time::sleep(Duration::from_millis(500)).await;
        state.shutdown.cancel();
    });
}

async fn runtime_restart(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: RuntimeActionParams = if params.is_null() {
        RuntimeActionParams::default()
    } else {
        parse_params(params)?
    };
    if !params.force {
        let busy = state.sessions.busy_sessions();
        if !busy.is_empty() {
            return to_json(RuntimeRestartResult {
                started: false,
                message: format!(
                    "{}。为避免打断未完成回合，未重启；勾选“强制”可跳过检查。",
                    crate::handoff::format_busy(&busy)
                ),
            });
        }
    }
    if !state.begin_handoff() {
        return to_json(RuntimeRestartResult {
            started: false,
            message: "重启或更新已在进行中，请稍候。".to_string(),
        });
    }
    let launched = crate::handoff::prepare(
        &state.paths,
        &state.config,
        None,
        params.force,
        crate::handoff::HandoffAction::Restart,
        None,
    )
    .and_then(|request| crate::handoff::launch(&state.paths, request));
    if let Err(err) = launched {
        state.abort_handoff();
        return Err(gateway_error(
            "restart_failed",
            format!("重启未执行：{err:#}\n旧 daemon 继续运行。"),
        ));
    }
    log::info!("WebUI 请求重启运行时: 强制={}", params.force);
    schedule_shutdown(state);
    to_json(RuntimeRestartResult {
        started: true,
        message: "正在重启 daemon…旧进程退出后会自动拉起。".to_string(),
    })
}

async fn runtime_update(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: RuntimeActionParams = if params.is_null() {
        RuntimeActionParams::default()
    } else {
        parse_params(params)?
    };
    complete_config_for_update(state).await?;
    // Disk config, not the startup snapshot: the settings page may have just
    // written a new update_repo.
    let config = crate::config::Config::load(&state.paths)
        .map_err(|err| gateway_error("config_failed", format!("读取配置失败：{err:#}")))?;
    let Some(repo) = config.update_repo.filter(|repo| !repo.trim().is_empty()) else {
        return Err(gateway_error(
            "update_unavailable",
            "未配置 update_repo；可在全局设置中填写 GitHub owner/name",
        ));
    };
    if let Err(err) = crate::update::ensure_managed_install(params.force) {
        let hint = if params.force {
            ""
        } else {
            "\n勾选“强制”可跳过开发构建检查。"
        };
        return Err(gateway_error(
            "update_failed",
            format!("无法自动更新：{err:#}{hint}"),
        ));
    }
    let update = refresh_update_with_repo(state, repo.clone()).await?;
    if !update.available {
        return to_json(RuntimeUpdateResult {
            started: false,
            message: format!("已是最新版本 v{}。", update.current_version),
            update,
        });
    }
    if !params.force {
        let busy = state.sessions.busy_sessions();
        if !busy.is_empty() {
            return to_json(RuntimeUpdateResult {
                started: false,
                message: format!(
                    "{}。为避免打断未完成回合，未更新；勾选“强制”可跳过检查。",
                    crate::handoff::format_busy(&busy)
                ),
                update,
            });
        }
    }
    if !state.begin_handoff() {
        return to_json(RuntimeUpdateResult {
            started: false,
            message: "重启或更新已在进行中，请稍候。".to_string(),
            update,
        });
    }
    let launched = crate::handoff::prepare(
        &state.paths,
        &state.config,
        None,
        params.force,
        crate::handoff::HandoffAction::Update,
        Some(repo),
    )
    .and_then(|request| crate::handoff::launch(&state.paths, request));
    if let Err(err) = launched {
        state.abort_handoff();
        return Err(gateway_error(
            "update_failed",
            format!("更新未执行：{err:#}\n旧 daemon 继续运行。"),
        ));
    }
    log::info!(
        "WebUI 请求更新运行时: 强制={} 目标={}",
        params.force,
        update.latest_version.as_deref().unwrap_or("?")
    );
    schedule_shutdown(state);
    let target = update.latest_version.as_deref().unwrap_or("新版本");
    to_json(RuntimeUpdateResult {
        started: true,
        message: format!("正在更新到 v{target}…daemon 会短暂离线，完成后会自动拉起。"),
        update,
    })
}

async fn send_message(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: ConversationSendParams = parse_params(params)?;
    let session = require_conversation(state, &params.id).await?;
    if session.pending_clarify_info().is_some() {
        return Err(gateway_error(
            "clarify_pending",
            "请先回答当前 Clarify 问题",
        ));
    }
    if params.attachment_ids.len() > 20 {
        return Err(gateway_error("invalid_params", "附件数量不能超过 20 个"));
    }
    let mut attachments: Vec<StoredFile> = Vec::new();
    let mut images = Vec::new();
    for attachment_id in params.attachment_ids {
        if attachments.iter().any(|item| item.id == attachment_id) {
            continue;
        }
        let paths = state.paths.clone();
        let session_id = session.id.clone();
        let id = attachment_id.clone();
        let stored = tokio::task::spawn_blocking(move || {
            crate::attachments::load_upload_meta(&paths, &session_id, &id)
        })
        .await
        .map_err(|err| {
            log::warn!("读取附件元数据任务失败: {err}");
            gateway_error("attachment_failed", "读取附件失败")
        })?
        .map_err(|err| {
            log::warn!("读取附件元数据失败: {err:#}");
            gateway_error("invalid_attachment", "附件不存在或无效")
        })?;
        if stored.is_image() {
            let paths = state.paths.clone();
            let session_id = session.id.clone();
            let id = attachment_id.clone();
            let (_, data) = tokio::task::spawn_blocking(move || {
                crate::attachments::load_upload(&paths, &session_id, &id)
            })
            .await
            .map_err(|err| {
                log::warn!("读取图片附件任务失败: {err}");
                gateway_error("attachment_failed", "读取附件失败")
            })?
            .map_err(|err| {
                log::warn!("读取图片附件失败: {err:#}");
                gateway_error("invalid_attachment", "附件不存在或无效")
            })?;
            images.push(crate::turn::ImageData {
                mime: stored.mime.clone(),
                data,
            });
        }
        attachments.push(stored);
    }
    let text = params.text.trim().to_string();
    if text.len() > MAX_USER_MESSAGE_BYTES {
        return Err(gateway_error(
            "invalid_params",
            format!("消息过长，上限 {MAX_USER_MESSAGE_BYTES} 字节"),
        ));
    }
    if text.is_empty() && attachments.is_empty() {
        return Err(gateway_error("invalid_params", "消息不能为空"));
    }
    session.set_clarify_available(true);
    let image_count = images.len();
    let input = TurnInput {
        text: text.clone(),
        images,
        attachments: attachments.clone(),
        background: false,
        origin: Some(ChannelRoute::WebUi {
            session_id: session.id.clone(),
        }),
        origin_message_id: None,
        clarify: true,
    };
    let (events, rx) = crate::turn::turn_events();
    let cancel = CancellationToken::new();
    let delivery = match params.delivery {
        Some(SendDelivery::Steer) => DeliveryMode::Steer,
        _ => DeliveryMode::Queue,
    };
    log::info!(
        "WebUI 会话发送消息: 会话={} 文本字符={} 附件={} 图片={} 投递={}",
        session.id,
        text.chars().count(),
        attachments.len(),
        image_count,
        delivery.as_str(),
    );
    // Serialize with retry/discard so a message cannot slip into the paused
    // queue between target validation and the retry rewind.
    let _lock = state.sessions.lock_session_ops(&session.id).await;
    let outcome = daemon::submit_turn_with_delivery(
        state.clone(),
        session.clone(),
        input,
        cancel,
        events,
        PromptKind::User,
        QueuePlacement::Back,
        params.submission_id,
        delivery,
    )
    .await
    .map_err(|error| GatewayError {
        code: "submit_failed".to_string(),
        message: error,
        details: None,
        retryable: Some(true),
    })?;
    if !outcome.steered {
        spawn_turn_bridge(state.clone(), session.clone(), text, attachments, false, rx);
    }
    if outcome.queued {
        state
            .webui
            .publish_event(
                &session.id,
                ConversationEvent::QueueUpdated {
                    queue: view::queue_items(&session),
                },
            )
            .await;
        publish_upsert(state, &session).await;
    } else if outcome.steered {
        publish_upsert(state, &session).await;
    }
    to_json(ConversationSendResult {
        queued: outcome.queued,
        steered: outcome.steered,
        position: outcome.queued.then_some(outcome.position),
        admission_id: outcome.admission_id,
        turn_id: outcome.turn_id,
        paused: outcome.paused,
    })
}

pub(super) async fn publish_conversation_snapshot(state: &AppState, session: &Arc<Session>) {
    if let Ok(detail) = view::conversation_detail(state, session).await {
        state
            .webui
            .publish_event(
                &session.id,
                ConversationEvent::Snapshot {
                    conversation: Box::new(detail),
                },
            )
            .await;
    }
}

fn rewind_error(message: impl Into<String>) -> GatewayError {
    GatewayError {
        code: "invalid_state".to_string(),
        message: message.into(),
        details: None,
        retryable: None,
    }
}

fn shutting_down_error() -> GatewayError {
    GatewayError {
        code: "shutting_down".to_string(),
        message: "daemon 正在关闭，重试已取消".to_string(),
        details: None,
        retryable: Some(true),
    }
}

/// Rebuild the model-facing input for a rewound user row. Uploaded attachments
/// are refreshed from their sidecars; images come from the replay copy saved by
/// the original turn, falling back to the upload bytes for legacy rows.
async fn retry_input_from_row(
    state: &Arc<AppState>,
    session: &Session,
    row: &MessageRow,
) -> std::result::Result<TurnInput, String> {
    let paths = state.paths.clone();
    let session_id = session.id.clone();
    let row = row.clone();
    tokio::task::spawn_blocking(move || retry_input_from_row_sync(&paths, &session_id, &row))
        .await
        .map_err(|err| format!("读取原消息附件任务失败: {err}"))?
}

fn retry_input_from_row_sync(
    paths: &crate::paths::PishPaths,
    session_id: &str,
    row: &MessageRow,
) -> std::result::Result<TurnInput, String> {
    let files = crate::attachments::parse_stored_files(row.files_json.as_deref());
    let stored_images_json = row
        .attachments_json
        .as_deref()
        .map(str::trim)
        .filter(|json| !json.is_empty() && *json != "[]");
    let mut images = match stored_images_json {
        Some(json) => crate::attachments::load_images(&paths.attachments, session_id, Some(json))
            .map_err(|err| format!("原消息的图片附件无法读取: {err:#}"))?,
        None => Vec::new(),
    };
    let mut attachments = Vec::with_capacity(files.len());
    for file in files {
        let stored = match crate::attachments::load_upload_meta(paths, session_id, &file.id) {
            Ok(meta) => meta,
            Err(_) => file,
        };
        if stored_images_json.is_none() && stored.is_image() {
            let (meta, data) = crate::attachments::load_upload(paths, session_id, &stored.id)
                .map_err(|err| format!("原消息的图片附件无法读取: {err:#}"))?;
            images.push(ImageData {
                mime: meta.mime.clone(),
                data,
            });
            attachments.push(meta);
        } else {
            attachments.push(stored);
        }
    }
    let text = retryable_text(&row.content).to_string();
    if text.trim().is_empty() && attachments.is_empty() && images.is_empty() {
        return Err("原消息没有可重发的内容".to_string());
    }
    Ok(TurnInput {
        text,
        images,
        attachments,
        background: false,
        origin: Some(ChannelRoute::WebUi {
            session_id: session_id.to_string(),
        }),
        origin_message_id: None,
        clarify: true,
    })
}

async fn rewind_conversation(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: ConversationRewindParams = parse_params(params)?;
    let session = require_conversation(state, &params.id).await?;
    let _lock = state.sessions.lock_session_ops(&session.id).await;
    let target = session
        .rewind_target(params.message_id.as_deref(), params.user_offset)
        .map_err(rewind_error)?;
    let archived = session
        .rewind_to_message(state.sessions.store(), &target)
        .await
        .map_err(internal_error)?;
    log::info!(
        "WebUI 会话撤回消息: 会话={} 消息={} 归档消息数={}",
        session.id,
        target.id,
        archived.len(),
    );
    publish_conversation_snapshot(state, &session).await;
    publish_upsert(state, &session).await;
    let editor_attachments = crate::attachments::parse_stored_files(target.files_json.as_deref())
        .iter()
        .map(|file| view::attachment_info_from_file(&session.id, file))
        .collect();
    to_json(ConversationRewindResult {
        editor_text: retryable_text(&target.content).to_string(),
        editor_attachments,
        archived_messages: archived.len() as u32,
    })
}

async fn retry_conversation(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    // This handler is connection-bound in the WebSocket gateway: its task is
    // aborted when the client disconnects. Retry archives the previous turn
    // before resending it, so an abort between those steps would leave the
    // transcript archived with no replacement turn. Run the whole pipeline as
    // an independent task; the gateway still awaits and sends its result while
    // the socket is alive, but dropping the connection only detaches the retry
    // instead of cancelling it, and the pipeline either resends or rolls back.
    if state.shutdown.is_cancelled() {
        return Err(shutting_down_error());
    }
    let retry_state = state.clone();
    let task = tokio::spawn(async move { retry_conversation_owned(retry_state, params).await });
    match task.await {
        Ok(result) => result,
        Err(err) => Err(internal_error(format!("重试任务异常结束: {err}"))),
    }
}

async fn retry_conversation_owned(
    state: Arc<AppState>,
    params: Value,
) -> Result<Value, GatewayError> {
    let params: ConversationRetryParams = parse_params(params)?;
    let session = require_conversation(&state, &params.id).await?;
    let _lock = state.sessions.lock_session_ops(&session.id).await;
    if session.pending_clarify_info().is_some() {
        return Err(gateway_error(
            "clarify_pending",
            "请先回答当前 Clarify 问题",
        ));
    }
    // A replayed retry request (same submission id) must not archive the
    // current transcript a second time just to hit an existing admission.
    if let Some(submission_id) = params.submission_id.as_deref()
        && let Some(existing) = state
            .sessions
            .store()
            .admission_by_submission(&session.id, submission_id)
            .await
            .map_err(internal_error)?
    {
        if existing.status == "cancelled" {
            return Err(GatewayError {
                code: "submission_cancelled".to_string(),
                message: "这次重试提交已取消，请重新发起重试".to_string(),
                details: None,
                retryable: Some(true),
            });
        }
        if matches!(existing.status.as_str(), "unknown" | "interrupted")
            && session.is_queue_paused()
        {
            // The previous retry reached the backend but never finished (or
            // the daemon restarted before the response arrived). Replaying the
            // same submission id cannot resolve the pause, so tell the client
            // to issue a fresh retry (or discard) instead of returning a
            // misleading paused success.
            return Err(GatewayError {
                code: "submission_incomplete".to_string(),
                message: "上次重试提交尚未完成（上一回合处于恢复暂停状态）；请重新点击重试，或改用“丢弃未知回合”继续".to_string(),
                details: None,
                retryable: Some(true),
            });
        }
        log::info!(
            "WebUI 重复重发请求命中已有 admission: 会话={} admission={} 状态={}",
            session.id,
            existing.id,
            existing.status,
        );
        return to_json(ConversationSendResult {
            queued: existing.status == "queued",
            steered: false,
            position: None,
            admission_id: existing.id,
            turn_id: existing.turn_id.unwrap_or_default(),
            paused: session.is_queue_paused(),
        });
    }
    let target = session
        .recovery_retry_target(params.message_id.as_deref())
        .map_err(rewind_error)?;
    session
        .validate_recovery_retry(state.sessions.store(), &target)
        .await
        .map_err(rewind_error)?;
    let input = retry_input_from_row(&state, &session, &target)
        .await
        .map_err(rewind_error)?;
    // Do not start a new archive once the daemon is shutting down. Everything
    // before the rewind is read-only, so returning here leaves the transcript
    // and pause state untouched.
    if state.shutdown.is_cancelled() {
        return Err(shutting_down_error());
    }
    let archived = session
        .rewind_to_message(state.sessions.store(), &target)
        .await
        .map_err(internal_error)?;
    // No pause has been resolved yet; restore only the rows if shutdown began
    // during the rewind.
    if state.shutdown.is_cancelled() {
        if let Err(restore_err) = session
            .restore_rewind(state.sessions.store(), &archived)
            .await
        {
            log::error!("关闭时恢复撤回消息失败: {restore_err:#}");
        }
        publish_conversation_snapshot(&state, &session).await;
        publish_upsert(&state, &session).await;
        return Err(shutting_down_error());
    }
    let recovered = match daemon::resolve_recovery_pause(&state, &session).await {
        Ok(recovered) => recovered,
        Err(error) => {
            // Rewind already archived the rows; restore them before reporting
            // so a failed resolution leaves the transcript and pause intact.
            if let Err(restore_err) = session
                .restore_rewind(state.sessions.store(), &archived)
                .await
            {
                log::error!("解除恢复暂停失败后恢复撤回消息失败: {restore_err:#}");
            }
            publish_conversation_snapshot(&state, &session).await;
            publish_upsert(&state, &session).await;
            return Err(internal_error(error));
        }
    };
    log::info!(
        "WebUI 会话撤回并重发: 会话={} 原消息={} 归档消息数={} 恢复暂停={}",
        session.id,
        target.id,
        archived.len(),
        recovered.resolved,
    );
    publish_conversation_snapshot(&state, &session).await;
    session.set_clarify_available(true);
    let text = input.text.clone();
    let attachments = input.attachments.clone();
    let (events, rx) = crate::turn::turn_events();
    let cancel = CancellationToken::new();
    // The rewind already happened, so finish either by resending or by fully
    // rolling back. If shutdown began while the snapshot was being published,
    // restore the archived rows and pause instead of starting a new turn.
    if state.shutdown.is_cancelled() {
        if let Err(restore_err) = session
            .restore_rewind(state.sessions.store(), &archived)
            .await
        {
            log::error!("关闭时恢复撤回消息失败: {restore_err:#}");
        }
        if let Err(rollback_err) =
            daemon::rollback_recovery_pause(&state, &session, &recovered).await
        {
            log::error!("关闭时回滚恢复暂停失败: {rollback_err:#}");
        }
        publish_conversation_snapshot(&state, &session).await;
        publish_upsert(&state, &session).await;
        return Err(shutting_down_error());
    }
    let outcome = match daemon::submit_turn_with_delivery(
        state.clone(),
        session.clone(),
        input,
        cancel,
        events,
        PromptKind::User,
        QueuePlacement::Back,
        params.submission_id,
        DeliveryMode::Queue,
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(error) => {
            // The resend never reached the queue: put the archived rows and the
            // recovery pause/unknown admission back so a failed retry leaves
            // the transcript and session state exactly as they were.
            if let Err(restore_err) = session
                .restore_rewind(state.sessions.store(), &archived)
                .await
            {
                log::error!("重发提交失败后恢复撤回消息失败: {restore_err:#}");
            }
            if let Err(rollback_err) =
                daemon::rollback_recovery_pause(&state, &session, &recovered).await
            {
                log::error!("重发提交失败后回滚恢复暂停失败: {rollback_err:#}");
            }
            publish_conversation_snapshot(&state, &session).await;
            publish_upsert(&state, &session).await;
            return Err(GatewayError {
                code: "submit_failed".to_string(),
                message: error,
                details: None,
                retryable: Some(true),
            });
        }
    };
    if !outcome.steered {
        spawn_turn_bridge(state.clone(), session.clone(), text, attachments, false, rx);
    }
    if outcome.queued {
        state
            .webui
            .publish_event(
                &session.id,
                ConversationEvent::QueueUpdated {
                    queue: view::queue_items(&session),
                },
            )
            .await;
        publish_upsert(&state, &session).await;
    } else if outcome.steered {
        publish_upsert(&state, &session).await;
    }
    to_json(ConversationSendResult {
        queued: outcome.queued,
        steered: outcome.steered,
        position: outcome.queued.then_some(outcome.position),
        admission_id: outcome.admission_id,
        turn_id: outcome.turn_id,
        paused: outcome.paused,
    })
}

async fn interrupt_conversation(
    state: &Arc<AppState>,
    params: Value,
) -> Result<Value, GatewayError> {
    let params: ConversationIdParams = parse_params(params)?;
    let session = require_conversation(state, &params.id).await?;
    let outcome = session.interrupt(None);
    let (ok, code, message) = match outcome {
        InterruptOutcome::Interrupted { .. } => {
            let killed = state.processes.kill_session(&session.id).await;
            let subagents = state.subagents.cancel_session(&session.id).await;
            let message = if killed + subagents > 0 {
                Some(format!(
                    "已停止回合（终止 {killed} 个进程，取消 {subagents} 个子代理）"
                ))
            } else {
                None
            };
            (true, None, message)
        }
        InterruptOutcome::ReviewCancelled { .. } => {
            (true, None, Some("已取消后台自审".to_string()))
        }
        InterruptOutcome::Starting => (
            false,
            Some("starting".to_string()),
            Some("回合正在启动，请稍后重试".to_string()),
        ),
        InterruptOutcome::Stale { .. } | InterruptOutcome::NotRunning => (
            false,
            Some("not_running".to_string()),
            Some("当前没有运行中的回合".to_string()),
        ),
    };
    if ok {
        log::info!("WebUI 会话中断请求: 会话={} 结果={:?}", session.id, outcome);
    }
    to_json(ConversationInterruptResult { ok, code, message })
}

async fn clarify_answer(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: ConversationClarifyAnswerParams = parse_params(params)?;
    if params.values.len() > MAX_CLARIFY_VALUES
        || params
            .values
            .iter()
            .any(|value| value.len() > MAX_CLARIFY_VALUE_BYTES)
    {
        return Err(gateway_error("invalid_params", "澄清答案过长或数量过多"));
    }
    let session = require_conversation(state, &params.id).await?;
    session
        .answer_clarify(&params.clarify_id, params.values)
        .map_err(|message| GatewayError {
            code: "invalid_state".to_string(),
            message,
            details: None,
            retryable: None,
        })?;
    to_json(OkResult { ok: true })
}

async fn set_model(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: ConversationModelSetParams = parse_params(params)?;
    let model = params.model.trim();
    if model.is_empty() {
        return Err(gateway_error("invalid_params", "模型名不能为空"));
    }
    if model.len() > 256 {
        return Err(gateway_error("invalid_params", "模型名过长"));
    }
    let session = require_conversation(state, &params.id).await?;
    session
        .set_model(state.sessions.store(), model)
        .await
        .map_err(internal_error)?;
    daemon::refresh_system_prompt(state, &session)
        .await
        .map_err(internal_error)?;
    let conversation = publish_upsert_with_meta(state, &session)
        .await
        .map_err(internal_error)?;
    to_json(ConversationModelSetResult { conversation })
}

async fn set_reasoning(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: ConversationReasoningSetParams = parse_params(params)?;
    let session = require_conversation(state, &params.id).await?;
    session
        .set_reasoning_effort(state.sessions.store(), Some(params.reasoning))
        .await
        .map_err(internal_error)?;
    publish_upsert(state, &session).await;
    to_json(ConversationReasoningSetResult {
        settings: crate::webui::protocol::ConversationSettings {
            reasoning: params.reasoning,
        },
    })
}

async fn compact_conversation(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: ConversationIdParams = parse_params(params)?;
    let session = require_conversation(state, &params.id).await?;
    let (events, rx) = crate::turn::turn_events();
    log::info!("WebUI 请求压缩会话: 会话={}", session.id);
    let turn_id = crate::compression::start_compaction(state.clone(), session.clone(), events)
        .await
        .map_err(|error| GatewayError {
            code: "compact_failed".to_string(),
            message: format!("{error:#}"),
            details: None,
            retryable: None,
        })?;
    spawn_compaction_bridge(state.clone(), session.clone(), rx);
    publish_upsert(state, &session).await;
    to_json(ConversationCompactResult { ok: true, turn_id })
}

async fn remove_queue_item(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: QueueRemoveParams = parse_params(params)?;
    let session = require_conversation(state, &params.id).await?;
    let ok = match session.remove_queued(&params.item_id) {
        Some((index, prompt)) => {
            let cancelled = state
                .sessions
                .store()
                .cancel_admission(&prompt.admission_id, "user cancelled")
                .await
                .map_err(internal_error)?;
            if cancelled {
                daemon::start_next_queued(state, &session);
                true
            } else {
                session.restore_queued_at(index, prompt);
                false
            }
        }
        None => false,
    };
    state
        .webui
        .publish_event(
            &session.id,
            ConversationEvent::QueueUpdated {
                queue: view::queue_items(&session),
            },
        )
        .await;
    publish_upsert(state, &session).await;
    to_json(OkResult { ok })
}

async fn remove_pending_steer(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: SteerRemoveParams = parse_params(params)?;
    let session = require_conversation(state, &params.id).await?;
    let ok = match session.remove_steer(&params.item_id) {
        Some(item) => {
            if let Some(admission_id) = item.admission_id.as_deref() {
                let cancelled = state
                    .sessions
                    .store()
                    .cancel_admission(admission_id, "user cancelled")
                    .await
                    .map_err(internal_error)?;
                if cancelled {
                    crate::turn_loop::admission::delete_queue_images(
                        &state.paths,
                        &session.id,
                        admission_id,
                    );
                }
                cancelled
            } else {
                false
            }
        }
        None => false,
    };
    state
        .webui
        .publish_event(
            &session.id,
            ConversationEvent::SteerUpdated {
                steers: view::steer_items(&session),
            },
        )
        .await;
    publish_upsert(state, &session).await;
    to_json(OkResult { ok })
}

async fn clear_queue(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: ConversationIdParams = parse_params(params)?;
    let session = require_conversation(state, &params.id).await?;
    let prompts = session.clear_queue();
    for (index, prompt) in prompts.into_iter().enumerate() {
        let cancelled = state
            .sessions
            .store()
            .cancel_admission(&prompt.admission_id, "queue cleared")
            .await
            .map_err(internal_error)?;
        if !cancelled {
            session.restore_queued_at(index, prompt);
        }
    }
    state
        .webui
        .publish_event(
            &session.id,
            ConversationEvent::QueueUpdated {
                queue: view::queue_items(&session),
            },
        )
        .await;
    publish_upsert(state, &session).await;
    to_json(OkResult { ok: true })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::ws::Message;
    use flate2::read::GzDecoder;
    use std::io::Read;
    use tokio::sync::broadcast::error::RecvError;

    use crate::webui::protocol::{CAP_WS_DELTA_SUBSCRIBE, CAP_WS_GZIP, WS_BINARY_GZIP_TAG};

    fn sample_frame(repeats: usize) -> String {
        let mut frame = String::from("{\"type\":\"res\",\"id\":\"1\",\"ok\":true,\"payload\":[");
        for index in 0..repeats {
            if index > 0 {
                frame.push(',');
            }
            frame.push_str(&format!(
                "{{\"content\":\"第 {index} 条消息：重复的字段名、标点和表格文本让 JSON 更容易压缩\"}}"
            ));
        }
        frame.push_str("]}");
        frame
    }

    #[tokio::test]
    async fn large_frames_are_gzipped_when_client_negotiates_ws_gzip() {
        let frame = sample_frame(400);
        assert!(frame.len() >= WS_GZIP_THRESHOLD_BYTES, "{}", frame.len());
        let payload = compressed_payload(&frame, true).expect("large frame should compress");
        assert_eq!(payload[0], WS_BINARY_GZIP_TAG);
        assert!(payload.len() < frame.len());
        let mut decoded = String::new();
        GzDecoder::new(&payload[1..])
            .read_to_string(&mut decoded)
            .expect("gzip payload must decode");
        assert_eq!(decoded, frame);

        let Message::Binary(bytes) = outbound_message(Arc::from(frame), true)
            .await
            .expect("outbound frame")
        else {
            panic!("negotiated large frame must be sent as a binary message");
        };
        assert_eq!(&bytes[..], payload.as_slice());
    }

    #[tokio::test]
    async fn frames_stay_text_without_negotiated_capability_or_below_threshold() {
        let large = sample_frame(400);
        assert!(compressed_payload(&large, false).is_none());
        assert!(matches!(
            outbound_message(Arc::from(large), false).await,
            Some(Message::Text(_))
        ));

        let small = "{\"type\":\"res\",\"id\":\"1\",\"ok\":true}".to_string();
        assert!(small.len() < WS_GZIP_THRESHOLD_BYTES);
        assert!(compressed_payload(&small, true).is_none());
        assert!(matches!(
            outbound_message(Arc::from(small), true).await,
            Some(Message::Text(_))
        ));
    }

    #[test]
    fn connect_caps_enable_ws_gzip_and_delta_subscribe() {
        assert!(connect_supports_cap(
            &json!({ "caps": [CAP_WS_GZIP] }),
            CAP_WS_GZIP
        ));
        assert!(connect_supports_cap(
            &json!({ "caps": ["other", CAP_WS_GZIP] }),
            CAP_WS_GZIP
        ));
        assert!(!connect_supports_cap(&json!({ "caps": [] }), CAP_WS_GZIP));
        assert!(!connect_supports_cap(
            &json!({ "caps": ["other"] }),
            CAP_WS_GZIP
        ));
        assert!(!connect_supports_cap(&json!({}), CAP_WS_GZIP));

        assert!(connect_supports_cap(
            &json!({ "caps": [CAP_WS_DELTA_SUBSCRIBE] }),
            CAP_WS_DELTA_SUBSCRIBE
        ));
        assert!(connect_supports_cap(
            &json!({ "caps": ["other", CAP_WS_DELTA_SUBSCRIBE] }),
            CAP_WS_DELTA_SUBSCRIBE
        ));
        assert!(!connect_supports_cap(
            &json!({ "caps": [CAP_WS_GZIP] }),
            CAP_WS_DELTA_SUBSCRIBE
        ));
        assert!(!connect_supports_cap(
            &json!({ "caps": [CAP_WS_DELTA_SUBSCRIBE] }),
            CAP_WS_GZIP
        ));
        assert!(!connect_supports_cap(&json!({}), CAP_WS_DELTA_SUBSCRIBE));
    }

    #[tokio::test]
    async fn lagged_broadcast_clears_subscriptions_and_builds_resync_frame() {
        let (sender, mut receiver) = tokio::sync::broadcast::channel::<u8>(2);
        for value in 0..3 {
            let _ = sender.send(value);
        }
        let missed = match receiver.recv().await {
            Err(RecvError::Lagged(missed)) => missed,
            other => panic!("expected a lagged receiver, got {other:?}"),
        };
        assert!(missed >= 1);
        let mut conn = ConnState::default();
        conn.subscriptions.insert("conversation-1".to_string(), 7);
        let frame = resync_required_frame(&mut conn, missed);
        assert!(conn.subscriptions.is_empty());
        assert_eq!(frame.event, "resync_required");
        assert_eq!(frame.payload.expect("resync payload")["missed"], missed);
        assert!(EVENTS.contains(&"resync_required"));
    }

    #[test]
    fn methods_list_matches_dispatch_arms() {
        let source = include_str!("mod.rs");
        let start = source
            .find("pub(crate) async fn handle_request")
            .expect("handle_request present");
        let rest = &source[start..];
        let end = rest
            .find("\npub(crate) async fn publish_upsert_with_meta")
            .expect("handle_request end marker");
        let mut routed = std::collections::BTreeSet::new();
        for line in rest[..end].lines() {
            let Some(rest) = line.strip_prefix("        \"") else {
                continue;
            };
            let Some((method, after)) = rest.split_once('"') else {
                continue;
            };
            if after.trim_start().starts_with("=>") {
                routed.insert(method.to_string());
            }
        }
        let listed: std::collections::BTreeSet<String> =
            METHODS.iter().map(|method| (*method).to_string()).collect();
        assert_eq!(routed, listed, "METHODS and handler arms drifted");
        for method in ASYNC_METHODS {
            assert!(
                METHODS.contains(method),
                "async method {method} is missing from METHODS"
            );
        }
        assert!(ASYNC_METHODS.contains(&"conversation.retry"));
    }
}
