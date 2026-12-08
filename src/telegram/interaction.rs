//! Telegram inline pickers: the button surface for `/resume`, `/delete` and
//! (later) agent questions. Text commands stay in `telegram.rs`; this module
//! owns callback data, keyboards and the callback handler so the two surfaces
//! do not grow into each other.
//!
//! Callback data is the only state these pickers need: every action carries
//! the id it acts on, so a stale button fails visibly ("已过期") instead of
//! silently acting on the wrong row. Telegram caps callback data at 64 bytes;
//! a session id is 36, so the prefixes below stay well inside it.

use anyhow::{Context, Result};
use std::sync::Arc;
use teloxide::prelude::*;
use teloxide::types::{ChatId, InlineKeyboardButton, InlineKeyboardMarkup, MessageId};

use crate::config::TelegramConfig;
use crate::daemon::AppState;
use crate::session::{PendingClarifyInfo, Session, SessionInfo};
use crate::telegram::{
    MAX_MESSAGE_UTF16, current_route_session, reply, reply_parameters, truncate,
};

const RESUME: &str = "pk:rs:";
const DELETE_YES: &str = "pk:dyes:";
const DELETE_NO: &str = "pk:dno:";
const CLARIFY: &str = "cl:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerAction {
    Resume(String),
    DeleteYes(String),
    DeleteNo(String),
    Clarify {
        session_id: String,
        clarify_id: String,
        action: ClarifyAction,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClarifyAction {
    Choose(usize),
    Toggle(usize),
    Send,
    Other,
    Skip,
}

/// Parse one callback payload. Unknown prefixes return `None` so a future
/// surface can share the dispatcher without this module guessing at its data.
pub fn parse(data: &str) -> Option<PickerAction> {
    if let Some(id) = data.strip_prefix(RESUME) {
        return Some(PickerAction::Resume(id.to_string()));
    }
    if let Some(id) = data.strip_prefix(DELETE_YES) {
        return Some(PickerAction::DeleteYes(id.to_string()));
    }
    if let Some(id) = data.strip_prefix(DELETE_NO) {
        return Some(PickerAction::DeleteNo(id.to_string()));
    }
    parse_clarify(data)
}

/// `cl:<session_id>:<clarify_id>:<token>`: the session is embedded so a
/// callback works even after the chat's route moved to another session.
fn parse_clarify(data: &str) -> Option<PickerAction> {
    let rest = data.strip_prefix(CLARIFY)?;
    let mut parts = rest.splitn(3, ':');
    let session_id = parts.next()?;
    let clarify_id = parts.next()?;
    let token = parts.next()?;
    let action = match token {
        "go" => ClarifyAction::Send,
        "other" => ClarifyAction::Other,
        "skip" => ClarifyAction::Skip,
        _ => {
            let mut chars = token.chars();
            let kind = chars.next()?;
            let index = chars.as_str().parse::<usize>().ok()?;
            match kind {
                'i' => ClarifyAction::Choose(index),
                't' => ClarifyAction::Toggle(index),
                _ => return None,
            }
        }
    };
    Some(PickerAction::Clarify {
        session_id: session_id.to_string(),
        clarify_id: clarify_id.to_string(),
        action,
    })
}

/// One row per session, newest first as returned by the store.
pub fn resume_keyboard(sessions: &[SessionInfo]) -> InlineKeyboardMarkup {
    let rows = sessions
        .iter()
        .enumerate()
        .map(|(index, session)| {
            vec![InlineKeyboardButton::callback(
                format!("{}. {}", index + 1, button_label(&session.title)),
                format!("{RESUME}{}", session.id),
            )]
        })
        .collect::<Vec<_>>();
    InlineKeyboardMarkup::new(rows)
}

pub fn delete_confirm_keyboard(session_id: &str) -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(vec![vec![
        InlineKeyboardButton::callback("确认删除", format!("{DELETE_YES}{session_id}")),
        InlineKeyboardButton::callback("取消", format!("{DELETE_NO}{session_id}")),
    ]])
}

/// The listing text that sits above `resume_keyboard`.
pub fn resume_prompt(sessions: &[SessionInfo]) -> String {
    format!(
        "选择要恢复的会话（共 {} 个）：\n点按钮即可；也可以继续用 /resume <序号|id>。",
        sessions.len()
    )
}

/// The confirmation text for `/delete` and the button path.
pub fn delete_prompt(info: &SessionInfo) -> String {
    format!(
        "删除会话《{}》？\n{}\n\n此操作不可撤销；会话中的附件也会一起删除。",
        title_or_id(info),
        info.id
    )
}

/// Switch the chat's route to *target* and report the same warning the text
/// command shows. The route write is the point of no return, so the caller
/// can treat its error as the user-visible failure.
pub async fn switch_session(state: &AppState, route: &str, target: Arc<Session>) -> Result<String> {
    state.sessions.set_route(route, &target.id).await?;
    let info = target.info();
    let mut message = format!("已恢复会话: {}", info.id);
    if let Some(when) = info.interrupted_at.as_deref() {
        message.push_str(&format!(
            "\n提示: 上一回合在 {when} 因 daemon 中断结束；未完成部分可能不完整，未完成的工具调用会标记为结果未知。"
        ));
        if let Err(err) = target.clear_interrupted(state.sessions.store()).await {
            log::warn!("清理 interrupted_at 失败: {err:#}");
        }
    }
    Ok(message)
}

/// Resolve a `/delete` argument (sequence number or id) without deleting.
pub async fn delete_target(
    state: &AppState,
    route: &str,
    arg: &str,
) -> Result<Option<SessionInfo>> {
    let target = if arg.trim().is_empty() {
        state
            .sessions
            .store()
            .get_route(route)
            .await?
            .map(|id| id.to_string())
    } else if let Ok(index) = arg.trim().parse::<usize>() {
        state
            .sessions
            .list(20, false)
            .await?
            .get(index.saturating_sub(1))
            .map(|item| item.id.clone())
    } else {
        Some(arg.trim().to_string())
    };
    let Some(target) = target else {
        return Ok(None);
    };
    match state.sessions.get(&target).await {
        Ok(session) => Ok(Some(session.info())),
        Err(_) => Ok(None),
    }
}

/// The callback_query endpoint. Every branch answers the query (a button with
/// no answer keeps spinning), then edits the card so the outcome is visible.
pub async fn handle_callback(
    state: Arc<AppState>,
    config: TelegramConfig,
    bot: Bot,
    query: CallbackQuery,
) -> Result<()> {
    let Some(data) = query.data.as_deref() else {
        let _ = bot.answer_callback_query(query.id).await;
        return Ok(());
    };
    let Some(action) = parse(data) else {
        let _ = bot
            .answer_callback_query(query.id)
            .text("这个按钮已失效")
            .await;
        return Ok(());
    };
    if !authorized(&config, &query) {
        let _ = bot.answer_callback_query(query.id).await;
        return Ok(());
    }
    let Some(message) = query.message.as_ref() else {
        let _ = bot.answer_callback_query(query.id).await;
        return Ok(());
    };
    let chat = message.chat();
    if !chat.is_private() {
        let _ = bot.answer_callback_query(query.id).await;
        return Ok(());
    }
    let chat_id = chat.id;
    let message_id = message.id();
    let route = format!("telegram:{}", chat_id.0);

    match action {
        PickerAction::Resume(session_id) => match state.sessions.resume(&session_id).await {
            Ok(target) => match switch_session(&state, &route, target).await {
                Ok(text) => {
                    edit_card(&bot, chat_id, message_id, &text, None).await;
                    let _ = bot.answer_callback_query(query.id).text("已恢复").await;
                }
                Err(err) => {
                    let _ = bot
                        .answer_callback_query(query.id)
                        .text(format!("恢复失败: {err:#}"))
                        .await;
                }
            },
            Err(_) => {
                expired(
                    &bot,
                    &query,
                    chat_id,
                    message_id,
                    "这个会话已不存在，请重新 /resume",
                )
                .await;
            }
        },
        PickerAction::DeleteYes(session_id) => {
            let was_current = state
                .sessions
                .store()
                .get_route(&route)
                .await?
                .is_some_and(|current| current == session_id);
            match state.sessions.delete(&session_id).await {
                Ok(()) => {
                    if was_current {
                        let _ = state.sessions.store().delete_route(&route).await;
                    }
                    edit_card(
                        &bot,
                        chat_id,
                        message_id,
                        &format!("已删除会话: {session_id}"),
                        None,
                    )
                    .await;
                    let _ = bot.answer_callback_query(query.id).text("已删除").await;
                }
                Err(err) => {
                    // Not an expiry: say what actually went wrong.
                    edit_card(
                        &bot,
                        chat_id,
                        message_id,
                        &format!("删除失败: {err:#}"),
                        None,
                    )
                    .await;
                    let _ = bot.answer_callback_query(query.id).text("删除失败").await;
                }
            }
        }
        PickerAction::Clarify {
            session_id,
            clarify_id,
            action,
        } => {
            handle_clarify_callback(
                &state,
                &bot,
                &query,
                chat_id,
                message_id,
                &session_id,
                &clarify_id,
                action,
            )
            .await;
        }
        PickerAction::DeleteNo(session_id) => {
            edit_card(
                &bot,
                chat_id,
                message_id,
                &format!("已取消删除。\n{session_id}"),
                None,
            )
            .await;
            let _ = bot.answer_callback_query(query.id).text("已取消").await;
        }
    }
    Ok(())
}

fn authorized(config: &TelegramConfig, query: &CallbackQuery) -> bool {
    if config.allowed_user_id != Some(query.from.id.0) {
        return false;
    }
    query
        .message
        .as_ref()
        .map(|message| message.chat())
        .is_some_and(|chat| {
            chat.is_private()
                && chat.id.0 > 0
                && chat.id.0 as u64 == config.allowed_user_id.unwrap_or_default()
        })
}

async fn expired(
    bot: &Bot,
    query: &CallbackQuery,
    chat_id: ChatId,
    message_id: MessageId,
    text: &str,
) {
    edit_card(bot, chat_id, message_id, text, None).await;
    let _ = bot
        .answer_callback_query(query.id.clone())
        .text("按钮已过期，请重新执行命令")
        .await;
}

async fn edit_card(
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    text: &str,
    markup: Option<InlineKeyboardMarkup>,
) {
    let request = bot.edit_message_text(chat_id, message_id, truncate(text, MAX_MESSAGE_UTF16));
    let result = match markup {
        Some(markup) => request.reply_markup(markup).await,
        None => request.await,
    };
    if let Err(err) = result {
        // Editing fails for a message older than 48 hours or deleted by the
        // user; the toast already told them the outcome.
        log::debug!("telegram edit_message_text failed: {err}");
    }
}

fn title_or_id(info: &SessionInfo) -> &str {
    if info.title.trim().is_empty() {
        &info.id
    } else {
        info.title.trim()
    }
}

/// Button labels are capped by Telegram (64 bytes); keep the title readable
/// and let the id live in the callback payload instead.
fn button_label(title: &str) -> String {
    // Button text is capped by Telegram and may not carry newlines/control
    // characters; 20 characters also stays inside the byte budget for CJK.
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        return "（无标题）".to_string();
    }
    let mut out: String = title.chars().take(20).collect();
    if title.chars().count() > 20 {
        out.push('…');
    }
    out
}

/// `/delete` entry shared by the text command and the button flow.
pub async fn send_delete_prompt(
    bot: &Bot,
    chat_id: ChatId,
    info: &SessionInfo,
    reply_to: MessageId,
) -> Result<()> {
    bot.send_message(chat_id, truncate(&delete_prompt(info), MAX_MESSAGE_UTF16))
        .reply_markup(delete_confirm_keyboard(&info.id))
        .reply_parameters(reply_parameters(reply_to))
        .await
        .context("发送删除确认失败")?;
    Ok(())
}

/// Send the card for one pending question. The message id is returned so the
/// turn's event task can retire it when the question settles.
pub async fn send_clarify_card(
    bot: &Bot,
    chat_id: ChatId,
    session_id: &str,
    pending: &PendingClarifyInfo,
    reply_to: Option<MessageId>,
) -> Result<MessageId> {
    let mut request = bot.send_message(
        chat_id,
        truncate(&clarify_card_text(pending), MAX_MESSAGE_UTF16),
    );
    if let Some(markup) = clarify_keyboard(session_id, &pending.id, pending) {
        request = request.reply_markup(markup);
    }
    if let Some(reply_to) = reply_to {
        request = request.reply_parameters(reply_parameters(reply_to));
    }
    let message = request.await.context("发送提问卡片失败")?;
    Ok(message.id)
}

/// Send the question without buttons: the numbered fallback when the
/// keyboard card is rejected (flood control, network), so the user still sees
/// what is being asked and the typed-reply path still answers it.
pub async fn send_plain_clarify_card(
    bot: &Bot,
    chat_id: ChatId,
    text: &str,
    reply_to: Option<MessageId>,
) -> Result<MessageId> {
    let mut request = bot.send_message(chat_id, truncate(text, MAX_MESSAGE_UTF16));
    if let Some(reply_to) = reply_to {
        request = request.reply_parameters(reply_parameters(reply_to));
    }
    let message = request.await.context("发送纯文本提问失败")?;
    Ok(message.id)
}

/// Retire a card in place, keeping the question visible above the outcome.
pub async fn settle_clarify_card(
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    question: &str,
    reason: &str,
    detail: Option<&str>,
) {
    let status = match reason {
        "answered" => detail
            .map(|detail| format!("✅ 已回答：{detail}"))
            .unwrap_or_else(|| "✅ 已回答".to_string()),
        "skipped" => "⏭ 已跳过".to_string(),
        "timed_out" => "⏱ 已超时，本回合继续".to_string(),
        "cancelled" => "已取消".to_string(),
        "unavailable" => "没有人能回答这个提问".to_string(),
        other => other.to_string(),
    };
    edit_card(
        bot,
        chat_id,
        message_id,
        &format!("❓ {question}\n\n{status}"),
        None,
    )
    .await;
}

pub fn clarify_card_text(pending: &PendingClarifyInfo) -> String {
    let hint = match pending.choices.as_ref() {
        None => "",
        Some(_) if pending.multi_select => "可多选：点选项切换，选好后点「发送」。",
        Some(_) => "点按钮，或直接回复序号/选项；Other 可自由输入。",
    };
    crate::clarify_text::render_question(
        &pending.question,
        pending.choices.as_deref().unwrap_or(&[]),
        pending.index,
        pending.total,
        hint,
    )
}

fn clarify_keyboard(
    session_id: &str,
    clarify_id: &str,
    pending: &PendingClarifyInfo,
) -> Option<InlineKeyboardMarkup> {
    let choices = pending.choices.as_ref()?;
    let data = |token: String| format!("{CLARIFY}{session_id}:{clarify_id}:{token}");
    let mut rows = Vec::new();
    if pending.multi_select {
        for (index, _) in choices.iter().enumerate() {
            let mark = if pending.selected.contains(&index) {
                "☑"
            } else {
                "☐"
            };
            rows.push(vec![InlineKeyboardButton::callback(
                format!("{mark} {}", index + 1),
                data(format!("t{index}")),
            )]);
        }
        rows.push(vec![InlineKeyboardButton::callback(
            "发送",
            data("go".to_string()),
        )]);
    } else {
        for (index, _) in choices.iter().enumerate() {
            rows.push(vec![InlineKeyboardButton::callback(
                format!("{}", index + 1),
                data(format!("i{index}")),
            )]);
        }
    }
    rows.push(vec![
        InlineKeyboardButton::callback("Other（输入回答）", data("other".to_string())),
        InlineKeyboardButton::callback("跳过", data("skip".to_string())),
    ]);
    Some(InlineKeyboardMarkup::new(rows))
}

#[allow(clippy::too_many_arguments)]
async fn handle_clarify_callback(
    state: &AppState,
    bot: &Bot,
    query: &CallbackQuery,
    chat_id: ChatId,
    _message_id: MessageId,
    session_id: &str,
    clarify_id: &str,
    action: ClarifyAction,
) {
    let session = match state.sessions.get(session_id).await {
        Ok(session) => session,
        Err(_) => {
            toast(bot, query, "这个提问已结束").await;
            return;
        }
    };
    let Some(pending) = session.pending_clarify_info() else {
        toast(bot, query, "这个提问已结束").await;
        return;
    };
    if pending.id != clarify_id {
        toast(bot, query, "这个提问已更新").await;
        return;
    }
    if pending.chat_id.is_some_and(|allowed| allowed != chat_id.0) {
        toast(bot, query, "这个提问不属于当前会话").await;
        return;
    }
    match action {
        ClarifyAction::Choose(index) => {
            let Some(choices) = pending.choices.as_ref() else {
                toast(bot, query, "这个提问需要输入文本").await;
                return;
            };
            let Some(choice) = choices.get(index) else {
                toast(bot, query, "选项不存在").await;
                return;
            };
            if session
                .answer_clarify(clarify_id, vec![choice.clone()])
                .is_ok()
            {
                toast(bot, query, &format!("已选择：{choice}")).await;
            } else {
                toast(bot, query, "这个提问已结束").await;
            }
        }
        ClarifyAction::Toggle(index) => match session.toggle_clarify(clarify_id, index) {
            Ok(_) => match session.pending_clarify_info() {
                Some(updated) => {
                    if let Some(markup) = clarify_keyboard(session_id, clarify_id, &updated) {
                        let _ = bot
                            .edit_message_reply_markup(chat_id, _message_id)
                            .reply_markup(markup)
                            .await;
                    }
                    toast(bot, query, "已更新选择").await;
                }
                // Answered by a typed reply in the same instant: still answer
                // the query, or the button spins until the client gives up.
                None => toast(bot, query, "这个提问已结束").await,
            },
            Err(err) => toast(bot, query, &err).await,
        },
        ClarifyAction::Send => {
            let values = selected_labels(&pending);
            if values.is_empty() {
                toast(bot, query, "至少选择一个").await;
                return;
            }
            if session.answer_clarify(clarify_id, values).is_ok() {
                toast(bot, query, "已提交").await;
            } else {
                toast(bot, query, "这个提问已结束").await;
            }
        }
        ClarifyAction::Other => {
            if session.await_clarify_text(clarify_id).is_ok() {
                edit_card(
                    bot,
                    chat_id,
                    _message_id,
                    "❓ 请发送你的回答（作为 Other）。\n发送 /stop 可中断本回合。",
                    None,
                )
                .await;
                toast(bot, query, "请发送文本").await;
            } else {
                toast(bot, query, "这个提问已结束").await;
            }
        }
        ClarifyAction::Skip => {
            if session.answer_clarify(clarify_id, Vec::new()).is_ok() {
                toast(bot, query, "已跳过").await;
            } else {
                toast(bot, query, "这个提问已结束").await;
            }
        }
    }
}

/// Whether this message answers the pending question. An ordinary message does;
/// so does a reply to the card that carries the question. A reply to any other
/// message is a new question and must not be swallowed as an answer.
pub(crate) fn answers_pending(pending: &PendingClarifyInfo, reply_to: Option<i32>) -> bool {
    reply_to.is_none_or(|reply_to| pending.card_message_id == Some(reply_to))
}

/// Text fallback: the next plain message answers the pending question when it
/// is open-ended, after "Other", or resolves an option. `false` means the
/// message was not an answer (or the question was cancelled for it), so the
/// caller routes it as a normal message instead of dropping it. A `reply_to`
/// that points anywhere but the question card is a new question, not an answer.
///
/// The three fallback replies hang under `trigger`, the message that produced
/// them, so they read as answers to the reader instead of floating broadcasts.
pub async fn answer_pending_clarify(
    state: &AppState,
    bot: &Bot,
    route: &str,
    chat_id: ChatId,
    text: &str,
    reply_to: Option<i32>,
    trigger: MessageId,
) -> Result<bool> {
    if text.starts_with('/') {
        return Ok(false);
    }
    let Some(session) = current_route_session(state, route).await? else {
        return Ok(false);
    };
    let Some(pending) = session.pending_clarify_info() else {
        return Ok(false);
    };
    if pending.chat_id.is_some_and(|owner| owner != chat_id.0) {
        return Ok(false);
    }
    if !answers_pending(&pending, reply_to) {
        return Ok(false);
    }
    let choices = pending.choices.clone().unwrap_or_default();
    let values = match crate::clarify_text::parse_text_answer(
        &choices,
        pending.multi_select,
        pending.awaiting_text,
        text,
    ) {
        crate::clarify_text::TextAnswer::Answer(mut values) => {
            // Multi-select after "Other": the toggled boxes and the typed
            // answer travel together.
            if pending.multi_select && pending.awaiting_text {
                let mut merged = selected_labels(&pending);
                merged.append(&mut values);
                merged.dedup();
                values = merged;
            }
            values
        }
        crate::clarify_text::TextAnswer::InvalidSelection => {
            // Keep the question armed; the reply looked like a pick but did
            // not resolve, so the user gets another try.
            reply(bot, chat_id, &clarify_hint(&pending), Some(trigger)).await?;
            return Ok(true);
        }
        crate::clarify_text::TextAnswer::Prose => {
            // Unrelated text: a choice card cannot answer it, and leaving the
            // question armed would swallow the message (the tool holds the
            // turn). Cancel the question and let the message route normally.
            session.clear_clarify(&pending.id);
            reply(
                bot,
                chat_id,
                &format!("已取消提问「{}」；这条消息按新消息处理。", pending.question),
                Some(trigger),
            )
            .await?;
            return Ok(false);
        }
    };
    if session.answer_clarify(&pending.id, values).is_ok() {
        Ok(true)
    } else {
        reply(
            bot,
            chat_id,
            "这个提问已结束，这条消息按新消息处理。",
            Some(trigger),
        )
        .await?;
        Ok(false)
    }
}

fn selected_labels(pending: &PendingClarifyInfo) -> Vec<String> {
    let Some(choices) = pending.choices.as_ref() else {
        return Vec::new();
    };
    pending
        .selected
        .iter()
        .filter_map(|index| choices.get(*index).cloned())
        .collect()
}

fn clarify_hint(pending: &PendingClarifyInfo) -> String {
    format!(
        "这个提问还在等你回答：{}\n回复序号/选项，或点按钮；/stop 可中断本回合。",
        pending.question
    )
}

async fn toast(bot: &Bot, query: &CallbackQuery, text: &str) {
    let _ = bot
        .answer_callback_query(query.id.clone())
        .text(text.to_string())
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(id: &str, title: &str) -> SessionInfo {
        SessionInfo {
            id: id.to_string(),
            title: title.to_string(),
            model: "m".to_string(),
            created_at: String::new(),
            updated_at: String::new(),
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            cached_tokens: 0,
            reasoning_tokens: 0,
            estimated_cost_usd: 0.0,
            interrupted_at: None,
            last_exit_reason: None,
            last_error: None,
            queue_paused: false,
            compression_failures: 0,
            compression_cooldown_until: None,
            compression_ineffective: 0,
            compression_verdict_pending: false,
            compression_last_error: None,
            active_turn: None,
            reasoning_effort: None,
            kind: "user".to_string(),
            last_seq: 0,
        }
    }

    #[test]
    fn callback_data_round_trips_under_telegram_limit() {
        let id = "12345678-1234-1234-1234-123456789012";
        for payload in [
            format!("{RESUME}{id}"),
            format!("{DELETE_YES}{id}"),
            format!("{DELETE_NO}{id}"),
        ] {
            assert!(payload.len() <= 64, "{payload} is {} bytes", payload.len());
            assert!(parse(&payload).is_some(), "{payload}");
        }
        assert_eq!(
            parse(&format!("{RESUME}{id}")),
            Some(PickerAction::Resume(id.to_string()))
        );
        assert!(parse("pk:unknown").is_none());
    }

    fn pending(choices: Option<Vec<&str>>, multi_select: bool) -> PendingClarifyInfo {
        PendingClarifyInfo {
            id: "abc123".to_string(),
            question: "部署到哪？".to_string(),
            choices: choices.map(|choices| choices.into_iter().map(str::to_string).collect()),
            multi_select,
            index: 0,
            total: 1,
            chat_id: Some(42),
            selected: Vec::new(),
            awaiting_text: false,
            card_message_id: None,
        }
    }

    #[test]
    fn only_the_question_card_turns_a_reply_into_an_answer() {
        let mut card = pending(None, false);
        card.card_message_id = Some(900);
        assert!(answers_pending(&card, None));
        assert!(answers_pending(&card, Some(900)));
        assert!(!answers_pending(&card, Some(901)));

        // No rendered card means no id to point at: the reply is a new question.
        let mut unknown = card.clone();
        unknown.card_message_id = None;
        assert!(answers_pending(&unknown, None));
        assert!(!answers_pending(&unknown, Some(900)));
    }

    #[test]
    fn clarify_callback_data_stays_under_the_limit() {
        let session = "12345678-1234-1234-1234-123456789012";
        let data = format!("{CLARIFY}{session}:abcdefghij:i3");
        assert!(data.len() <= 64, "{data} is {} bytes", data.len());
        assert_eq!(
            parse(&data),
            Some(PickerAction::Clarify {
                session_id: session.to_string(),
                clarify_id: "abcdefghij".to_string(),
                action: ClarifyAction::Choose(3),
            })
        );
        for (token, action) in [
            ("t1", ClarifyAction::Toggle(1)),
            ("go", ClarifyAction::Send),
            ("other", ClarifyAction::Other),
            ("skip", ClarifyAction::Skip),
        ] {
            let data = format!("{CLARIFY}{session}:abcdefghij:{token}");
            assert_eq!(
                parse(&data),
                Some(PickerAction::Clarify {
                    session_id: session.to_string(),
                    clarify_id: "abcdefghij".to_string(),
                    action,
                }),
                "{data}"
            );
        }
        assert!(parse(&format!("{CLARIFY}{session}:id:bad")).is_none());
    }

    #[test]
    fn open_ended_question_has_no_keyboard() {
        let open = pending(None, false);
        assert!(clarify_keyboard("s", "q", &open).is_none());
        assert!(clarify_card_text(&open).contains("直接输入"));
    }

    #[test]
    fn card_marks_only_the_first_choice_as_recommended() {
        let pending = pending(Some(vec!["测试", "生产"]), false);
        let text = clarify_card_text(&pending);
        assert!(text.contains("1. 测试 (Recommended)"), "{text}");
        assert!(!text.contains("2. 生产 (Recommended)"), "{text}");
        let keyboard = clarify_keyboard("s", "q", &pending).unwrap();
        assert_eq!(keyboard.inline_keyboard.last().unwrap().len(), 2);
    }

    #[test]
    fn resume_keyboard_keeps_one_row_per_session_and_short_labels() {
        let long = "这是一个非常非常长的标题".repeat(10);
        let sessions = vec![session("a", &long), session("b", "")];
        let markup = resume_keyboard(&sessions);
        assert_eq!(markup.inline_keyboard.len(), 2);
        assert_eq!(markup.inline_keyboard[0].len(), 1);
        assert!(markup.inline_keyboard[0][0].text.chars().count() <= 24);
        assert_eq!(markup.inline_keyboard[1][0].text, "2. （无标题）");
    }
}
