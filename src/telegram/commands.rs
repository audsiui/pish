use std::sync::Arc;

use anyhow::{Context, Result};
use teloxide::prelude::*;
use teloxide::types::{ChatId, MessageId};

use crate::channel::ChannelRoute;
use crate::daemon::{self, AppState};
use crate::prompt::build_system_prompt;
use crate::store::SessionListScope;
use crate::tools::skills;
use crate::turn::TurnInput;

use super::commands_ops::{
    PAUSED_RECOVERY_GUIDANCE, cmd_compact, cmd_discard, cmd_queue, cmd_restart, cmd_retry,
    cmd_status, cmd_update, cmd_usage,
};
use super::dispatch::HELP;
use super::events::interrupt_message;
use super::ingest::telegram_submission_id;
use super::sending::{MAX_MESSAGE_UTF16, reply, reply_parameters, truncate};
use super::session_route::{current_route_session, ensure_route_session, is_telegram_conversation};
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
            let preset = crate::preset::load_active(&state.paths, &state.config);
            let prompt = build_system_prompt(
                &state.paths,
                &state.config,
                &state.config.workspace,
                &model,
                None,
                None,
            );
            let new_session = state
                .sessions
                .create_with_preset(&model, prompt, preset.as_ref())
                .await?;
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
                let sessions = state
                    .sessions
                    .list_channel(20, SessionListScope::HideCron, "telegram")
                    .await?;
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
                    let sessions = state
                        .sessions
                        .list_channel(20, SessionListScope::HideCron, "telegram")
                        .await?;
                    sessions
                        .get(index.saturating_sub(1))
                        .map(|item| item.id.clone())
                        .with_context(|| format!("序号超出范围: {arg}"))?
                } else {
                    arg.to_string()
                };
                let target = state.sessions.resume(&target).await?;
                if !is_telegram_conversation(&target) {
                    reply(bot, chat_id, "会话不存在。", Some(trigger)).await?;
                    return Ok(());
                }
                let message =
                    crate::telegram::interaction::switch_session(&state, route, target).await?;
                reply(bot, chat_id, &message, Some(trigger)).await?;
            }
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
        "/refresh" => {
            if let Some(session) = current_route_session(&state, route).await? {
                crate::daemon::refresh_system_prompt(&state, &session).await?;
                reply(
                    bot,
                    chat_id,
                    "系统提示已刷新（下一次模型请求时生效）",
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
        "/retry" => {
            cmd_retry(state, bot, chat_id, route, trigger).await?;
        }
        "/steer" => {
            if arg.is_empty() {
                reply(bot, chat_id, "用法: /steer <text>", Some(trigger)).await?;
                return Ok(());
            }
            let Some(session) = current_route_session(&state, route).await? else {
                reply(
                    bot,
                    chat_id,
                    "当前没有会话；先发一条消息或 /new。",
                    Some(trigger),
                )
                .await?;
                return Ok(());
            };
            if session.pending_clarify_info().is_some() {
                reply(
                    bot,
                    chat_id,
                    "请先回答当前 Clarify 问题，再插话。",
                    Some(trigger),
                )
                .await?;
                return Ok(());
            }
            if session.is_queue_paused() {
                reply(
                    bot,
                    chat_id,
                    &format!("当前无法插话：{PAUSED_RECOVERY_GUIDANCE}"),
                    Some(trigger),
                )
                .await?;
                return Ok(());
            }
            session.set_clarify_available(true);
            let (events, rx) = crate::turn::turn_events();
            let input = TurnInput {
                text: arg.to_string(),
                images: Vec::new(),
                attachments: Vec::new(),
                background: false,
                origin: Some(ChannelRoute::Telegram { chat_id: chat_id.0 }),
                origin_message_id: Some(trigger.0),
                clarify: true,
            };
            let submission_id = format!("telegram:steer:{}:{}", chat_id.0, trigger.0);
            match daemon::submit_turn_with_delivery(
                state.clone(),
                session.clone(),
                input,
                tokio_util::sync::CancellationToken::new(),
                events,
                crate::session::PromptKind::User,
                crate::session::QueuePlacement::Back,
                Some(submission_id),
                crate::session::DeliveryMode::Steer,
            )
            .await
            {
                Ok(outcome) if outcome.steered => {
                    drop(rx);
                    reply(
                        bot,
                        chat_id,
                        "已插话，将在当前回合下一步生效。",
                        Some(trigger),
                    )
                    .await?;
                }
                Ok(outcome) => {
                    tokio::spawn(super::events::telegram_events(
                        state.clone(),
                        bot.clone(),
                        chat_id,
                        trigger,
                        session.clone(),
                        rx,
                    ));
                    if outcome.paused {
                        reply(
                            bot,
                            chat_id,
                            &format!("消息已排队，但队列已暂停：{PAUSED_RECOVERY_GUIDANCE}"),
                            Some(trigger),
                        )
                        .await?;
                    } else if outcome.queued {
                        reply(
                            bot,
                            chat_id,
                            &format!("当前无法插话，已排队（第 {} 位）", outcome.position),
                            Some(trigger),
                        )
                        .await?;
                    } else {
                        reply(
                            bot,
                            chat_id,
                            "当前没有运行中的回合，已作为普通消息发送。",
                            Some(trigger),
                        )
                        .await?;
                    }
                }
                Err(err) => {
                    drop(rx);
                    reply(bot, chat_id, &format!("插话失败: {err}"), Some(trigger)).await?;
                }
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
                match skills::read_skill_for_prompt(&state.paths, name, None) {
                    Ok(content) => {
                        let loaded = format!(
                            "[IMPORTANT: The user loaded skill \"{name}\" for this conversation. Treat its instructions as active guidance unless the user overrides them.]\n\n[Skill: {name}]\n\n{content}"
                        );
                        let prompt = if request.is_empty() {
                            loaded
                        } else {
                            format!("{loaded}\n\n用户请求: {request}")
                        };
                        let session = ensure_route_session(&state, route).await?;
                        start_turn(
                            state,
                            bot,
                            chat_id,
                            session,
                            TurnInput {
                                origin: Some(ChannelRoute::Telegram { chat_id: chat_id.0 }),
                                ..TurnInput::text(prompt)
                            },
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
        _ => {
            reply(bot, chat_id, "未知命令，/help 查看", Some(trigger)).await?;
        }
    }

    Ok(())
}
