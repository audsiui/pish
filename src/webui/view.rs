use std::sync::Arc;

use anyhow::Result;

use crate::attachments::{StoredFile, StoredImage};
use crate::channel::ChannelKind;
use crate::cron::jobs::CronJob;
use crate::cron::store::ExecutionRow;
use crate::daemon::AppState;
use crate::reasoning::ReasoningLevel;
use crate::session::Session;
use crate::store::{MessageRow, NotificationRow, SessionListScope};
use crate::webui::protocol::{
    AssistantMessage, AssistantPart, AssistantRole, AssistantState, AttachmentInfo, AttachmentKind,
    ChatMessage, ClarifyReason, ClarifyState, ConversationDetail, ConversationMeta,
    ConversationSettings, CronJobInfo, CronRunInfo, NoticeTone, NotificationInfo, PendingClarify,
    QueueItem, SkillInfo, SystemMessage, SystemRole, ToolStatus, UsageInfo, UserMessage, UserRole,
};

/// Groups of raw rows rendered as one logical chat turn; the initial snapshot
/// and "load older" both page by groups so a tool-call chain is never split.
pub const HISTORY_PAGE_GROUPS: usize = 40;
const HISTORY_PAGE_MAX_GROUPS: usize = 200;

pub struct HistoryPage {
    pub messages: Vec<ChatMessage>,
    pub has_more: bool,
    pub next_before_seq: Option<i64>,
}

pub fn preview_text(content: &str) -> String {
    let cleaned = content.split_whitespace().collect::<Vec<_>>().join(" ");
    let length = cleaned.chars().count();
    if length > 80 {
        format!("{}…", cleaned.chars().take(80).collect::<String>())
    } else {
        cleaned
    }
}

pub fn skills_list(state: &AppState) -> Vec<SkillInfo> {
    crate::tools::skills::filtered_skills(&state.paths, None)
        .into_iter()
        .map(|skill| SkillInfo {
            name: skill.name,
            description: skill.description,
        })
        .collect()
}

fn attachment_info_for_session(session_id: Option<&str>, file: &StoredFile) -> AttachmentInfo {
    match session_id {
        Some(session_id) => attachment_info_from_file(session_id, file),
        None => AttachmentInfo {
            id: file.id.clone(),
            name: file.name.clone(),
            mime: file.mime.clone(),
            size: file.size,
            kind: if file.is_image() {
                AttachmentKind::Image
            } else {
                AttachmentKind::File
            },
            url: String::new(),
            width: file.width,
            height: file.height,
        },
    }
}

pub fn notification_info(row: &NotificationRow) -> NotificationInfo {
    let attachments = crate::attachments::parse_stored_files(row.files_json.as_deref())
        .iter()
        .map(|file| attachment_info_for_session(row.source_session_id.as_deref(), file))
        .collect();
    NotificationInfo {
        id: row.id.clone(),
        channel: row.channel.clone(),
        target: row.target.clone(),
        kind: row.kind.clone(),
        title: row.title.clone(),
        body: row.body.clone(),
        attachments,
        source_session_id: row.source_session_id.clone(),
        source_job_id: row.source_job_id.clone(),
        source_run_id: row.source_run_id.clone(),
        read: row.read_at.is_some(),
        created_at: row.created_at.clone(),
    }
}

pub fn cron_job_info(job: &CronJob) -> CronJobInfo {
    CronJobInfo {
        id: job.id.clone(),
        name: job.name.clone(),
        state: job.effective_state().to_string(),
        schedule: job.schedule_display.clone(),
        prompt_preview: job.prompt.split_whitespace().collect::<Vec<_>>().join(" "),
        origin_channel: job.origin_channel.clone(),
        deliver: job.delivery_target().as_str().to_string(),
        next_run_at: job.next_run_at.clone(),
        last_run_at: job.last_run_at.clone(),
        last_status: job.last_status.clone(),
        last_error: job.last_error.clone(),
    }
}

pub fn list_cron_jobs(state: &AppState, channel: ChannelKind) -> Result<Vec<CronJobInfo>> {
    let all = state.cron.jobs.all()?;
    Ok(all
        .iter()
        .filter(|job| job.origin_channel == channel.as_str())
        .map(cron_job_info)
        .collect())
}

pub fn cron_run_info(row: &ExecutionRow, job_name: &str) -> CronRunInfo {
    let attachments = crate::attachments::parse_stored_files(row.files_json.as_deref())
        .iter()
        .map(|file| attachment_info_for_session(row.session_id.as_deref(), file))
        .collect();
    CronRunInfo {
        id: row.id.clone(),
        job_id: row.job_id.clone(),
        job_name: job_name.to_string(),
        status: row.status.clone(),
        source: row.source.clone(),
        scheduled_instant: row.scheduled_instant.clone(),
        claimed_at: row.claimed_at.clone(),
        started_at: row.started_at.clone(),
        finished_at: row.finished_at.clone(),
        error: row.error.clone(),
        detail: row.detail.clone(),
        delivery_outcome: row.delivery_outcome.clone(),
        session_id: row.session_id.clone(),
        attachments,
    }
}

pub fn attachment_info_from_file(session_id: &str, file: &StoredFile) -> AttachmentInfo {
    let kind = if file.is_image() {
        AttachmentKind::Image
    } else {
        AttachmentKind::File
    };
    AttachmentInfo {
        id: file.id.clone(),
        name: file.name.clone(),
        mime: file.mime.clone(),
        size: file.size,
        kind,
        url: format!("/api/conversations/{session_id}/attachments/{}", file.id),
        width: file.width,
        height: file.height,
    }
}

fn attachment_info_from_image(session_id: &str, image: &StoredImage) -> AttachmentInfo {
    let extension = match image.mime.as_str() {
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "png",
    };
    let id = if image.sha256.is_empty() {
        image.path.clone().unwrap_or_default()
    } else {
        image.sha256.clone()
    };
    AttachmentInfo {
        id: id.clone(),
        name: format!("image.{extension}"),
        mime: image.mime.clone(),
        size: image.bytes,
        kind: AttachmentKind::Image,
        url: format!("/api/conversations/{session_id}/images/{id}"),
        width: (image.width > 0).then_some(image.width),
        height: (image.height > 0).then_some(image.height),
    }
}

fn user_attachments(row: &MessageRow) -> Vec<AttachmentInfo> {
    let files = crate::attachments::parse_stored_files(row.files_json.as_deref());
    let has_file_images = files.iter().any(StoredFile::is_image);
    let mut out = Vec::with_capacity(files.len());
    for file in &files {
        out.push(attachment_info_from_file(&row.session_id, file));
    }
    if !has_file_images {
        for image in crate::attachments::parse_stored_images(row.attachments_json.as_deref()) {
            out.push(attachment_info_from_image(&row.session_id, &image));
        }
    }
    out
}

fn assistant_attachments(row: &MessageRow) -> Vec<AttachmentInfo> {
    crate::attachments::parse_stored_files(row.files_json.as_deref())
        .iter()
        .map(|file| attachment_info_from_file(&row.session_id, file))
        .collect()
}

pub async fn list_conversations(state: &AppState) -> Result<Vec<ConversationMeta>> {
    let store = state.sessions.store();
    let rows = store
        .list_sessions_for_channel(50, SessionListScope::HideCron, "webui")
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let preview = store
            .last_message_preview(&row.id)
            .await
            .map(|content| preview_text(&content))
            .unwrap_or_default();
        let cached_busy = state
            .sessions
            .peek_cached(&row.id)
            .is_some_and(|session| session.is_busy());
        out.push(ConversationMeta {
            id: row.id,
            title: row.title,
            model: row.model,
            created_at: row.created_at,
            updated_at: row.updated_at,
            preview,
            running: cached_busy || row.active_turn.is_some(),
        });
    }
    Ok(out)
}

pub async fn conversation_meta(
    state: &AppState,
    session: &Arc<Session>,
) -> Result<ConversationMeta> {
    let store = state.sessions.store();
    let preview = store
        .last_message_preview(&session.id)
        .await
        .map(|content| preview_text(&content))
        .unwrap_or_default();
    if let Some(row) = store.get_session(&session.id).await? {
        return Ok(ConversationMeta {
            id: row.id,
            title: row.title,
            model: row.model,
            created_at: row.created_at,
            updated_at: row.updated_at,
            preview,
            running: session.is_busy() || row.active_turn.is_some(),
        });
    }
    let info = session.info();
    Ok(ConversationMeta {
        id: info.id,
        title: info.title,
        model: info.model,
        created_at: info.created_at,
        updated_at: info.updated_at,
        preview,
        running: session.is_busy(),
    })
}

pub fn queue_items(session: &Session) -> Vec<QueueItem> {
    session
        .queue_snapshot()
        .into_iter()
        .map(|item| QueueItem {
            id: item.admission_id,
            text: item.text_preview,
            created_at: item.created_at,
        })
        .collect()
}

pub async fn conversation_detail(
    state: &AppState,
    session: &Arc<Session>,
) -> Result<ConversationDetail> {
    let meta = conversation_meta(state, session).await?;
    let rows = session.messages_snapshot();
    let page = history_page(&rows, None, HISTORY_PAGE_GROUPS);
    let mut messages = page.messages;
    if let Some(live) = state.webui.live(&session.id) {
        if let Some(position) = messages
            .iter()
            .rposition(|message| matches!(message, ChatMessage::User(_)))
        {
            messages.truncate(position + 1);
        } else if let Some(user) = &live.user {
            messages.push(ChatMessage::User(user.clone()));
        }
        if live.user.is_some()
            && !matches!(messages.last(), Some(ChatMessage::User(_)))
            && let Some(user) = &live.user
        {
            messages.push(ChatMessage::User(user.clone()));
        }
        messages.push(ChatMessage::Assistant(live.assistant));
    }

    let pending_clarify = session
        .pending_clarify_info()
        .map(|pending| PendingClarify {
            clarify_id: pending.id,
            question: pending.question,
            choices: pending.choices,
            multi_select: pending.multi_select,
            index: pending.index as u32,
            total: pending.total as u32,
        });

    let info = session.info();
    let reasoning = info
        .reasoning_effort
        .as_deref()
        .and_then(|value| ReasoningLevel::parse(value).ok())
        .unwrap_or(ReasoningLevel::Auto);
    let usage = UsageInfo {
        prompt_tokens: info.prompt_tokens,
        completion_tokens: info.completion_tokens,
        total_tokens: info.total_tokens,
        cost_usd: info.estimated_cost_usd,
    };
    let running = session.is_busy() || info.active_turn.is_some();

    Ok(ConversationDetail {
        meta,
        messages,
        queue: queue_items(session),
        pending_clarify,
        settings: ConversationSettings { reasoning },
        usage,
        running,
        paused: session.is_queue_paused(),
        has_more: page.has_more,
        next_before_seq: page.next_before_seq,
    })
}

pub fn conversation_history(
    session: &Session,
    before_seq: Option<i64>,
    limit: Option<u32>,
) -> HistoryPage {
    let rows = session.messages_snapshot();
    let limit = limit
        .map(|value| value as usize)
        .unwrap_or(HISTORY_PAGE_GROUPS)
        .clamp(1, HISTORY_PAGE_MAX_GROUPS);
    history_page(&rows, before_seq, limit)
}

struct HistoryGroup {
    min_seq: i64,
    rows: Vec<Arc<MessageRow>>,
}

fn history_groups(rows: &[Arc<MessageRow>]) -> Vec<HistoryGroup> {
    let mut groups: Vec<HistoryGroup> = Vec::new();
    let mut current: Option<HistoryGroup> = None;
    for row in rows {
        if row.is_preset {
            continue;
        }
        let starts_new = matches!(row.role.as_str(), "user" | "summary");
        if starts_new || current.is_none() {
            if let Some(group) = current.take() {
                groups.push(group);
            }
            current = Some(HistoryGroup {
                min_seq: row.seq,
                rows: vec![Arc::clone(row)],
            });
        } else if let Some(group) = current.as_mut() {
            group.rows.push(Arc::clone(row));
        }
    }
    if let Some(group) = current {
        groups.push(group);
    }
    groups
}

pub fn history_page(
    rows: &[Arc<MessageRow>],
    before_seq: Option<i64>,
    limit: usize,
) -> HistoryPage {
    let limit = limit.clamp(1, HISTORY_PAGE_MAX_GROUPS);
    let mut groups: Vec<HistoryGroup> = history_groups(rows)
        .into_iter()
        .filter(|group| before_seq.is_none_or(|before| group.min_seq < before))
        .collect();
    let has_more = groups.len() > limit;
    if has_more {
        groups = groups.split_off(groups.len() - limit);
    }
    let next_before_seq = if has_more {
        groups.first().map(|group| group.min_seq)
    } else {
        None
    };
    let mut messages = Vec::new();
    for group in groups {
        messages.extend(messages_from_rows(&group.rows));
    }
    HistoryPage {
        messages,
        has_more,
        next_before_seq,
    }
}

pub fn history_messages(rows: &[Arc<MessageRow>]) -> Vec<ChatMessage> {
    let mut out = Vec::new();
    for group in history_groups(rows) {
        out.extend(messages_from_rows(&group.rows));
    }
    out
}

fn messages_from_rows(rows: &[Arc<MessageRow>]) -> Vec<ChatMessage> {
    let mut out: Vec<ChatMessage> = Vec::new();
    let mut current_assistant: Option<usize> = None;

    for row in rows {
        if row.is_preset {
            continue;
        }
        match row.role.as_str() {
            "user" => {
                current_assistant = None;
                if row.finish_reason.as_deref() == Some("notice") {
                    out.push(ChatMessage::System(SystemMessage {
                        id: row.id.clone(),
                        role: SystemRole::System,
                        text: format!("后台任务通知\n\n{}", row.content),
                        tone: Some(NoticeTone::Info),
                        at: row.created_at.clone(),
                    }));
                } else {
                    out.push(ChatMessage::User(UserMessage {
                        id: row.id.clone(),
                        role: UserRole::User,
                        text: row.content.clone(),
                        at: row.created_at.clone(),
                        attachments: user_attachments(row),
                    }));
                }
            }
            "summary" => {
                current_assistant = None;
                out.push(ChatMessage::System(SystemMessage {
                    id: row.id.clone(),
                    role: SystemRole::System,
                    text: format!("上下文摘要（早期对话已压缩）\n\n{}", row.content),
                    tone: Some(NoticeTone::Info),
                    at: row.created_at.clone(),
                }));
            }
            "assistant" => {
                let index = match current_assistant {
                    Some(index) => index,
                    None => {
                        out.push(ChatMessage::Assistant(AssistantMessage {
                            id: row.id.clone(),
                            role: AssistantRole::Assistant,
                            parts: Vec::new(),
                            state: AssistantState::Completed,
                            at: row.created_at.clone(),
                            usage: None,
                            attachments: Vec::new(),
                            source_ids: vec![row.id.clone()],
                        }));
                        let index = out.len() - 1;
                        current_assistant = Some(index);
                        index
                    }
                };
                let Some(ChatMessage::Assistant(message)) = out.get_mut(index) else {
                    continue;
                };
                if !message.source_ids.iter().any(|id| id == &row.id) {
                    message.source_ids.push(row.id.clone());
                }
                if let Some(reasoning) = row
                    .reasoning_content
                    .as_deref()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                {
                    message.parts.push(AssistantPart::Reasoning {
                        text: reasoning.to_string(),
                        streaming: false,
                        duration_ms: None,
                        started_at: None,
                    });
                }
                let (content, partial) =
                    if let Some(stripped) = row.content.strip_suffix("\n\n[interrupted]") {
                        (
                            stripped,
                            Some((AssistantState::Interrupted, NoticeTone::Warn, "本轮已中断")),
                        )
                    } else if let Some(stripped) = row.content.strip_suffix("\n\n[failed]") {
                        (
                            stripped,
                            Some((AssistantState::Failed, NoticeTone::Error, "本轮处理失败")),
                        )
                    } else {
                        (row.content.as_str(), None)
                    };
                if !content.trim().is_empty() {
                    message.parts.push(AssistantPart::Text {
                        text: content.to_string(),
                    });
                }
                if let Ok(calls) = crate::transcript::parse_tool_calls(row.tool_calls.as_deref()) {
                    let total = calls.len() as u32;
                    for (call_index, call) in calls.into_iter().enumerate() {
                        if call.name == "clarify"
                            && push_clarify_parts(message, &call.id, &call.arguments)
                        {
                            continue;
                        }
                        message.parts.push(AssistantPart::Tool {
                            call_id: call.id,
                            name: call.name,
                            status: ToolStatus::Error,
                            duration_ms: None,
                            preview: None,
                            index: call_index as u32 + 1,
                            total,
                        });
                    }
                }
                for attachment in assistant_attachments(row) {
                    if !message
                        .attachments
                        .iter()
                        .any(|existing| existing.id == attachment.id)
                    {
                        message.attachments.push(attachment);
                    }
                }
                if let Some((state, tone, text)) = partial {
                    message.state = state;
                    message.parts.push(AssistantPart::Notice {
                        tone,
                        text: text.to_string(),
                    });
                }
            }
            "tool" => {
                let Some(index) = current_assistant.or_else(|| {
                    out.iter()
                        .rposition(|message| matches!(message, ChatMessage::Assistant(_)))
                }) else {
                    continue;
                };
                let Some(ChatMessage::Assistant(message)) = out.get_mut(index) else {
                    continue;
                };
                if !message.source_ids.iter().any(|id| id == &row.id) {
                    message.source_ids.push(row.id.clone());
                }
                let Some(call_id) = row.tool_call_id.as_deref() else {
                    continue;
                };
                if settle_clarify_parts(message, call_id, &row.content) {
                    continue;
                }
                let status = if row.tool_status.as_deref() == Some("ok") {
                    ToolStatus::Ok
                } else {
                    ToolStatus::Error
                };
                let preview = truncate_chars(&row.content, 4000);
                if let Some(AssistantPart::Tool {
                    status: part_status,
                    duration_ms,
                    preview: part_preview,
                    ..
                }) = message.parts.iter_mut().find(
                    |part| matches!(part, AssistantPart::Tool { call_id: id, .. } if id == call_id),
                ) {
                    *part_status = status;
                    *duration_ms = row.tool_duration_ms.map(|value| value.max(0) as u64);
                    *part_preview = Some(preview);
                }
            }
            _ => {
                current_assistant = None;
            }
        }
    }
    out
}

fn push_clarify_parts(message: &mut AssistantMessage, call_id: &str, arguments: &str) -> bool {
    #[derive(serde::Deserialize)]
    struct ClarifyArgs {
        questions: Vec<ClarifyQuestion>,
    }
    #[derive(serde::Deserialize)]
    struct ClarifyQuestion {
        question: String,
        #[serde(default)]
        choices: Option<Vec<String>>,
        #[serde(default)]
        multi_select: Option<bool>,
    }
    let Ok(args) = serde_json::from_str::<ClarifyArgs>(arguments) else {
        return false;
    };
    let total = args.questions.len() as u32;
    if total == 0 {
        return false;
    }
    for (index, item) in args.questions.into_iter().enumerate() {
        message.parts.push(AssistantPart::Clarify {
            clarify_id: format!("history-{call_id}-{index}"),
            question: item.question,
            choices: item.choices,
            multi_select: item.multi_select.unwrap_or(false),
            index: index as u32 + 1,
            total,
            state: ClarifyState::Settled,
            selected: None,
            reason: Some(ClarifyReason::Cancelled),
            detail: None,
        });
    }
    true
}

fn settle_clarify_parts(message: &mut AssistantMessage, call_id: &str, content: &str) -> bool {
    let prefix = format!("history-{call_id}-");
    let has_parts = message.parts.iter().any(|part| {
        matches!(part, AssistantPart::Clarify { clarify_id, .. } if clarify_id.starts_with(&prefix))
    });
    if !has_parts {
        return false;
    }
    let parsed = serde_json::from_str::<serde_json::Value>(content).ok();
    let responses = parsed
        .as_ref()
        .and_then(|value| value.get("responses"))
        .and_then(serde_json::Value::as_array);
    for part in message.parts.iter_mut() {
        let AssistantPart::Clarify {
            clarify_id,
            question,
            choices,
            state,
            selected,
            reason,
            detail,
            ..
        } = part
        else {
            continue;
        };
        let Some(index) = clarify_id
            .strip_prefix(&prefix)
            .and_then(|value| value.parse::<usize>().ok())
        else {
            continue;
        };
        *state = ClarifyState::Settled;
        let Some(response) = responses.and_then(|items| items.get(index)) else {
            continue;
        };
        let status = response
            .get("status")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unanswered");
        *reason = Some(match status {
            "answered" => ClarifyReason::Answered,
            "skipped" => ClarifyReason::Skipped,
            "cancelled" => ClarifyReason::Cancelled,
            "timed_out" => ClarifyReason::TimedOut,
            _ => ClarifyReason::Cancelled,
        });
        let values: Vec<String> = match response.get("user_response") {
            Some(serde_json::Value::String(value)) => vec![value.clone()],
            Some(serde_json::Value::Array(items)) => items
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        };
        if values.is_empty() {
            *detail = None;
            *selected = None;
        } else {
            *detail = Some(values.join(", "));
            if let Some(offered) = choices.as_ref() {
                let indices: Vec<u32> = offered
                    .iter()
                    .enumerate()
                    .filter(|(_, choice)| values.iter().any(|value| value == choice.as_str()))
                    .map(|(choice_index, _)| choice_index as u32)
                    .collect();
                *selected = (!indices.is_empty()).then_some(indices);
            } else {
                *selected = None;
            }
        }
        if question.trim().is_empty() {
            *question = response
                .get("question")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string();
        }
    }
    true
}

fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(limit).collect::<String>())
    }
}

#[allow(dead_code)]
pub fn system_message(
    text: impl Into<String>,
    tone: crate::webui::protocol::NoticeTone,
) -> SystemMessage {
    SystemMessage {
        id: format!("sys-{}", uuid::Uuid::new_v4().simple()),
        role: SystemRole::System,
        text: text.into(),
        tone: Some(tone),
        at: chrono::Local::now().to_rfc3339(),
    }
}
