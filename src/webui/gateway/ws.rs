use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use flate2::Compression;
use flate2::write::GzEncoder;
use futures::stream::SplitSink;
use futures::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::daemon::AppState;
use crate::webui::hub::HubBroadcast;
use crate::webui::protocol::{
    CAP_WS_DELTA_SUBSCRIBE, CAP_WS_GZIP, EventFrame, EventFrameType, RequestFrame, ResponseFrame,
    ResponseFrameType, WS_BINARY_GZIP_TAG,
};

use super::{
    ASYNC_METHODS, ConnState, MAX_INFLIGHT_ASYNC, MAX_PAYLOAD_BYTES, OUTBOUND_SEND_TIMEOUT,
    TICK_INTERVAL_MS, WS_GZIP_THRESHOLD_BYTES, connect_supports_cap, gateway_error, handle_connect,
    handle_request, now_millis, response_frame,
};
pub(crate) async fn handle_socket(socket: WebSocket, app: Arc<AppState>) {
    let (mut sink, mut incoming) = socket.split();
    log::debug!("WebUI WebSocket 已连接");
    let mut hub_rx = app.webui.subscribe_broadcast();
    let mut connected = false;
    let mut compress = false;
    let mut conn = ConnState::default();
    // Dropping this set on disconnect aborts connection-bound async RPCs.
    // State-changing pipelines that must not be cancelled mid-way (such as
    // conversation.retry) detach their critical section inside the handler,
    // so an abrupt close cannot leave an archived transcript without a resend.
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
                        if !send_text_frame(&mut sink, frame_json, compress).await {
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

pub(super) async fn send_frame<T: Serialize>(
    sink: &mut SplitSink<WebSocket, Message>,
    frame: &T,
    compress: bool,
) -> bool {
    let Ok(text) = serde_json::to_string(frame) else {
        return true;
    };
    let Some(message) = outbound_message(Arc::from(text), compress).await else {
        return false;
    };
    send_outbound(sink, message).await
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
    text: Arc<str>,
    compress: bool,
) -> bool {
    let Some(message) = outbound_message(text, compress).await else {
        return false;
    };
    send_outbound(sink, message).await
}

pub(super) fn resync_required_frame(conn: &mut ConnState, missed: u64) -> EventFrame {
    conn.subscriptions.clear();
    EventFrame {
        kind: EventFrameType::Event,
        event: "resync_required".to_string(),
        payload: Some(json!({ "missed": missed })),
        seq: None,
    }
}

pub(super) async fn outbound_message(text: Arc<str>, compress: bool) -> Option<Message> {
    if compress && text.len() >= WS_GZIP_THRESHOLD_BYTES {
        return match tokio::task::spawn_blocking(move || encode_outbound_sync(text)).await {
            Ok(message) => Some(message),
            Err(err) => {
                log::warn!("WebUI gzip 压缩任务失败: {err}");
                None
            }
        };
    }
    Some(Message::Text(text.as_ref().to_owned().into()))
}

fn encode_outbound_sync(text: Arc<str>) -> Message {
    match compressed_payload(&text, true) {
        Some(payload) => Message::Binary(payload.into()),
        None => Message::Text(text.as_ref().to_owned().into()),
    }
}

/// Returns `None` when the frame should stay plain text.
pub(super) fn compressed_payload(text: &str, compress: bool) -> Option<Vec<u8>> {
    if !compress || text.len() < WS_GZIP_THRESHOLD_BYTES {
        return None;
    }
    let payload = vec![WS_BINARY_GZIP_TAG];
    let mut encoder = GzEncoder::new(payload, Compression::default());
    encoder.write_all(text.as_bytes()).ok()?;
    let payload = encoder.finish().ok()?;
    (payload.len() < text.len()).then_some(payload)
}
