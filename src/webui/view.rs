use std::sync::Arc;

use anyhow::Result;

use crate::attachments::{StoredFile, StoredImage};
use crate::channel::ChannelKind;
use crate::compress;
use crate::compression;
use crate::cron::jobs::CronJob;
use crate::cron::store::ExecutionRow;
use crate::daemon::AppState;
use crate::process::{ProcessInfo as RuntimeProcessInfo, ProcessStatus};
use crate::reasoning::ReasoningLevel;
use crate::session::Session;
use crate::store::{
    MessageRow, NotificationRow, Store, SubagentDelegationRow, SubagentRunRow, TodoRow,
    is_synthetic_image_row,
};
use crate::subagent::SubagentResult;
use crate::subagent::registry::SubagentSnapshot;
use crate::webui::protocol::{
    AssistantMessage, AssistantPart, AssistantRole, AssistantState, AttachmentInfo, AttachmentKind,
    AttachmentPreviewKind, BackgroundProcessInfo, ChatMessage, ClarifyChoiceInfo, ClarifyReason,
    ClarifyState, ContextUsageInfo, ContextUsageSource, ConversationDetail, ConversationMeta,
    ConversationSettings, CronJobInfo, CronRunInfo, NoticeTone, NotificationInfo, PendingClarify,
    PendingSteer, QueueItem, SkillInfo, SubagentInfo, SubagentLiveInfo, SubagentResultInfo,
    SubagentRetryInfo, SystemMessage, SystemRole, TodoInfo, ToolStatus, UsageInfo, UserMessage,
    UserRole,
};

/// Groups of raw rows rendered as one logical chat turn; the initial snapshot
/// and "load older" both page by groups so a tool-call chain is never split.
pub const HISTORY_PAGE_GROUPS: usize = 20;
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

pub fn clarify_choice_info(choice: &crate::session::ClarifyChoice) -> ClarifyChoiceInfo {
    ClarifyChoiceInfo {
        label: choice.label.clone(),
        description: choice.description.clone(),
        preview: choice.preview.clone(),
    }
}

pub fn clarify_choices_info(
    choices: &Option<Vec<crate::session::ClarifyChoice>>,
) -> Option<Vec<ClarifyChoiceInfo>> {
    choices
        .as_ref()
        .map(|choices| choices.iter().map(clarify_choice_info).collect())
}

pub fn todo_info(row: &TodoRow) -> TodoInfo {
    TodoInfo {
        id: row.id.clone(),
        content: row.content.clone(),
        status: row.status.clone(),
        parent: row.parent.clone(),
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

fn preview_kind_of(file: &StoredFile) -> Option<AttachmentPreviewKind> {
    crate::attachments::preview_kind(&file.name, &file.mime).map(|kind| match kind {
        crate::attachments::PreviewKind::Image => AttachmentPreviewKind::Image,
        crate::attachments::PreviewKind::Audio => AttachmentPreviewKind::Audio,
        crate::attachments::PreviewKind::Video => AttachmentPreviewKind::Video,
        crate::attachments::PreviewKind::Text => AttachmentPreviewKind::Text,
        crate::attachments::PreviewKind::Pdf => AttachmentPreviewKind::Pdf,
        crate::attachments::PreviewKind::Docx => AttachmentPreviewKind::Docx,
        crate::attachments::PreviewKind::Spreadsheet => AttachmentPreviewKind::Spreadsheet,
    })
}

fn attachment_info_for_session(session_id: Option<&str>, file: &StoredFile) -> AttachmentInfo {
    match session_id {
        Some(session_id) => attachment_info_from_file(session_id, file),
        None => AttachmentInfo {
            id: file.id.clone(),
            name: file.name.clone(),
            mime: crate::attachments::resolved_mime(&file.name, &file.mime),
            size: file.size,
            kind: if file.is_image() {
                AttachmentKind::Image
            } else {
                AttachmentKind::File
            },
            url: String::new(),
            width: file.width,
            height: file.height,
            preview_kind: preview_kind_of(file),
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

pub fn cron_job_info(job: &CronJob, running: bool) -> CronJobInfo {
    CronJobInfo {
        id: job.id.clone(),
        name: job.name.clone(),
        state: job.effective_state().to_string(),
        running,
        schedule: job.schedule_display.clone(),
        prompt_preview: job.prompt.split_whitespace().collect::<Vec<_>>().join(" "),
        prompt: job.prompt.clone(),
        skills: job.skills.clone(),
        no_agent: job.no_agent,
        script: job.script.clone(),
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
    let running: std::collections::HashSet<String> = state.cron.running_ids().into_iter().collect();
    Ok(all
        .iter()
        .filter(|job| job.origin_channel == channel.as_str())
        .map(|job| cron_job_info(job, running.contains(&job.id)))
        .collect())
}

fn usage_info_from_totals(totals: &crate::store::UsageTotals) -> UsageInfo {
    UsageInfo {
        prompt_tokens: totals.prompt_tokens.max(0) as u64,
        completion_tokens: totals.completion_tokens.max(0) as u64,
        total_tokens: totals.total_tokens.max(0) as u64,
        cached_tokens: totals.cached_tokens.max(0) as u64,
        cost_usd: totals.estimated_cost_usd,
    }
}

fn strip_process_origin_prefix(command: &str) -> &str {
    for prefix in ["$env:PISH_ORIGIN = '", "export PISH_ORIGIN='"] {
        if let Some(rest) = command.strip_prefix(prefix)
            && let Some((_, after)) = rest.split_once("';")
        {
            return after.trim_start_matches(['\r', '\n']);
        }
    }
    command
}

pub fn background_process_info(info: &RuntimeProcessInfo) -> BackgroundProcessInfo {
    let status = match info.status {
        ProcessStatus::Running => "running",
        ProcessStatus::Exited => "exited",
        ProcessStatus::Killed => "killed",
    };
    BackgroundProcessInfo {
        id: info.id.clone(),
        command: strip_process_origin_prefix(&info.command).to_string(),
        pid: info.pid,
        status: status.to_string(),
        exit_code: info.exit_code,
        started_at: info.started_at.clone(),
    }
}

pub fn subagent_info(
    row: &SubagentRunRow,
    delegation: &SubagentDelegationRow,
    live: Option<&SubagentSnapshot>,
    cached_fallback: u64,
) -> SubagentInfo {
    let parsed_result = row
        .result_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<SubagentResult>(json).ok());
    let live_info = live.map(|snapshot| SubagentLiveInfo {
        running_seconds: snapshot.running_seconds,
        tool_count: snapshot.tool_count,
        last_tool: snapshot.last_tool.clone(),
        last_tool_preview: snapshot.last_tool_preview.clone(),
        last_text: snapshot.last_text.clone(),
        requests: snapshot.requests,
        iteration: snapshot.iteration,
        max_iterations: snapshot.max_iterations,
        context_tokens: snapshot.context_tokens,
        model: snapshot.model.clone(),
        prompt_tokens: snapshot.prompt_tokens,
        completion_tokens: snapshot.completion_tokens,
        cached_tokens: snapshot.cached_tokens,
        estimated_cost_usd: snapshot.estimated_cost_usd,
        retry: snapshot.retry.as_ref().map(|retry| SubagentRetryInfo {
            attempt: retry.attempt,
            max_attempts: retry.max_attempts,
            delay_ms: retry.delay_ms,
            reason: retry.reason.clone(),
        }),
    });
    let result_info = parsed_result.as_ref().map(|result| SubagentResultInfo {
        status: result.status.clone(),
        exit_reason: result.exit_reason.clone(),
        truncated: result.truncated,
        summary: result.summary.clone(),
        error: result.error.clone(),
        api_calls: result.api_calls,
        duration_seconds: result.duration_seconds,
        model: result.model.clone(),
        prompt_tokens: result.tokens.input,
        completion_tokens: result.tokens.output,
        cached_tokens: if result.tokens.cached > 0 {
            result.tokens.cached
        } else {
            cached_fallback
        },
        cost_usd: result.cost_usd,
        summary_truncated: result.summary_truncated,
        summary_full_path: result.summary_full_path.clone(),
        error_full_path: result.error_full_path.clone(),
        missed_steer: result.missed_steer.clone(),
        missed_steer_full_path: result.missed_steer_full_path.clone(),
    });
    let status = if row.status == "running" {
        live.map(|snapshot| snapshot.status.clone())
            .unwrap_or_else(|| row.status.clone())
    } else {
        row.status.clone()
    };
    // Active rows (running or stopping) may expose live progress; stale
    // registry snapshots must never make a terminal subagent look active or
    // leak their model into a finished row.
    let live_info = if status == "running" || status == "stopping" {
        live_info
    } else {
        None
    };
    let model = live_info
        .as_ref()
        .map(|live| live.model.clone())
        .filter(|model| !model.is_empty())
        .or_else(|| {
            result_info
                .as_ref()
                .map(|result| result.model.clone())
                .filter(|model| !model.is_empty())
        })
        .unwrap_or_default();
    SubagentInfo {
        subagent_id: row.subagent_id.clone(),
        delegation_id: row.delegation_id.clone(),
        parent_session_id: delegation.parent_session_id.clone(),
        child_session_id: row.child_session_id.clone(),
        task_index: row.task_index.max(0) as u32,
        goal: row.goal.clone(),
        status,
        delegation_status: delegation.status.clone(),
        created_at: row.created_at.clone(),
        updated_at: row.updated_at.clone(),
        model,
        live: live_info,
        result: result_info,
    }
}

const CRON_RESULT_PREVIEW_CHARS: usize = 240;

fn cron_result_preview(result: Option<&str>) -> Option<String> {
    let text = result?.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return None;
    }
    if text.chars().count() <= CRON_RESULT_PREVIEW_CHARS {
        return Some(text);
    }
    let mut preview: String = text.chars().take(CRON_RESULT_PREVIEW_CHARS).collect();
    preview.push('…');
    Some(preview)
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
        result_preview: cron_result_preview(row.result_text.as_deref()),
        session_cleared: row.session_cleared,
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
        mime: crate::attachments::resolved_mime(&file.name, &file.mime),
        size: file.size,
        kind,
        url: format!("/api/conversations/{session_id}/attachments/{}", file.id),
        width: file.width,
        height: file.height,
        preview_kind: preview_kind_of(file),
    }
}

pub(crate) fn attachment_info_from_image(session_id: &str, image: &StoredImage) -> AttachmentInfo {
    let extension = match image.mime.as_str() {
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "png",
    };
    let id = if image.sha256.is_empty() {
        image
            .path
            .as_deref()
            .and_then(|path| std::path::Path::new(path).file_name())
            .and_then(|name| name.to_str())
            .filter(|name| {
                !name.is_empty()
                    && name
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_'))
            })
            .unwrap_or_default()
            .to_string()
    } else {
        image.sha256.clone()
    };
    let url = if id.is_empty() {
        String::new()
    } else {
        format!("/api/conversations/{session_id}/images/{id}")
    };
    AttachmentInfo {
        id,
        name: format!("image.{extension}"),
        mime: image.mime.clone(),
        size: image.bytes,
        kind: AttachmentKind::Image,
        url,
        width: (image.width > 0).then_some(image.width),
        height: (image.height > 0).then_some(image.height),
        preview_kind: Some(AttachmentPreviewKind::Image),
    }
}

pub(crate) fn user_attachments(row: &MessageRow) -> Vec<AttachmentInfo> {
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

pub(crate) fn user_display_text(text: &str, has_attachments: bool) -> String {
    if text.trim().is_empty() && has_attachments {
        crate::attachments::ATTACHMENT_ONLY_TEXT.to_string()
    } else {
        text.to_string()
    }
}

fn assistant_attachments(row: &MessageRow) -> Vec<AttachmentInfo> {
    crate::attachments::parse_stored_files(row.files_json.as_deref())
        .iter()
        .map(|file| attachment_info_from_file(&row.session_id, file))
        .collect()
}

pub async fn list_conversations_page(
    state: &AppState,
    limit: u32,
    offset: u32,
) -> Result<(Vec<ConversationMeta>, bool)> {
    let limit = limit.clamp(1, 100) as i64;
    let offset = offset.min(100_000) as i64;
    let store = state.sessions.store();
    let rows = store
        .list_conversation_summaries(limit + 1, offset, "webui")
        .await?;
    let has_more = rows.len() as i64 > limit;
    let mut out = Vec::with_capacity(rows.len().min(limit as usize));
    for row in rows.into_iter().take(limit as usize) {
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
            preview: preview_text(&row.preview),
            running: cached_busy || row.active_turn.is_some(),
        });
    }
    Ok((out, has_more))
}

/// Conversation metadata backed by an existing DB row; `None` when the row
/// was deleted (or never persisted) so callers can avoid resurrecting it.
pub async fn conversation_meta_existing(
    state: &AppState,
    session: &Arc<Session>,
) -> Result<Option<ConversationMeta>> {
    let store = state.sessions.store();
    let Some(row) = store.get_session(&session.id).await? else {
        return Ok(None);
    };
    let preview = store
        .last_message_preview(&session.id)
        .await
        .map(|content| preview_text(&content))
        .unwrap_or_default();
    Ok(Some(ConversationMeta {
        id: row.id,
        title: row.title,
        model: row.model,
        created_at: row.created_at,
        updated_at: row.updated_at,
        preview,
        running: session.is_busy() || row.active_turn.is_some(),
    }))
}

pub async fn conversation_meta(
    state: &AppState,
    session: &Arc<Session>,
) -> Result<ConversationMeta> {
    if let Some(meta) = conversation_meta_existing(state, session).await? {
        return Ok(meta);
    }
    let store = state.sessions.store();
    let preview = store
        .last_message_preview(&session.id)
        .await
        .map(|content| preview_text(&content))
        .unwrap_or_default();
    let info = session.info();
    Ok(ConversationMeta {
        id: info.id,
        title: info.title,
        model: info.model,
        created_at: info.created_at,
        updated_at: info.updated_at,
        preview,
        running: !session.is_deleted() && session.is_busy(),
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

pub fn steer_items(session: &Session) -> Vec<PendingSteer> {
    session
        .steer_snapshot()
        .into_iter()
        .map(|item| PendingSteer {
            id: item.admission_id,
            text: item.text_preview,
            kind: item.kind,
            created_at: item.created_at,
        })
        .collect()
}

fn same_user_message(existing: &UserMessage, live: &UserMessage) -> bool {
    existing.text == live.text
        && existing.attachments.len() == live.attachments.len()
        && existing
            .attachments
            .iter()
            .zip(&live.attachments)
            .all(|(left, right)| left.id == right.id && left.kind == right.kind)
}

fn merge_live_messages(state: &AppState, session_id: &str, messages: &mut Vec<ChatMessage>) {
    if let Some(live) = state.webui.live(session_id) {
        // Keep every persisted row: a steered message or notice can be the last
        // persisted user-role row while earlier assistant/tool rows in the same
        // turn are already durable. Only append the live user bubble when the
        // persisted history does not carry it yet (new turn admitted before its
        // row landed), then overlay the streaming assistant.
        if let Some(user) = &live.user {
            let already_present = messages
                .iter()
                .rev()
                .find_map(|message| match message {
                    ChatMessage::User(existing) => Some(existing),
                    _ => None,
                })
                .is_some_and(|existing| same_user_message(existing, user));
            if !already_present {
                messages.push(ChatMessage::User(user.clone()));
            }
        }
        messages.push(ChatMessage::Assistant(live.assistant));
    }
}

pub(crate) fn effective_reasoning(
    stored: Option<&str>,
    global: Option<ReasoningLevel>,
) -> ReasoningLevel {
    stored
        .and_then(|value| ReasoningLevel::parse(value).ok())
        .filter(|level| !level.is_auto())
        .or(global)
        .unwrap_or(ReasoningLevel::Auto)
}

fn protocol_context_source(source: compression::ContextUsageSource) -> ContextUsageSource {
    match source {
        compression::ContextUsageSource::Provider => ContextUsageSource::Provider,
        compression::ContextUsageSource::ProviderDelta => ContextUsageSource::ProviderDelta,
        compression::ContextUsageSource::Estimated => ContextUsageSource::Estimated,
    }
}

fn build_context_usage(
    state: &AppState,
    used: usize,
    source: compression::ContextUsageSource,
    system_prompt_tokens: usize,
    tool_tokens: usize,
    message_tokens: usize,
    message_count: usize,
) -> ContextUsageInfo {
    let context_window = state.config.context_window;
    let to_u64 = |value: usize| u64::try_from(value).unwrap_or(u64::MAX);
    ContextUsageInfo {
        used_tokens: to_u64(used).min(context_window),
        context_window,
        reserved_output_tokens: u64::from(state.config.max_output_tokens.unwrap_or(0)),
        compression_threshold: to_u64(compression::threshold_tokens(state)),
        system_prompt_tokens: to_u64(system_prompt_tokens),
        tool_tokens: to_u64(tool_tokens),
        message_tokens: to_u64(message_tokens),
        message_count: to_u64(message_count),
        source: protocol_context_source(source),
    }
}

/// Context occupancy for a cached session, using the exact budget the turn
/// loop uses before sending a request (provider anchor + appended delta, or a
/// rough estimate if no usable anchor exists).
pub(crate) fn context_usage_info(state: &AppState, session: &Arc<Session>) -> ContextUsageInfo {
    let history = session.messages_snapshot();
    let system_prompt = session.system_prompt();
    let tool_tokens =
        crate::daemon::tool_payload_for(state, session.toolsets().as_deref(), &[]).tokens;
    let anchor = session.usage_anchor();
    let (used, source) =
        compression::context_usage(anchor.as_ref(), &history, &system_prompt, tool_tokens);
    let system_prompt_tokens = compress::estimate_tokens_rough(&system_prompt);
    let message_tokens = history
        .iter()
        .map(|row| compress::message_tokens(row))
        .fold(0usize, usize::saturating_add);
    build_context_usage(
        state,
        used,
        source,
        system_prompt_tokens,
        tool_tokens,
        message_tokens,
        history.len(),
    )
}

fn context_usage_from_row(
    state: &AppState,
    row: &crate::store::SessionRow,
    toolsets: Option<&[String]>,
    message_count: i64,
    rough_text_tokens: i64,
    image_count: i64,
) -> ContextUsageInfo {
    let tool_tokens = crate::daemon::tool_payload_for(state, toolsets, &[]).tokens;
    let system_prompt_tokens = compress::estimate_tokens_rough(&row.system_prompt);
    let message_tokens = usize::try_from(rough_text_tokens.max(0))
        .unwrap_or(usize::MAX)
        .saturating_add(
            usize::try_from(image_count.max(0))
                .unwrap_or(usize::MAX)
                .saturating_mul(compress::IMAGE_TOKEN_ESTIMATE),
        );
    let anchor = row
        .usage_anchor_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<compression::UsageAnchor>(raw).ok())
        .filter(|anchor| {
            anchor.revision == compression::ANCHOR_REVISION && anchor.prompt_tokens > 0
        });
    let (used, source) = match anchor {
        Some(anchor) => (
            usize::try_from(
                anchor
                    .prompt_tokens
                    .saturating_sub(anchor.hint_tokens)
                    .saturating_add(anchor.completion_tokens),
            )
            .unwrap_or(usize::MAX),
            compression::ContextUsageSource::Provider,
        ),
        None => (
            system_prompt_tokens
                .saturating_add(tool_tokens)
                .saturating_add(message_tokens),
            compression::ContextUsageSource::Estimated,
        ),
    };
    build_context_usage(
        state,
        used,
        source,
        system_prompt_tokens,
        tool_tokens,
        message_tokens,
        usize::try_from(message_count.max(0)).unwrap_or(0),
    )
}

pub async fn conversation_detail(
    state: &AppState,
    session: &Arc<Session>,
) -> Result<ConversationDetail> {
    let meta = conversation_meta(state, session).await?;
    let page = history_page_from_store(
        state.sessions.store(),
        &session.id,
        None,
        HISTORY_PAGE_GROUPS,
    )
    .await?;
    let mut messages = page.messages;
    merge_live_messages(state, &session.id, &mut messages);
    let context_usage = context_usage_info(state, session);

    let pending_clarify = session
        .pending_clarify_info()
        .map(|pending| PendingClarify {
            clarify_id: pending.id,
            question: pending.question,
            choices: clarify_choices_info(&pending.choices),
            multi_select: pending.multi_select,
            index: pending.index as u32 + 1,
            total: pending.total as u32,
        });

    let info = session.info();
    let reasoning = effective_reasoning(
        info.reasoning_effort.as_deref(),
        state.config.reasoning_effort,
    );
    let usage = UsageInfo {
        prompt_tokens: info.prompt_tokens,
        completion_tokens: info.completion_tokens,
        total_tokens: info.total_tokens,
        cached_tokens: info.cached_tokens,
        cost_usd: info.estimated_cost_usd,
    };
    let subagent_usage =
        usage_info_from_totals(&state.sessions.store().subagent_usage(&session.id).await?);
    let todos = state
        .sessions
        .store()
        .list_todos(&session.id)
        .await?
        .iter()
        .map(todo_info)
        .collect();
    let running = session.is_busy() || info.active_turn.is_some();

    Ok(ConversationDetail {
        meta,
        messages,
        queue: queue_items(session),
        steers: steer_items(session),
        pending_clarify,
        settings: ConversationSettings { reasoning },
        usage,
        context_usage,
        subagent_usage,
        running,
        paused: session.is_queue_paused(),
        todos,
        has_more: page.has_more,
        next_before_seq: page.next_before_seq,
    })
}

/// Lightweight existence check for a WebUI conversation: does not load
/// history or resume the session.
pub async fn webui_conversation_exists(state: &AppState, id: &str) -> Result<bool> {
    if let Some(session) = state.sessions.peek_cached(id) {
        let info = session.info();
        return Ok(crate::channel::is_webui_conversation(
            &info.channel,
            &info.kind,
        ));
    }
    let store = state.sessions.store();
    let Some(row) = store.get_session(id).await? else {
        return Ok(false);
    };
    Ok(crate::channel::is_webui_conversation(
        &row.channel,
        &row.kind,
    ))
}

/// Load a single conversation detail without resuming the full session when
/// it is not cached. Viewing a long conversation must only read the latest
/// page from SQLite, not hydrate its complete transcript into memory.
pub async fn conversation_detail_by_id(
    state: &AppState,
    id: &str,
) -> Result<Option<ConversationDetail>> {
    if let Some(session) = state.sessions.peek_cached(id) {
        let info = session.info();
        if !crate::channel::is_webui_conversation(&info.channel, &info.kind) {
            return Ok(None);
        }
        return conversation_detail(state, &session).await.map(Some);
    }
    let store = state.sessions.store();
    let Some(row) = store.get_session(id).await? else {
        return Ok(None);
    };
    if !crate::channel::is_webui_conversation(&row.channel, &row.kind) {
        return Ok(None);
    }
    let page = history_page_from_store(store, id, None, HISTORY_PAGE_GROUPS).await?;
    let mut messages = page.messages;
    merge_live_messages(state, id, &mut messages);
    let preview = store
        .last_message_preview(id)
        .await
        .map(|content| preview_text(&content))
        .unwrap_or_default();
    let running = row.active_turn.is_some()
        || state
            .sessions
            .peek_cached(id)
            .is_some_and(|session| session.is_busy());
    let reasoning = effective_reasoning(
        row.reasoning_effort.as_deref(),
        state.config.reasoning_effort,
    );
    let usage = UsageInfo {
        prompt_tokens: row.prompt_tokens.max(0) as u64,
        completion_tokens: row.completion_tokens.max(0) as u64,
        total_tokens: row.total_tokens.max(0) as u64,
        cached_tokens: row.cached_tokens.max(0) as u64,
        cost_usd: row.estimated_cost_usd,
    };
    let subagent_usage = usage_info_from_totals(&store.subagent_usage(id).await?);
    let todos = store.list_todos(id).await?.iter().map(todo_info).collect();
    let runtime = store.session_runtime(id).await?;
    let toolsets = runtime
        .as_ref()
        .and_then(|runtime| runtime.toolsets_json.as_deref())
        .and_then(|json| serde_json::from_str::<Vec<String>>(json).ok());
    let (message_count, rough_text_tokens, image_count) =
        store.active_message_estimates(id).await?;
    let context_usage = context_usage_from_row(
        state,
        &row,
        toolsets.as_deref(),
        message_count,
        rough_text_tokens,
        image_count,
    );
    let meta = ConversationMeta {
        id: row.id,
        title: row.title,
        model: row.model,
        created_at: row.created_at,
        updated_at: row.updated_at,
        preview,
        running,
    };
    Ok(Some(ConversationDetail {
        meta,
        messages,
        queue: Vec::new(),
        steers: Vec::new(),
        pending_clarify: None,
        settings: ConversationSettings { reasoning },
        usage,
        context_usage,
        subagent_usage,
        running,
        paused: row.queue_paused != 0,
        todos,
        has_more: page.has_more,
        next_before_seq: page.next_before_seq,
    }))
}

pub async fn conversation_history_page(
    store: &Store,
    session_id: &str,
    before_seq: Option<i64>,
    limit: Option<u32>,
) -> Result<HistoryPage> {
    let limit = limit
        .map(|value| value as usize)
        .unwrap_or(HISTORY_PAGE_GROUPS)
        .clamp(1, HISTORY_PAGE_MAX_GROUPS);
    history_page_from_store(store, session_id, before_seq, limit).await
}

pub async fn history_page_from_store(
    store: &Store,
    session_id: &str,
    before_seq: Option<i64>,
    limit: usize,
) -> Result<HistoryPage> {
    let limit = limit.clamp(1, HISTORY_PAGE_MAX_GROUPS);
    let starts = store
        .load_history_group_starts(session_id, before_seq, limit + 1)
        .await?;
    if !starts.is_empty() {
        let has_more_groups = starts.len() > limit;
        let selected: Vec<i64> = starts.into_iter().take(limit).collect();
        let oldest = *selected.last().expect("non-empty group starts");
        let rows = store
            .load_visible_messages_range(session_id, oldest, before_seq)
            .await?;
        let rows: Vec<Arc<MessageRow>> = rows.into_iter().map(Arc::new).collect();
        // The extra group start already proves there is a previous page; only
        // probe for non-group rows when the page reached the beginning.
        let has_more = if has_more_groups {
            true
        } else {
            store
                .has_visible_messages_before(session_id, oldest)
                .await?
        };
        let mut messages = Vec::new();
        for group in history_groups(&rows) {
            messages.extend(messages_from_rows(&group.rows));
        }
        return Ok(HistoryPage {
            messages,
            has_more,
            next_before_seq: if has_more { Some(oldest) } else { None },
        });
    }

    // Older sessions may begin with non-user rows; page those by raw row limit
    // and still group them so a tool chain is never split.
    let max_rows = (limit * 10).clamp(50, 1000);
    let rows = store
        .load_visible_messages_before(session_id, before_seq, max_rows)
        .await?;
    let has_older_rows = match rows.first() {
        Some(first) => {
            store
                .has_visible_messages_before(session_id, first.seq)
                .await?
        }
        None => false,
    };
    let rows: Vec<Arc<MessageRow>> = rows.into_iter().map(Arc::new).collect();
    let mut groups = history_groups(&rows);
    let has_more_groups = groups.len() > limit;
    if has_more_groups {
        groups = groups.split_off(groups.len() - limit);
    }
    let has_more = has_more_groups || has_older_rows;
    let next_before_seq = if has_more {
        groups.first().map(|group| group.min_seq)
    } else {
        None
    };
    let mut messages = Vec::new();
    for group in groups {
        messages.extend(messages_from_rows(&group.rows));
    }
    Ok(HistoryPage {
        messages,
        has_more,
        next_before_seq,
    })
}

struct HistoryGroup {
    min_seq: i64,
    rows: Vec<Arc<MessageRow>>,
}

fn tool_image_info(
    session_id: &str,
    row: &MessageRow,
    image_lookup: &std::collections::HashMap<String, StoredImage>,
) -> Option<AttachmentInfo> {
    if row.name.as_deref() != Some("view_image") {
        return None;
    }
    let image = crate::tools::image::image_from_result(&row.content).or_else(|| {
        let value: serde_json::Value = serde_json::from_str(&row.content).ok()?;
        let reference = value.get("attachment")?.as_str()?;
        image_lookup.get(reference).cloned()
    })?;
    let info = attachment_info_from_image(session_id, &image);
    (!info.url.is_empty()).then_some(info)
}

fn is_steering_checkpoint(row: &MessageRow) -> bool {
    row.role == "assistant" && row.finish_reason.as_deref() == Some("steering")
}

fn history_groups(rows: &[Arc<MessageRow>]) -> Vec<HistoryGroup> {
    let mut groups: Vec<HistoryGroup> = Vec::new();
    let mut current: Option<HistoryGroup> = None;
    for row in rows {
        if row.is_preset || is_steering_checkpoint(row) {
            continue;
        }
        let starts_new =
            matches!(row.role.as_str(), "user" | "summary") && !is_synthetic_image_row(row);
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

#[cfg(test)]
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

#[cfg(test)]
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
    let mut image_lookup = std::collections::HashMap::new();
    for row in rows {
        for image in crate::attachments::parse_stored_images(row.attachments_json.as_deref()) {
            let reference = image.reference();
            if !reference.is_empty() {
                image_lookup.entry(reference).or_insert(image);
            }
        }
    }

    for row in rows {
        if row.is_preset || is_synthetic_image_row(row) || is_steering_checkpoint(row) {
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
                    let text = row
                        .content
                        .strip_prefix("[Steering instruction]\n")
                        .unwrap_or(row.content.as_str());
                    let attachments = user_attachments(row);
                    let text = user_display_text(text, !attachments.is_empty());
                    out.push(ChatMessage::User(UserMessage {
                        id: row.id.clone(),
                        role: UserRole::User,
                        text,
                        at: row.created_at.clone(),
                        attachments,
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
                            activity: None,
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
                let (content, partial) = if row.finish_reason.as_deref() == Some("failed_turn") {
                    let text = if row.content.contains("after tool execution") {
                        "本轮处理中途失败，部分操作可能已经执行，请先确认结果后再重试"
                    } else {
                        "本轮处理失败，可点击重试或撤回提问"
                    };
                    ("", Some((AssistantState::Failed, NoticeTone::Error, text)))
                } else if let Some(stripped) = row.content.strip_suffix("\n\n[interrupted]") {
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
                            arguments: call.arguments,
                            index: call_index as u32 + 1,
                            total,
                            attachments: Vec::new(),
                            output: None,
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
                if let Some(AssistantPart::Tool {
                    status: part_status,
                    duration_ms,
                    attachments: part_attachments,
                    output: part_output,
                    ..
                }) = message.parts.iter_mut().find(
                    |part| matches!(part, AssistantPart::Tool { call_id: id, .. } if id == call_id),
                ) {
                    *part_status = status;
                    *duration_ms = row.tool_duration_ms.map(|value| value.max(0) as u64);
                    *part_output = crate::turn::tool_output_preview(&row.content);
                    if let Some(attachment) = tool_image_info(&row.session_id, row, &image_lookup) {
                        *part_attachments = vec![attachment];
                    }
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
        choices: Option<Vec<ClarifyChoiceArg>>,
        #[serde(default)]
        multi_select: Option<bool>,
    }
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum ClarifyChoiceArg {
        Label(String),
        Rich {
            label: String,
            #[serde(default)]
            description: Option<String>,
            #[serde(default)]
            preview: Option<String>,
        },
    }
    let Ok(args) = serde_json::from_str::<ClarifyArgs>(arguments) else {
        return false;
    };
    let total = args.questions.len() as u32;
    if total == 0 {
        return false;
    }
    for (index, item) in args.questions.into_iter().enumerate() {
        let choices = item.choices.map(|choices| {
            choices
                .into_iter()
                .filter_map(|choice| match choice {
                    ClarifyChoiceArg::Label(label) => {
                        let label = label.trim().to_string();
                        (!label.is_empty()).then_some(ClarifyChoiceInfo {
                            label,
                            description: None,
                            preview: None,
                        })
                    }
                    ClarifyChoiceArg::Rich {
                        label,
                        description,
                        preview,
                    } => {
                        let label = label.trim().to_string();
                        (!label.is_empty()).then_some(ClarifyChoiceInfo {
                            label,
                            description,
                            preview,
                        })
                    }
                })
                .collect::<Vec<_>>()
        });
        let choices = choices.filter(|choices| !choices.is_empty());
        message.parts.push(AssistantPart::Clarify {
            clarify_id: format!("history-{call_id}-{index}"),
            question: item.question,
            choices,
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
                    .filter(|(_, choice)| values.iter().any(|value| value == &choice.label))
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
#[cfg(test)]
mod subagent_info_tests {
    use super::*;

    fn delegation_row() -> SubagentDelegationRow {
        SubagentDelegationRow {
            delegation_id: "delegation-1".to_string(),
            parent_session_id: "parent-1".to_string(),
            origin: Some("webui".to_string()),
            status: "running".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            delivered_at: None,
        }
    }

    fn run_row(status: &str) -> SubagentRunRow {
        SubagentRunRow {
            subagent_id: "subagent-1".to_string(),
            delegation_id: "delegation-1".to_string(),
            child_session_id: "child-1".to_string(),
            task_index: 0,
            goal: "goal".to_string(),
            status: status.to_string(),
            result_json: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            delivered_at: None,
        }
    }

    fn snapshot(status: &str) -> SubagentSnapshot {
        SubagentSnapshot {
            subagent_id: "subagent-1".to_string(),
            delegation_id: "delegation-1".to_string(),
            parent_session_id: "parent-1".to_string(),
            child_session_id: "child-1".to_string(),
            goal: "goal".to_string(),
            status: status.to_string(),
            running_seconds: 3,
            tool_count: 0,
            last_tool: String::new(),
            requests: 0,
            iteration: 0,
            max_iterations: 0,
            prompt_tokens: 0,
            completion_tokens: 0,
            cached_tokens: 0,
            estimated_cost_usd: 0.0,
            context_tokens: 0,
            last_tool_preview: String::new(),
            last_text: String::new(),
            model: "stale-snapshot-model".to_string(),
            retry: None,
        }
    }

    #[test]
    fn active_subagents_expose_live_info_and_terminal_rows_drop_stale_snapshot() {
        let delegation = delegation_row();

        let done = subagent_info(
            &run_row("completed"),
            &delegation,
            Some(&snapshot("running")),
            0,
        );
        assert_eq!(done.status, "completed");
        assert!(done.live.is_none());
        assert_eq!(done.model, "");

        let running = subagent_info(
            &run_row("running"),
            &delegation,
            Some(&snapshot("running")),
            0,
        );
        assert_eq!(running.status, "running");
        assert!(running.live.is_some());
        assert_eq!(running.model, "stale-snapshot-model");

        let stopping = subagent_info(
            &run_row("running"),
            &delegation,
            Some(&snapshot("stopping")),
            0,
        );
        assert_eq!(stopping.status, "stopping");
        assert!(stopping.live.is_some());
        assert_eq!(stopping.model, "stale-snapshot-model");
    }
}

#[cfg(test)]
mod cron_result_preview_tests {
    use super::{CRON_RESULT_PREVIEW_CHARS, cron_result_preview};

    #[test]
    fn preview_collapses_whitespace_and_caps_length() {
        assert_eq!(cron_result_preview(None), None);
        assert_eq!(cron_result_preview(Some("  \n ")), None);
        assert_eq!(
            cron_result_preview(Some("  签到\n成功  ")),
            Some("签到 成功".to_string())
        );
        let long = "签".repeat(CRON_RESULT_PREVIEW_CHARS + 5);
        let preview = cron_result_preview(Some(&long)).expect("preview");
        assert_eq!(preview.chars().count(), CRON_RESULT_PREVIEW_CHARS + 1);
        assert!(preview.ends_with('…'));
    }
}
