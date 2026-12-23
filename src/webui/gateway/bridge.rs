use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::broadcast::Receiver;
use tokio::sync::broadcast::error::RecvError;

use crate::attachments::StoredFile;
use crate::daemon::AppState;
use crate::session::Session;
use crate::turn::TurnEvent;
use crate::webui::protocol::{
    AssistantActivity, ClarifyReason, ConversationEvent, NoticeTone, PendingClarify, SystemMessage,
    ToolStatus, UsageInfo,
};
use crate::webui::view;

use super::{now_iso, now_unix_ms, publish_conversation_snapshot, publish_upsert};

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
                if started {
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
                }
                publish_conversation_snapshot(&state, &session).await;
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
                if started {
                    let message_id = assistant_message_id
                        .clone()
                        .or_else(|| {
                            current_turn_id
                                .as_ref()
                                .map(|turn_id| format!("turn-{turn_id}"))
                        })
                        .unwrap_or_default();
                    if !message_id.is_empty() {
                        publish_context_usage(&state, &session).await;
                        state
                            .webui
                            .publish_event(
                                &session.id,
                                ConversationEvent::Failed {
                                    message_id,
                                    error: "回合事件流已中断".to_string(),
                                },
                            )
                            .await;
                    }
                }
                publish_upsert(&state, &session).await;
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
                    let attachments: Vec<_> = attachments
                        .iter()
                        .map(|file| view::attachment_info_from_file(&session.id, file))
                        .collect();
                    let text = view::user_display_text(&user_text, !attachments.is_empty());
                    state
                        .webui
                        .publish_event(
                            &session.id,
                            ConversationEvent::UserMessage {
                                message: crate::webui::protocol::UserMessage {
                                    id: user_message_id,
                                    role: crate::webui::protocol::UserRole::User,
                                    text,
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
                        let raw_text = item
                            .text
                            .strip_prefix("[Steering instruction]\n")
                            .unwrap_or(item.text.as_str());
                        let attachments = row
                            .map(|row| view::user_attachments(row))
                            .unwrap_or_default();
                        let text = view::user_display_text(raw_text, !attachments.is_empty());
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
            // Terminal events are delivered even when `Started` never arrived:
            // lease contention and start-up write failures finalize the turn
            // and emit Failed/Interrupted before Started.
            TurnEvent::Interrupted { turn_id, reason } => {
                let message_id = assistant_message_id
                    .clone()
                    .unwrap_or_else(|| format!("turn-{turn_id}"));
                let reason = match reason.as_str() {
                    "user_stop" => "用户停止".to_string(),
                    "inactivity_timeout" => "长时间无响应".to_string(),
                    "lease_lost" => "回合租约丢失".to_string(),
                    other => other.to_string(),
                };
                if !started {
                    // No AssistantStarted placeholder exists for this turn, so
                    // the terminal event alone has no visible message to attach
                    // to. Post a notice the UI can always render.
                    state
                        .webui
                        .publish_event(
                            &session.id,
                            ConversationEvent::SystemMessage {
                                message: view::system_message(
                                    format!("回合未能启动：{reason}"),
                                    NoticeTone::Warn,
                                ),
                            },
                        )
                        .await;
                }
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
            TurnEvent::Failed { turn_id, error, .. } => {
                let message_id = assistant_message_id
                    .clone()
                    .unwrap_or_else(|| format!("turn-{turn_id}"));
                if !started {
                    state
                        .webui
                        .publish_event(
                            &session.id,
                            ConversationEvent::SystemMessage {
                                message: view::system_message(
                                    format!("回合失败：{error}"),
                                    NoticeTone::Error,
                                ),
                            },
                        )
                        .await;
                }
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
