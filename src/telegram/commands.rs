use std::sync::Arc;

use anyhow::{Context, Result};
use teloxide::prelude::*;
use teloxide::types::{ChatId, MessageId};

use crate::daemon::AppState;
use crate::prompt::build_system_prompt;
use crate::tools::skills;
use crate::turn::TurnInput;

use super::commands_ops::{
    cmd_compact, cmd_discard, cmd_memory, cmd_queue, cmd_restart, cmd_status, cmd_update, cmd_usage,
};
use super::cron_commands::cron_command;
use super::dispatch::HELP;
use super::events::interrupt_message;
use super::ingest::telegram_submission_id;
use super::sending::{MAX_MESSAGE_UTF16, reply, reply_parameters, truncate};
use super::session_route::{current_route_session, ensure_route_session};
use super::turn_start::start_turn;

pub(crate) async fn handle_command(
    state: Arc<AppState>,
    bot: &Bot,
    chat_id: ChatId,
    route: &str,
    text: &str,
    trigger: MessageId,
) -> Result<()> {
    let mut parts = text.splitn(2, ' ');
    let command = parts.next().unwrap_or("");
    let arg = parts.next().unwrap_or("").trim();

    match command {
        "/start" => {
            reply(
                bot,
                chat_id,
                "pish 已连接。直接发消息，或 /help 查看命令。",
                Some(trigger),
            )
            .await?;
        }
        "/id" => {
            let text = match state.config.telegram.allowed_user_id {
                Some(id) => format!("当前 Telegram 用户 ID: {id}"),
                None => "尚未配置 Telegram 用户 ID。".to_string(),
            };
            reply(bot, chat_id, &text, Some(trigger)).await?;
        }
        "/help" => {
            reply(bot, chat_id, HELP, Some(trigger)).await?;
        }
        "/new" => {
            let model = state.config.model.clone();
            let prompt = build_system_prompt(
                &state.paths,
                &state.config,
                &state.config.workspace,
                &model,
                None,
                None,
            );
            let new_session = state.sessions.create(&model, prompt).await?;
            state.sessions.set_route(route, &new_session.id).await?;
            reply(
                bot,
                chat_id,
                &format!("新会话: {}", new_session.id),
                Some(trigger),
            )
            .await?;
        }
        "/resume" => {
            if arg.is_empty() {
                let sessions = state.sessions.list(20, false).await?;
                if sessions.is_empty() {
                    reply(bot, chat_id, "没有会话。", Some(trigger)).await?;
                } else {
                    bot.send_message(
                        chat_id,
                        truncate(
                            &crate::telegram::interaction::resume_prompt(&sessions),
                            MAX_MESSAGE_UTF16,
                        ),
                    )
                    .reply_markup(crate::telegram::interaction::resume_keyboard(&sessions))
                    .reply_parameters(reply_parameters(trigger))
                    .await?;
                }
            } else {
                let target = if let Ok(index) = arg.parse::<usize>() {
                    let sessions = state.sessions.list(20, false).await?;
                    sessions
                        .get(index.saturating_sub(1))
                        .map(|item| item.id.clone())
                        .with_context(|| format!("序号超出范围: {arg}"))?
                } else {
                    arg.to_string()
                };
                let target = state.sessions.resume(&target).await?;
                let message =
                    crate::telegram::interaction::switch_session(&state, route, target).await?;
                reply(bot, chat_id, &message, Some(trigger)).await?;
            }
        }
        "/delete" => {
            let Some(info) =
                crate::telegram::interaction::delete_target(&state, route, arg).await?
            else {
                reply(
                    bot,
                    chat_id,
                    "当前没有会话，或序号超出范围。",
                    Some(trigger),
                )
                .await?;
                return Ok(());
            };
            crate::telegram::interaction::send_delete_prompt(bot, chat_id, &info, trigger).await?;
        }
        "/search" => {
            if arg.is_empty() {
                reply(bot, chat_id, "用法: /search <query>", Some(trigger)).await?;
            } else {
                let rows = state
                    .sessions
                    .store()
                    .search_messages(arg, 20, crate::store::SearchOptions::default())
                    .await?;
                if rows.is_empty() {
                    reply(bot, chat_id, "没有匹配结果。", Some(trigger)).await?;
                } else {
                    let mut groups: Vec<(String, String, Vec<String>)> = Vec::new();
                    for row in rows {
                        let line = format!(
                            "  #{seq} {id} [{role}] {snippet}",
                            seq = row.seq,
                            id = row.message_id,
                            role = row.role,
                            snippet = row.snippet
                        );
                        match groups.iter_mut().find(|group| group.0 == row.session_id) {
                            Some(group) => group.2.push(line),
                            None => {
                                groups.push((row.session_id.clone(), row.title.clone(), vec![line]))
                            }
                        }
                    }
                    let mut text = String::new();
                    for (session_id, title, lines) in groups {
                        text.push_str(&format!("\n{title}  {session_id}\n"));
                        for line in lines.iter().take(3) {
                            text.push_str(line);
                            text.push('\n');
                        }
                    }
                    text.push_str(
                        "\n使用 /read <message_id> [window] 查看上下文；/resume <id> 恢复会话。",
                    );
                    reply(bot, chat_id, &text, Some(trigger)).await?;
                }
            }
        }
        "/history" => {
            let Some(session) = current_route_session(&state, route).await? else {
                reply(bot, chat_id, "当前没有会话。", Some(trigger)).await?;
                return Ok(());
            };
            let (limit, before_seq) = match parse_history_args(arg) {
                Ok(parsed) => parsed,
                Err(message) => {
                    reply(bot, chat_id, &message, Some(trigger)).await?;
                    return Ok(());
                }
            };
            let store = state.sessions.store();
            let (messages, has_more, oldest_seq) = if let Some(before_seq) = before_seq {
                let messages = store
                    .load_messages_before(&session.id, before_seq, limit)
                    .await?;
                (messages, false, None)
            } else {
                let all = store.load_messages(&session.id).await?;
                let start = all.len().saturating_sub(limit);
                let oldest = all.get(start).map(|message| message.seq);
                (all[start..].to_vec(), start > 0, oldest)
            };
            if messages.is_empty() {
                reply(bot, chat_id, "（没有可显示的历史）", Some(trigger)).await?;
                return Ok(());
            }
            let mut text = messages
                .iter()
                .map(|message| {
                    let content = truncate(&clean_message_text(&message.content), 400);
                    format!("[{role}] {content}", role = message.role)
                })
                .collect::<Vec<_>>()
                .join("\n");
            if has_more && let Some(oldest_seq) = oldest_seq {
                text.push_str(&format!(
                    "\n\n（更早消息: /history {limit} --before {oldest_seq}）"
                ));
            }
            reply(bot, chat_id, &text, Some(trigger)).await?;
        }
        "/read" => {
            let (message_id, window) = match parse_read_args(arg) {
                Ok(parsed) => parsed,
                Err(message) => {
                    reply(bot, chat_id, &message, Some(trigger)).await?;
                    return Ok(());
                }
            };
            let store = state.sessions.store();
            let Some(message) = store.load_message_by_id(message_id).await? else {
                reply(
                    bot,
                    chat_id,
                    &format!("消息不存在: {message_id}"),
                    Some(trigger),
                )
                .await?;
                return Ok(());
            };
            let messages = store
                .load_messages_around(&message.session_id, message_id, window)
                .await?;
            if messages.is_empty() {
                reply(
                    bot,
                    chat_id,
                    &format!("该消息没有可读取的上下文: {message_id}"),
                    Some(trigger),
                )
                .await?;
                return Ok(());
            }
            let text = messages
                .iter()
                .map(|row| {
                    let marker = if row.id == message_id { " ←" } else { "" };
                    format!(
                        "[{}] {}{marker}",
                        row.role,
                        truncate(&clean_message_text(&row.content), 2000)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            reply(bot, chat_id, &text, Some(trigger)).await?;
        }
        "/model" => {
            if arg.is_empty() {
                reply(bot, chat_id, "用法: /model <name>", Some(trigger)).await?;
            } else if let Some(session) = current_route_session(&state, route).await? {
                session.set_model(state.sessions.store(), arg).await?;
                crate::daemon::refresh_system_prompt(&state, &session).await?;
                reply(
                    bot,
                    chat_id,
                    &format!("模型已切换为 {arg}（仅当前会话）"),
                    Some(trigger),
                )
                .await?;
            } else {
                reply(
                    bot,
                    chat_id,
                    "当前没有会话；先发一条消息或 /new。",
                    Some(trigger),
                )
                .await?;
            }
        }
        "/reasoning" => {
            let session = current_route_session(&state, route).await?;
            let Some(session) = session else {
                reply(
                    bot,
                    chat_id,
                    "当前没有会话；先发一条消息或 /new。",
                    Some(trigger),
                )
                .await?;
                return Ok(());
            };
            if arg.is_empty() {
                let global = state
                    .config
                    .reasoning_effort
                    .map(|level| level.as_str().to_string())
                    .unwrap_or_else(|| "auto (provider default)".to_string());
                let session_line = session
                    .info()
                    .reasoning_effort
                    .unwrap_or_else(|| "auto (inherit)".to_string());
                reply(
                    bot,
                    chat_id,
                    &format!("session: {session_line}\nglobal: {global}"),
                    Some(trigger),
                )
                .await?;
            } else {
                let trimmed = arg.trim();
                let level = if trimmed.is_empty()
                    || trimmed.eq_ignore_ascii_case("auto")
                    || trimmed.eq_ignore_ascii_case("reset")
                {
                    None
                } else {
                    match crate::reasoning::ReasoningLevel::parse(trimmed) {
                        Ok(level) => Some(level),
                        Err(err) => {
                            reply(bot, chat_id, &format!("错误: {err}"), Some(trigger)).await?;
                            return Ok(());
                        }
                    }
                };
                session
                    .set_reasoning_effort(state.sessions.store(), level)
                    .await?;
                match level {
                    None => reply(bot, chat_id, "思考等级已恢复为继承全局", Some(trigger)).await?,
                    Some(level) => {
                        reply(
                            bot,
                            chat_id,
                            &format!("思考等级已设置为 {}（仅当前会话）", level.as_str()),
                            Some(trigger),
                        )
                        .await?;
                    }
                }
            }
        }
        "/title" => {
            if arg.is_empty() {
                reply(bot, chat_id, "用法: /title <text>", Some(trigger)).await?;
            } else if let Some(session) = current_route_session(&state, route).await? {
                session.set_title(state.sessions.store(), arg).await?;
                reply(bot, chat_id, "标题已更新", Some(trigger)).await?;
            } else {
                reply(
                    bot,
                    chat_id,
                    "当前没有会话；先发一条消息或 /new。",
                    Some(trigger),
                )
                .await?;
            }
        }
        "/stop" => {
            if let Some(session) = current_route_session(&state, route).await? {
                let outcome = session.interrupt(None);
                let killed = state.processes.kill_session(&session.id).await;
                let subagents = state.subagents.cancel_session(&session.id).await;
                reply(
                    bot,
                    chat_id,
                    &interrupt_message(&outcome, killed, subagents),
                    Some(trigger),
                )
                .await?;
            } else {
                reply(bot, chat_id, "当前没有会话。", Some(trigger)).await?;
            }
        }
        "/restart" => cmd_restart(state.clone(), bot, chat_id, arg, trigger).await?,
        "/update" => cmd_update(state.clone(), bot, chat_id, arg, trigger).await?,
        "/usage" => cmd_usage(state.clone(), bot, chat_id, route, trigger).await?,
        "/status" => cmd_status(state.clone(), bot, chat_id, route, trigger).await?,
        "/memory" => cmd_memory(state.clone(), bot, chat_id, arg, trigger).await?,
        "/discard" => cmd_discard(state.clone(), bot, chat_id, route, trigger).await?,
        "/queue" => cmd_queue(state.clone(), bot, chat_id, arg, route, trigger).await?,
        "/compact" => cmd_compact(state.clone(), bot, chat_id, route, trigger).await?,
        "/skill" => {
            if arg.is_empty() {
                let names = crate::tools::skills::skill_names(&state.paths);
                if names.is_empty() {
                    reply(bot, chat_id, "没有技能。", Some(trigger)).await?;
                } else {
                    reply(bot, chat_id, &names.join("\n"), Some(trigger)).await?;
                }
            } else {
                let mut skill_parts = arg.splitn(2, ' ');
                let name = skill_parts.next().unwrap_or("");
                let request = skill_parts.next().unwrap_or("").trim();
                match skills::read_skill(&state.paths, name, None) {
                    Ok(content) => {
                        let prompt = if request.is_empty() {
                            format!("[Skill: {name}]\n\n{content}")
                        } else {
                            format!("[Skill: {name}]\n\n{content}\n\n用户请求: {request}")
                        };
                        let session = ensure_route_session(&state, route).await?;
                        start_turn(
                            state,
                            bot,
                            chat_id,
                            session,
                            TurnInput::text(prompt),
                            telegram_submission_id(chat_id, trigger),
                            trigger,
                        )
                        .await?;
                    }
                    Err(err) => {
                        reply(bot, chat_id, &format!("错误: {err:#}"), Some(trigger)).await?;
                    }
                }
            }
        }
        "/learn" => {
            let prompt = crate::learn::build_prompt(arg);
            let session = ensure_route_session(&state, route).await?;
            start_turn(
                state,
                bot,
                chat_id,
                session,
                TurnInput::text(prompt),
                telegram_submission_id(chat_id, trigger),
                trigger,
            )
            .await?;
        }
        "/cron" => {
            let message = cron_command(&state, arg).await;
            reply(bot, chat_id, &message, Some(trigger)).await?;
        }
        _ => {
            reply(bot, chat_id, "未知命令，/help 查看", Some(trigger)).await?;
        }
    }

    Ok(())
}

pub(crate) fn clean_message_text(text: &str) -> String {
    text.chars()
        .filter(|ch| *ch == '\n' || *ch == '\t' || !ch.is_control())
        .collect()
}

pub(crate) fn parse_history_args(arg: &str) -> std::result::Result<(usize, Option<i64>), String> {
    let usage = "用法: /history [N] [--before <seq>]（N 为 1–100）";
    let mut limit = 100usize;
    let mut before_seq = None;
    let mut tokens = arg.split_whitespace();
    while let Some(token) = tokens.next() {
        if token == "--before" {
            let Some(value) = tokens.next() else {
                return Err(usage.to_string());
            };
            match value.parse::<i64>() {
                Ok(seq) if seq > 0 => before_seq = Some(seq),
                _ => return Err(usage.to_string()),
            }
            continue;
        }
        match token.parse::<usize>() {
            Ok(value) => limit = value.clamp(1, 100),
            Err(_) => return Err(usage.to_string()),
        }
    }
    Ok((limit, before_seq))
}

pub(crate) fn parse_read_args(arg: &str) -> std::result::Result<(&str, usize), String> {
    let usage = "用法: /read <message_id> [window]（window 为 1–20）";
    let mut tokens = arg.split_whitespace();
    let Some(message_id) = tokens.next() else {
        return Err(usage.to_string());
    };
    let window = match tokens.next() {
        None => 5,
        Some(value) => match value.parse::<usize>() {
            Ok(value) if (1..=20).contains(&value) => value,
            _ => return Err(usage.to_string()),
        },
    };
    Ok((message_id, window))
}
