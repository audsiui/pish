use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::ws::{Message, WebSocket};
use flate2::Compression;
use flate2::write::GzEncoder;
use futures::stream::SplitSink;
use futures::{SinkExt, StreamExt};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::broadcast::Receiver;
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::attachments::StoredFile;
use crate::channel::{ChannelKind, ChannelRoute};
use crate::cron::service::CronTrigger;
use crate::daemon::{self, AppState};
use crate::session::{
    DeliveryMode, InterruptOutcome, PromptKind, QueuePlacement, Session, retryable_text,
};
use crate::store::{MessageRow, SearchOptions, SearchSort};
use crate::turn::{ImageData, TurnEvent, TurnInput};
use crate::webui::hub::HubBroadcast;
use crate::webui::protocol::{
    AssistantActivity, BackgroundProcessInfo, CAP_WS_DELTA_SUBSCRIBE, CAP_WS_GZIP, ClarifyReason,
    ConnectParams, ConversationClarifyAnswerParams, ConversationCompactResult,
    ConversationDiscardResult, ConversationEvent, ConversationGetResult, ConversationHistoryParams,
    ConversationHistoryResult, ConversationIdParams, ConversationInterruptResult,
    ConversationModelSetParams, ConversationModelSetResult, ConversationReasoningSetParams,
    ConversationReasoningSetResult, ConversationRetryParams, ConversationRewindParams,
    ConversationRewindResult, ConversationSendParams, ConversationSendResult,
    ConversationSubscribeParams, ConversationSubscribeResult, ConversationsCreateResult,
    ConversationsListParams, ConversationsListResult, ConversationsRenameParams,
    ConversationsRenameResult, ConversationsSearchParams, ConversationsSearchResult,
    CronJobActionParams, CronListResult, CronRunDetailResult, CronRunGetParams, CronRunsListParams,
    CronRunsListResult, EventFrame, EventFrameType, GatewayError, GatewayFeatures, GatewayPolicy,
    HelloAuth, HelloOk, HelloOkType, HelloSnapshot, MemoryEntryDeleteParams, MemoryEntryGetParams,
    MemoryEntrySaveParams, MemorySaveParams, ModelsListResult, NoticeTone,
    NotificationMarkReadParams, NotificationsListParams, NotificationsListResult, OkResult,
    PROTOCOL_VERSION, PendingClarify, PresetActivateParams, PresetDeleteParams, PresetGetParams,
    PresetSaveParams, ProcessActionParams, ProcessEntryResult, ProcessLogParams, ProcessLogResult,
    ProcessWriteParams, ProcessesListParams, ProcessesListResult, QueueRemoveParams, RequestFrame,
    ResponseFrame, ResponseFrameType, RuntimeActionParams, RuntimeLogsParams, RuntimeRestartResult,
    RuntimeUpdateCheckResult, RuntimeUpdateResult, SearchHit, SendDelivery, ServerInfo,
    SettingsUpdateParams, SkillCreateParams, SkillDeleteParams, SkillFileParams, SkillGetParams,
    SkillSaveParams, SkillsListResult, SteerRemoveParams, SubagentDetailResult, SubagentGetParams,
    SubagentsListParams, SubagentsListResult, SystemMessage, ToolStatus, UsageInfo,
    WS_BINARY_GZIP_TAG,
};
use crate::webui::view;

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

pub(crate) async fn handle_socket(socket: WebSocket, app: Arc<AppState>) {
    let (mut sink, mut incoming) = socket.split();
    log::debug!("WebUI WebSocket 已连接");
    let mut hub_rx = app.webui.subscribe_broadcast();
    let mut connected = false;
    let mut compress = false;
    let mut conn = ConnState::default();
    let mut inflight = tokio::task::JoinSet::new();
    let mut tick = tokio::time::interval(Duration::from_millis(TICK_INTERVAL_MS));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = app.shutdown.cancelled() => break,
            frame = incoming.next() => {
                let Some(Ok(message)) = frame else {
                    break;
                };
                match message {
                    Message::Text(text) => {
                        let parsed = if text.len() as u64 > MAX_PAYLOAD_BYTES {
                            Err(gateway_error(
                                "payload_too_large",
                                format!("请求超过 {MAX_PAYLOAD_BYTES} 字节上限"),
                            ))
                        } else {
                            serde_json::from_str::<RequestFrame>(text.as_str()).map_err(|err| {
                                gateway_error("invalid_frame", format!("无效的请求帧: {err}"))
                            })
                        };
                        let response = match parsed {
                            Ok(frame) => {
                                let RequestFrame { id, method, params, .. } = frame;
                                let params = params.unwrap_or(Value::Null);
                                if method == "connect" {
                                    let supports_gzip =
                                        connect_supports_cap(&params, CAP_WS_GZIP);
                                    let supports_delta =
                                        connect_supports_cap(&params, CAP_WS_DELTA_SUBSCRIBE);
                                    let result = if connected {
                                        Err(gateway_error("already_connected", "连接已完成握手"))
                                    } else {
                                        match handle_connect(&app, params).await {
                                            Ok(payload) => {
                                                connected = true;
                                                compress = supports_gzip;
                                                conn.delta_subscribe = supports_delta;
                                                log::info!("WebUI WebSocket 握手成功");
                                                Ok(payload)
                                            }
                                            Err(error) => {
                                                log::warn!(
                                                    "WebUI WebSocket 握手失败: 代码={} 消息={}",
                                                    error.code,
                                                    error.message
                                                );
                                                Err(error)
                                            }
                                        }
                                    };
                                    response_frame(id, result)
                                } else if !connected {
                                    response_frame(
                                        id,
                                        Err(gateway_error("not_connected", "请先发送 connect 握手")),
                                    )
                                } else if ASYNC_METHODS.contains(&method.as_str()) {
                                    if inflight.len() >= MAX_INFLIGHT_ASYNC {
                                        let response = response_frame(
                                            id,
                                            Err(gateway_error(
                                                "busy",
                                                "请求过多，请稍后再试",
                                            )),
                                        );
                                        if !send_frame(&mut sink, &response, compress).await {
                                            break;
                                        }
                                        continue;
                                    }
                                    let state = app.clone();
                                    inflight.spawn(async move {
                                        let mut scratch = ConnState::default();
                                        let result =
                                            handle_request(&state, &mut scratch, &method, params)
                                                .await;
                                        if let Err(err) = &result {
                                            log::warn!(
                                                "WebUI 请求失败: 方法={method} 代码={} 消息={}",
                                                err.code,
                                                err.message
                                            );
                                        }
                                        response_frame(id, result)
                                    });
                                    continue;
                                } else {
                                    let result =
                                        handle_request(&app, &mut conn, &method, params).await;
                                    if let Err(err) = &result {
                                        log::warn!(
                                            "WebUI 请求失败: 方法={method} 代码={} 消息={}",
                                            err.code,
                                            err.message
                                        );
                                    }
                                    response_frame(id, result)
                                }
                            }
                            Err(error) => ResponseFrame {
                                kind: ResponseFrameType::Res,
                                id: String::new(),
                                ok: false,
                                payload: None,
                                error: Some(error),
                            },
                        };
                        if !send_frame(&mut sink, &response, compress).await {
                            break;
                        }
                    }
                    Message::Ping(data) => {
                        if !send_outbound(&mut sink, Message::Pong(data)).await {
                            break;
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            event = hub_rx.recv() => {
                if !connected {
                    continue;
                }
                match event {
                    Ok(HubBroadcast::Upsert { conversation }) => {
                        let frame = EventFrame {
                            kind: EventFrameType::Event,
                            event: "conversation.upsert".to_string(),
                            payload: Some(json!({ "conversation": conversation })),
                            seq: None,
                        };
                        if !send_frame(&mut sink, &frame, compress).await {
                            break;
                        }
                    }
                    Ok(HubBroadcast::Notification {
                        notification,
                        unread_count,
                    }) => {
                        let frame = EventFrame {
                            kind: EventFrameType::Event,
                            event: "notification.created".to_string(),
                            payload: Some(json!({
                                "notification": notification,
                                "unreadCount": unread_count
                            })),
                            seq: None,
                        };
                        if !send_frame(&mut sink, &frame, compress).await {
                            break;
                        }
                    }
                    Ok(HubBroadcast::Removed { id }) => {
                        conn.subscriptions.remove(&id);
                        let frame = EventFrame {
                            kind: EventFrameType::Event,
                            event: "conversation.removed".to_string(),
                            payload: Some(json!({ "id": id })),
                            seq: None,
                        };
                        if !send_frame(&mut sink, &frame, compress).await {
                            break;
                        }
                    }
                    Ok(HubBroadcast::Conversation {
                        conversation_id,
                        seq,
                        frame_json,
                    }) => {
                        let Some(last_seq) = conn.subscriptions.get_mut(&conversation_id) else {
                            continue;
                        };
                        if seq <= *last_seq {
                            continue;
                        }
                        *last_seq = seq;
                        if !send_text_frame(&mut sink, &frame_json, compress).await {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(missed)) => {
                        log::warn!("WebUI 事件广播落后，丢弃 {missed} 条；通知客户端重新同步");
                        let frame = resync_required_frame(&mut conn, missed);
                        if !send_frame(&mut sink, &frame, compress).await {
                            break;
                        }
                    }
                    Err(RecvError::Closed) => break,
                }
            }
            Some(joined) = inflight.join_next(), if !inflight.is_empty() => {
                match joined {
                    Ok(frame) => {
                        if !send_frame(&mut sink, &frame, compress).await {
                            break;
                        }
                    }
                    Err(err) => log::warn!("WebUI 异步请求任务失败: {err}"),
                }
            }
            _ = tick.tick() => {
                if connected {
                    let frame = EventFrame {
                        kind: EventFrameType::Event,
                        event: "tick".to_string(),
                        payload: Some(json!({ "ts": now_millis() })),
                        seq: None,
                    };
                    if !send_frame(&mut sink, &frame, compress).await {
                        break;
                    }
                }
            }
        }
    }
}

async fn send_frame<T: Serialize>(
    sink: &mut SplitSink<WebSocket, Message>,
    frame: &T,
    compress: bool,
) -> bool {
    let Ok(text) = serde_json::to_string(frame) else {
        return true;
    };
    send_outbound(sink, outbound_message(text, compress)).await
}

async fn send_outbound(sink: &mut SplitSink<WebSocket, Message>, message: Message) -> bool {
    match tokio::time::timeout(OUTBOUND_SEND_TIMEOUT, sink.send(message)).await {
        Ok(result) => result.is_ok(),
        Err(_) => {
            log::warn!("WebUI WebSocket 发送超时，断开慢消费者");
            false
        }
    }
}

async fn send_text_frame(
    sink: &mut SplitSink<WebSocket, Message>,
    text: &str,
    compress: bool,
) -> bool {
    match compressed_payload(text, compress) {
        Some(payload) => send_outbound(sink, Message::Binary(payload.into())).await,
        None => send_outbound(sink, Message::Text(text.to_owned().into())).await,
    }
}

fn resync_required_frame(conn: &mut ConnState, missed: u64) -> EventFrame {
    conn.subscriptions.clear();
    EventFrame {
        kind: EventFrameType::Event,
        event: "resync_required".to_string(),
        payload: Some(json!({ "missed": missed })),
        seq: None,
    }
}

fn outbound_message(text: String, compress: bool) -> Message {
    match compressed_payload(&text, compress) {
        Some(payload) => Message::Binary(payload.into()),
        None => Message::Text(text.into()),
    }
}

/// Returns `None` when the frame should stay plain text.
fn compressed_payload(text: &str, compress: bool) -> Option<Vec<u8>> {
    if !compress || text.len() < WS_GZIP_THRESHOLD_BYTES {
        return None;
    }
    let payload = vec![WS_BINARY_GZIP_TAG];
    let mut encoder = GzEncoder::new(payload, Compression::default());
    encoder.write_all(text.as_bytes()).ok()?;
    let payload = encoder.finish().ok()?;
    (payload.len() < text.len()).then_some(payload)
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

fn now_iso() -> String {
    chrono::Local::now().to_rfc3339()
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

async fn require_conversation(state: &AppState, id: &str) -> Result<Arc<Session>, GatewayError> {
    let session = state.sessions.resume(id).await.map_err(|_| not_found(id))?;
    let info = session.info();
    if info.channel != "webui" || info.kind == "cron" {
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

async fn publish_upsert(state: &AppState, session: &Arc<Session>) {
    let info = session.info();
    if !crate::channel::is_webui_conversation(&info.channel, &info.kind) {
        return;
    }
    if let Ok(meta) = view::conversation_meta(state, session).await {
        state.webui.publish_upsert(meta);
    }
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
    let conversation = view::conversation_meta(state, &session)
        .await
        .map_err(internal_error)?;
    log::info!("WebUI 会话已创建: 会话={}", session.id);
    state.webui.publish_upsert(conversation.clone());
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
    let conversation = view::conversation_meta(state, &session)
        .await
        .map_err(internal_error)?;
    state.webui.publish_upsert(conversation.clone());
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
        info.channel == "webui" && info.kind != "cron"
    } else {
        state
            .sessions
            .store()
            .get_session(&params.id)
            .await
            .map_err(internal_error)?
            .is_some_and(|row| row.channel == "webui" && row.kind != "cron")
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
            state
                .cron
                .trigger_tx
                .send(CronTrigger {
                    job_id: job.id.clone(),
                    prompt: None,
                    source: "webui".to_string(),
                })
                .map_err(|_| gateway_error("cron_failed", "计划任务调度器不可用"))?;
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
    let text = if text.is_empty() {
        "请查看附件".to_string()
    } else {
        text
    };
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

async fn publish_conversation_snapshot(state: &AppState, session: &Arc<Session>) {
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

/// Rebuild the model-facing input for a rewound user row. Uploaded attachments
/// are refreshed from their sidecars; images come from the replay copy saved by
/// the original turn, falling back to the upload bytes for legacy rows.
fn retry_input_from_row(
    state: &AppState,
    session: &Session,
    row: &MessageRow,
) -> std::result::Result<TurnInput, String> {
    let files = crate::attachments::parse_stored_files(row.files_json.as_deref());
    let stored_images_json = row
        .attachments_json
        .as_deref()
        .map(str::trim)
        .filter(|json| !json.is_empty() && *json != "[]");
    let mut images = match stored_images_json {
        Some(json) => {
            crate::attachments::load_images(&state.paths.attachments, &session.id, Some(json))
                .map_err(|err| format!("原消息的图片附件无法读取: {err:#}"))?
        }
        None => Vec::new(),
    };
    let mut attachments = Vec::with_capacity(files.len());
    for file in files {
        let stored = match crate::attachments::load_upload_meta(&state.paths, &session.id, &file.id)
        {
            Ok(meta) => meta,
            Err(_) => file,
        };
        if stored_images_json.is_none() && stored.is_image() {
            let (meta, data) =
                crate::attachments::load_upload(&state.paths, &session.id, &stored.id)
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
            session_id: session.id.clone(),
        }),
        origin_message_id: None,
        clarify: true,
    })
}

async fn rewind_conversation(state: &Arc<AppState>, params: Value) -> Result<Value, GatewayError> {
    let params: ConversationRewindParams = parse_params(params)?;
    let session = require_conversation(state, &params.id).await?;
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
    let params: ConversationRetryParams = parse_params(params)?;
    let session = require_conversation(state, &params.id).await?;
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
        .rewind_target(params.message_id.as_deref(), None)
        .map_err(rewind_error)?;
    let input = retry_input_from_row(state, &session, &target).map_err(rewind_error)?;
    let archived = session
        .rewind_to_message(state.sessions.store(), &target)
        .await
        .map_err(internal_error)?;
    log::info!(
        "WebUI 会话撤回并重发: 会话={} 原消息={} 归档消息数={}",
        session.id,
        target.id,
        archived.len(),
    );
    publish_conversation_snapshot(state, &session).await;
    session.set_clarify_available(true);
    let text = input.text.clone();
    let attachments = input.attachments.clone();
    let (events, rx) = crate::turn::turn_events();
    let cancel = CancellationToken::new();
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
            // The resend never reached the queue: put the archived rows back so
            // a failed retry leaves the transcript exactly as it was.
            if let Err(restore_err) = session
                .restore_rewind(state.sessions.store(), &archived)
                .await
            {
                log::error!("重发提交失败后恢复撤回消息失败: {restore_err:#}");
            }
            publish_conversation_snapshot(state, &session).await;
            publish_upsert(state, &session).await;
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

async fn interrupt_conversation(
    state: &Arc<AppState>,
    params: Value,
) -> Result<Value, GatewayError> {
    let params: ConversationIdParams = parse_params(params)?;
    let session = require_conversation(state, &params.id).await?;
    let outcome = session.interrupt(None);
    let (ok, message) = match outcome {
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
            (true, message)
        }
        InterruptOutcome::ReviewCancelled { .. } => (true, Some("已取消后台自审".to_string())),
        InterruptOutcome::Starting => (false, Some("回合正在启动，请稍后重试".to_string())),
        InterruptOutcome::Stale { .. } | InterruptOutcome::NotRunning => {
            (false, Some("当前没有运行中的回合".to_string()))
        }
    };
    if ok {
        log::info!("WebUI 会话中断请求: 会话={} 结果={:?}", session.id, outcome);
        publish_upsert(state, &session).await;
    }
    to_json(ConversationInterruptResult { ok, message })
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
    let conversation = view::conversation_meta(state, &session)
        .await
        .map_err(internal_error)?;
    state.webui.publish_upsert(conversation.clone());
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

pub(crate) fn spawn_turn_bridge(
    state: Arc<AppState>,
    session: Arc<Session>,
    user_text: String,
    attachments: Vec<StoredFile>,
    notice: bool,
    rx: Receiver<TurnEvent>,
) {
    let info = session.info();
    if !crate::channel::is_webui_conversation(&info.channel, &info.kind) {
        // Dropping the receiver is safe: turn events are best-effort broadcast
        // emissions and a cron/other-channel session has no WebUI live surface.
        drop(rx);
        return;
    }
    tokio::spawn(async move {
        run_turn_bridge(state, session, user_text, attachments, notice, rx).await;
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingDeltaKind {
    Text,
    Reasoning,
}

const DELTA_FLUSH_INTERVAL: Duration = Duration::from_millis(50);

async fn flush_bridge_delta(
    state: &AppState,
    session_id: &str,
    message_id: Option<&str>,
    kind: Option<PendingDeltaKind>,
    buffer: &mut String,
) {
    let Some(kind) = kind else {
        buffer.clear();
        return;
    };
    if buffer.is_empty() {
        return;
    }
    let delta = std::mem::take(buffer);
    let Some(message_id) = message_id else {
        return;
    };
    let event = match kind {
        PendingDeltaKind::Text => ConversationEvent::TextDelta {
            message_id: message_id.to_string(),
            delta,
        },
        PendingDeltaKind::Reasoning => ConversationEvent::ReasoningDelta {
            message_id: message_id.to_string(),
            delta,
        },
    };
    state.webui.publish_event(session_id, event).await;
}

async fn publish_activity(
    state: &AppState,
    session_id: &str,
    message_id: &str,
    activity: Option<AssistantActivity>,
) {
    state
        .webui
        .publish_event(
            session_id,
            ConversationEvent::Activity {
                message_id: message_id.to_string(),
                activity,
            },
        )
        .await;
}

async fn publish_context_usage(state: &AppState, session: &Arc<Session>) {
    let context_usage = view::context_usage_info(state, session);
    state
        .webui
        .publish_event(
            &session.id,
            ConversationEvent::ContextUsage { context_usage },
        )
        .await;
}

async fn run_turn_bridge(
    state: Arc<AppState>,
    session: Arc<Session>,
    user_text: String,
    attachments: Vec<StoredFile>,
    notice: bool,
    mut rx: Receiver<TurnEvent>,
) {
    let mut assistant_message_id: Option<String> = None;
    let mut started = false;
    let mut current_turn_id: Option<String> = None;
    let mut assistant_seq: u32 = 0;
    let mut assistant_boundary = false;
    let mut pending_kind: Option<PendingDeltaKind> = None;
    let mut pending_buffer = String::new();
    let mut flush_at: Option<tokio::time::Instant> = None;
    let mut running_tools: HashSet<String> = HashSet::new();
    let mut compaction_issue_notified = false;

    loop {
        let received = if let Some(deadline) = flush_at {
            tokio::select! {
                biased;
                _ = tokio::time::sleep_until(deadline) => {
                    let kind = pending_kind.take();
                    flush_bridge_delta(
                        &state,
                        &session.id,
                        assistant_message_id.as_deref(),
                        kind,
                        &mut pending_buffer,
                    )
                    .await;
                    flush_at = None;
                    continue;
                }
                received = rx.recv() => received,
            }
        } else {
            rx.recv().await
        };
        let event = match received {
            Ok(event) => event,
            Err(RecvError::Lagged(missed)) => {
                log::warn!(
                    "WebUI 回合事件流落后 {}（会话 {}），丢失 {missed} 条事件",
                    "turn",
                    session.id
                );
                continue;
            }
            Err(RecvError::Closed) => {
                let kind = pending_kind.take();
                flush_bridge_delta(
                    &state,
                    &session.id,
                    assistant_message_id.as_deref(),
                    kind,
                    &mut pending_buffer,
                )
                .await;
                break;
            }
        };

        if started
            && assistant_boundary
            && matches!(
                &event,
                TurnEvent::Step { .. }
                    | TurnEvent::ModelWaiting { .. }
                    | TurnEvent::Text { .. }
                    | TurnEvent::Reasoning { .. }
                    | TurnEvent::ToolStarted { .. }
                    | TurnEvent::ToolCompleted { .. }
                    | TurnEvent::ClarifyRequested { .. }
                    | TurnEvent::FileSent { .. }
                    | TurnEvent::Usage { .. }
            )
            && let Some(turn_id) = current_turn_id.clone()
        {
            assistant_seq += 1;
            let message_id = format!("turn-{turn_id}-{assistant_seq}");
            assistant_message_id = Some(message_id.clone());
            assistant_boundary = false;
            state
                .webui
                .publish_event(
                    &session.id,
                    ConversationEvent::AssistantStarted {
                        message_id,
                        turn_id,
                    },
                )
                .await;
        }
        if started {
            let kind = match &event {
                TurnEvent::Text { .. } => Some(PendingDeltaKind::Text),
                TurnEvent::Reasoning { .. } => Some(PendingDeltaKind::Reasoning),
                _ => None,
            };
            if let Some(kind) = kind {
                let delta = match &event {
                    TurnEvent::Text { text, .. } | TurnEvent::Reasoning { text, .. } => text,
                    _ => unreachable!(),
                };
                if pending_kind.is_some() && pending_kind != Some(kind) {
                    let old = pending_kind.take();
                    flush_bridge_delta(
                        &state,
                        &session.id,
                        assistant_message_id.as_deref(),
                        old,
                        &mut pending_buffer,
                    )
                    .await;
                    flush_at = None;
                }
                if pending_kind.is_none() {
                    pending_kind = Some(kind);
                }
                pending_buffer.push_str(delta);
                if flush_at.is_none() {
                    flush_at = Some(tokio::time::Instant::now() + DELTA_FLUSH_INTERVAL);
                }
                continue;
            }
        }
        if let Some(kind) = pending_kind.take() {
            flush_bridge_delta(
                &state,
                &session.id,
                assistant_message_id.as_deref(),
                Some(kind),
                &mut pending_buffer,
            )
            .await;
            flush_at = None;
        }

        match event {
            TurnEvent::Started {
                turn_id,
                admission_id,
            } => {
                let message_id = format!("turn-{turn_id}");
                assistant_message_id = Some(message_id.clone());
                current_turn_id = Some(turn_id.clone());
                started = true;
                running_tools.clear();
                compaction_issue_notified = false;
                state
                    .webui
                    .publish_event(
                        &session.id,
                        ConversationEvent::QueueUpdated {
                            queue: view::queue_items(&session),
                        },
                    )
                    .await;
                if notice {
                    let message = view::system_message(
                        format!("后台任务通知\n\n{user_text}"),
                        NoticeTone::Info,
                    );
                    state
                        .webui
                        .publish_event(&session.id, ConversationEvent::SystemMessage { message })
                        .await;
                } else {
                    let user_message_id = format!(
                        "user-{}",
                        admission_id.clone().unwrap_or_else(|| turn_id.clone())
                    );
                    let attachments = attachments
                        .iter()
                        .map(|file| view::attachment_info_from_file(&session.id, file))
                        .collect();
                    state
                        .webui
                        .publish_event(
                            &session.id,
                            ConversationEvent::UserMessage {
                                message: crate::webui::protocol::UserMessage {
                                    id: user_message_id,
                                    role: crate::webui::protocol::UserRole::User,
                                    text: user_text.clone(),
                                    at: now_iso(),
                                    attachments,
                                },
                            },
                        )
                        .await;
                }
                state
                    .webui
                    .publish_event(
                        &session.id,
                        ConversationEvent::AssistantStarted {
                            message_id: message_id.clone(),
                            turn_id: turn_id.clone(),
                        },
                    )
                    .await;
                publish_upsert(&state, &session).await;
            }
            TurnEvent::ModelWaiting { turn_id } if started => {
                let message_id = assistant_message_id
                    .clone()
                    .unwrap_or_else(|| format!("turn-{turn_id}"));
                publish_activity(
                    &state,
                    &session.id,
                    &message_id,
                    Some(AssistantActivity::Waiting {
                        started_at_ms: now_unix_ms(),
                    }),
                )
                .await;
                publish_context_usage(&state, &session).await;
            }
            TurnEvent::Retrying {
                turn_id,
                attempt,
                max_attempts,
                delay_ms,
                reason,
            } if started => {
                let message_id = assistant_message_id
                    .clone()
                    .unwrap_or_else(|| format!("turn-{turn_id}"));
                publish_activity(
                    &state,
                    &session.id,
                    &message_id,
                    Some(AssistantActivity::Retrying {
                        attempt,
                        max_attempts,
                        delay_ms,
                        reason,
                        started_at_ms: now_unix_ms(),
                    }),
                )
                .await;
            }
            TurnEvent::Compaction {
                turn_id,
                phase,
                status,
                before_tokens,
                after_tokens,
                attempt,
                max_attempts,
                error,
            } if started => {
                let message_id = assistant_message_id
                    .clone()
                    .unwrap_or_else(|| format!("turn-{turn_id}"));
                if status == "started" {
                    publish_activity(
                        &state,
                        &session.id,
                        &message_id,
                        Some(AssistantActivity::Compacting {
                            phase,
                            before_tokens,
                            attempt,
                            max_attempts,
                            started_at_ms: now_unix_ms(),
                        }),
                    )
                    .await;
                } else {
                    publish_activity(&state, &session.id, &message_id, None).await;
                    publish_context_usage(&state, &session).await;
                    let notice = match status.as_str() {
                        "completed" => Some((
                            NoticeTone::Info,
                            format!(
                                "上下文已压缩：{} → {} tokens",
                                format_thousands(before_tokens),
                                format_thousands(after_tokens)
                            ),
                            true,
                        )),
                        "pruned" => Some((
                            NoticeTone::Info,
                            format!(
                                "已归档较早的工具输出：{} → {} tokens",
                                format_thousands(before_tokens),
                                format_thousands(after_tokens)
                            ),
                            true,
                        )),
                        "timeout" => Some((
                            NoticeTone::Error,
                            format!(
                                "上下文压缩超时：{}",
                                error.unwrap_or_else(|| "请稍后重试".to_string())
                            ),
                            false,
                        )),
                        "failed" => Some((
                            NoticeTone::Error,
                            format!(
                                "上下文压缩失败：{}",
                                error.unwrap_or_else(|| "未知错误".to_string())
                            ),
                            false,
                        )),
                        "floor" => Some((
                            NoticeTone::Warn,
                            "系统提示与工具定义本身已超过阈值，压缩无法解决；建议新建会话"
                                .to_string(),
                            false,
                        )),
                        "blocked" | "limit" | "cooldown" => Some((
                            NoticeTone::Warn,
                            "上下文接近上限，但当前无法继续压缩；建议新建会话".to_string(),
                            false,
                        )),
                        _ => None,
                    };
                    if let Some((tone, text, always)) = notice
                        && (always || !compaction_issue_notified)
                    {
                        if !always {
                            compaction_issue_notified = true;
                        }
                        state
                            .webui
                            .publish_event(
                                &session.id,
                                ConversationEvent::Notice {
                                    message_id: message_id.clone(),
                                    tone,
                                    text,
                                },
                            )
                            .await;
                    }
                }
            }
            TurnEvent::Steered {
                messages: steered, ..
            } if started => {
                let rows = session.messages_snapshot();
                for item in steered {
                    let row = rows.iter().find(|row| row.id == item.id);
                    if item.notice {
                        let text = row
                            .map(|row| row.content.clone())
                            .unwrap_or(item.text.clone());
                        let message = view::system_message(
                            format!("后台任务通知\n\n{text}"),
                            NoticeTone::Info,
                        );
                        state
                            .webui
                            .publish_event(
                                &session.id,
                                ConversationEvent::SystemMessage { message },
                            )
                            .await;
                    } else {
                        let text = item
                            .text
                            .strip_prefix("[Steering instruction]\n")
                            .unwrap_or(item.text.as_str())
                            .to_string();
                        let attachments = row
                            .map(|row| view::user_attachments(row))
                            .unwrap_or_default();
                        let at = row
                            .map(|row| row.created_at.clone())
                            .unwrap_or_else(now_iso);
                        state
                            .webui
                            .publish_event(
                                &session.id,
                                ConversationEvent::UserMessage {
                                    message: crate::webui::protocol::UserMessage {
                                        id: item.id.clone(),
                                        role: crate::webui::protocol::UserRole::User,
                                        text,
                                        at,
                                        attachments,
                                    },
                                },
                            )
                            .await;
                    }
                }
                state
                    .webui
                    .publish_event(
                        &session.id,
                        ConversationEvent::SteerUpdated {
                            steers: view::steer_items(&session),
                        },
                    )
                    .await;
                assistant_boundary = true;
            }
            TurnEvent::MemoryRecalled { entries, .. } if started && !entries.is_empty() => {
                let message = view::system_message(
                    format!(
                        "自动召回记忆\n\n{}",
                        crate::memory_bank::format_recall_entries(&entries)
                    ),
                    NoticeTone::Info,
                );
                state
                    .webui
                    .publish_event(&session.id, ConversationEvent::SystemMessage { message })
                    .await;
            }
            TurnEvent::ToolStarted {
                turn_id,
                call_id,
                name,
                arguments,
                index,
                total,
            } if started && name != "clarify" => {
                let message_id = assistant_message_id
                    .clone()
                    .unwrap_or_else(|| format!("turn-{turn_id}"));
                running_tools.insert(call_id.clone());
                state
                    .webui
                    .publish_event(
                        &session.id,
                        ConversationEvent::ToolStarted {
                            message_id,
                            call_id,
                            name,
                            arguments,
                            index: index as u32,
                            total: total as u32,
                        },
                    )
                    .await;
            }
            TurnEvent::ToolCompleted {
                turn_id,
                call_id,
                name,
                status,
                duration_ms,
                preview: _,
                output,
                image,
            } if started && name != "clarify" => {
                let message_id = assistant_message_id
                    .clone()
                    .unwrap_or_else(|| format!("turn-{turn_id}"));
                running_tools.remove(&call_id);
                let ok = status == "ok";
                let status = if ok {
                    ToolStatus::Ok
                } else {
                    ToolStatus::Error
                };
                let attachments = if name == "view_image" {
                    image
                        .into_iter()
                        .map(|image| view::attachment_info_from_image(&session.id, &image))
                        .filter(|attachment| !attachment.url.is_empty())
                        .collect()
                } else {
                    Vec::new()
                };
                let todo_changed = ok && name == "todo_list";
                state
                    .webui
                    .publish_event(
                        &session.id,
                        ConversationEvent::ToolCompleted {
                            message_id: message_id.clone(),
                            call_id,
                            name,
                            status,
                            duration_ms,
                            attachments,
                            output,
                        },
                    )
                    .await;
                if running_tools.is_empty() {
                    publish_activity(
                        &state,
                        &session.id,
                        &message_id,
                        Some(AssistantActivity::Waiting {
                            started_at_ms: now_unix_ms(),
                        }),
                    )
                    .await;
                }
                publish_context_usage(&state, &session).await;
                if todo_changed {
                    publish_todos(&state, &session.id).await;
                }
            }
            TurnEvent::ClarifyRequested {
                clarify_id,
                question,
                choices,
                multi_select,
                index,
                total,
                ..
            } if started => {
                if let Some(message_id) = &assistant_message_id {
                    publish_activity(&state, &session.id, message_id, None).await;
                    state
                        .webui
                        .publish_event(
                            &session.id,
                            ConversationEvent::ClarifyRequested {
                                message_id: message_id.clone(),
                                clarify: PendingClarify {
                                    clarify_id,
                                    question,
                                    choices: view::clarify_choices_info(&choices),
                                    multi_select,
                                    index: index as u32 + 1,
                                    total: total as u32,
                                },
                            },
                        )
                        .await;
                }
            }
            TurnEvent::ClarifySettled {
                clarify_id,
                reason,
                detail,
            } if started => {
                state
                    .webui
                    .publish_event(
                        &session.id,
                        ConversationEvent::ClarifySettled {
                            clarify_id,
                            reason: ClarifyReason::parse(&reason),
                            detail,
                        },
                    )
                    .await;
            }
            TurnEvent::FileSent { turn_id, file } if started => {
                let message_id = assistant_message_id
                    .clone()
                    .unwrap_or_else(|| format!("turn-{turn_id}"));
                state
                    .webui
                    .publish_event(
                        &session.id,
                        ConversationEvent::AttachmentAdded {
                            message_id,
                            attachment: view::attachment_info_from_file(&session.id, &file),
                        },
                    )
                    .await;
            }
            TurnEvent::Usage {
                turn_id,
                usage,
                estimated_cost_usd,
            } if started => {
                let message_id = assistant_message_id
                    .clone()
                    .unwrap_or_else(|| format!("turn-{turn_id}"));
                state
                    .webui
                    .publish_event(
                        &session.id,
                        ConversationEvent::Usage {
                            message_id,
                            usage: UsageInfo {
                                prompt_tokens: usage.prompt_tokens,
                                completion_tokens: usage.completion_tokens,
                                total_tokens: usage.total_tokens,
                                cached_tokens: usage.cached_tokens,
                                cost_usd: estimated_cost_usd,
                            },
                        },
                    )
                    .await;
                publish_context_usage(&state, &session).await;
            }
            TurnEvent::Completed { turn_id, .. } if started => {
                let message_id = assistant_message_id
                    .clone()
                    .unwrap_or_else(|| format!("turn-{turn_id}"));
                publish_context_usage(&state, &session).await;
                state
                    .webui
                    .publish_event(&session.id, ConversationEvent::Completed { message_id })
                    .await;
                publish_upsert(&state, &session).await;
                break;
            }
            TurnEvent::Interrupted { turn_id, reason } if started => {
                let message_id = assistant_message_id
                    .clone()
                    .unwrap_or_else(|| format!("turn-{turn_id}"));
                let reason = match reason.as_str() {
                    "user_stop" => "用户停止".to_string(),
                    "inactivity_timeout" => "长时间无响应".to_string(),
                    "lease_lost" => "回合租约丢失".to_string(),
                    other => other.to_string(),
                };
                publish_context_usage(&state, &session).await;
                state
                    .webui
                    .publish_event(
                        &session.id,
                        ConversationEvent::Interrupted { message_id, reason },
                    )
                    .await;
                publish_upsert(&state, &session).await;
                break;
            }
            TurnEvent::Failed { turn_id, error, .. } if started => {
                let message_id = assistant_message_id
                    .clone()
                    .unwrap_or_else(|| format!("turn-{turn_id}"));
                publish_context_usage(&state, &session).await;
                state
                    .webui
                    .publish_event(&session.id, ConversationEvent::Failed { message_id, error })
                    .await;
                publish_upsert(&state, &session).await;
                break;
            }
            _ => {}
        }
    }
}

pub(crate) fn spawn_compaction_bridge(
    state: Arc<AppState>,
    session: Arc<Session>,
    rx: Receiver<TurnEvent>,
) {
    tokio::spawn(async move {
        let mut rx = rx;
        let mut notice: Option<SystemMessage> = None;
        loop {
            match rx.recv().await {
                Ok(TurnEvent::Compaction {
                    status,
                    before_tokens,
                    after_tokens,
                    error,
                    ..
                }) => {
                    let (tone, text) = match status.as_str() {
                        "completed" => (
                            NoticeTone::Info,
                            format!(
                                "上下文已压缩：{} → {} tokens",
                                format_thousands(before_tokens),
                                format_thousands(after_tokens)
                            ),
                        ),
                        "noop" => (NoticeTone::Info, "上下文无需压缩".to_string()),
                        "timeout" => (
                            NoticeTone::Error,
                            format!(
                                "上下文压缩超时：{}",
                                error.unwrap_or_else(|| "请稍后重试".to_string())
                            ),
                        ),
                        "failed" => (
                            NoticeTone::Error,
                            format!(
                                "上下文压缩失败：{}",
                                error.unwrap_or_else(|| "未知错误".to_string())
                            ),
                        ),
                        "blocked" | "limit" | "cooldown" | "floor" | "cancelled" => (
                            NoticeTone::Warn,
                            error.unwrap_or_else(|| "当前无法压缩上下文".to_string()),
                        ),
                        _ => continue,
                    };
                    notice = Some(view::system_message(text, tone));
                }
                Ok(TurnEvent::Completed { .. }) => break,
                Ok(_) => {}
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
        if let Ok(detail) = view::conversation_detail(&state, &session).await {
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
        if let Some(message) = notice {
            state
                .webui
                .publish_event(&session.id, ConversationEvent::SystemMessage { message })
                .await;
        }
        publish_upsert(&state, &session).await;
    });
}

async fn publish_todos(state: &AppState, session_id: &str) {
    match state.sessions.store().list_todos(session_id).await {
        Ok(rows) => {
            let todos = rows.iter().map(view::todo_info).collect();
            state
                .webui
                .publish_event(session_id, ConversationEvent::TodoUpdated { todos })
                .await;
        }
        Err(err) => log::warn!("读取 todo 快照失败（{session_id}）: {err:#}"),
    }
}

fn format_thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::GzDecoder;
    use std::io::Read;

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

    #[test]
    fn large_frames_are_gzipped_when_client_negotiates_ws_gzip() {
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

        let Message::Binary(bytes) = outbound_message(frame, true) else {
            panic!("negotiated large frame must be sent as a binary message");
        };
        assert_eq!(&bytes[..], payload.as_slice());
    }

    #[test]
    fn frames_stay_text_without_negotiated_capability_or_below_threshold() {
        let large = sample_frame(400);
        assert!(compressed_payload(&large, false).is_none());
        assert!(matches!(outbound_message(large, false), Message::Text(_)));

        let small = "{\"type\":\"res\",\"id\":\"1\",\"ok\":true}".to_string();
        assert!(small.len() < WS_GZIP_THRESHOLD_BYTES);
        assert!(compressed_payload(&small, true).is_none());
        assert!(matches!(outbound_message(small, true), Message::Text(_)));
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
}
