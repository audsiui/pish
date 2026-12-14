use std::sync::Arc;

use anyhow::Result;
use teloxide::prelude::*;
use teloxide::types::{ChatId, MessageId};

use crate::daemon::{self, AppState};
use crate::memory::{self, MemoryCommand, MemoryTarget};

use super::events::telegram_compaction_events;
use super::sending::{reply, send_markdown_path};
use super::session_route::current_route_session;

pub(crate) async fn cmd_restart(
    state: Arc<AppState>,
    bot: &Bot,
    chat_id: ChatId,
    arg: &str,
    trigger: MessageId,
) -> Result<()> {
    let force = match arg {
        "" => false,
        "force" => true,
        _ => {
            reply(bot, chat_id, "用法: /restart [force]", Some(trigger)).await?;
            return Ok(());
        }
    };
    if !force {
        let busy = state.sessions.busy_sessions();
        if !busy.is_empty() {
            reply(
                bot,
                chat_id,
                &format!(
                    "{}。为避免打断未完成回合，未重启。用 /restart force 强制重启。",
                    crate::handoff::format_busy(&busy)
                ),
                Some(trigger),
            )
            .await?;
            return Ok(());
        }
    }
    if !state.begin_handoff() {
        reply(
            bot,
            chat_id,
            "重启或更新已在进行中，请稍候。",
            Some(trigger),
        )
        .await?;
        return Ok(());
    }
    let launched = crate::handoff::prepare(
        &state.paths,
        &state.config,
        Some(chat_id.0),
        force,
        crate::handoff::HandoffAction::Restart,
        None,
    )
    .and_then(|request| crate::handoff::launch(&state.paths, request));
    if let Err(err) = launched {
        state.abort_handoff();
        reply(
            bot,
            chat_id,
            &format!("重启未执行：{err:#}\n旧 daemon 继续运行。"),
            Some(trigger),
        )
        .await?;
        return Ok(());
    }
    if let Err(err) = reply(
        bot,
        chat_id,
        "♻️ 正在重启 daemon…旧进程退出后会自动拉起；完成或失败都会在这里通知。",
        Some(trigger),
    )
    .await
    {
        // 回执失败也继续：helper 的 handoff.json 里已有 chat_id/token，
        // 成功/失败信息会直接由 helper 发送。
        log::warn!("发送重启回执失败: {err:#}");
    }
    state.shutdown.cancel();
    Ok(())
}

pub(crate) async fn cmd_update(
    state: Arc<AppState>,
    bot: &Bot,
    chat_id: ChatId,
    arg: &str,
    trigger: MessageId,
) -> Result<()> {
    let force = match arg {
        "" => false,
        "force" => true,
        _ => {
            reply(bot, chat_id, "用法: /update [force]", Some(trigger)).await?;
            return Ok(());
        }
    };
    // 用磁盘上的配置而不是启动快照：`pish config set update_repo` 之后
    // daemon 不会重载配置，拿快照会让用户按提示改完仍然无效。
    let repo = match crate::config::Config::load(&state.paths) {
        Ok(config) => config.update_repo,
        Err(err) => {
            reply(
                bot,
                chat_id,
                &format!("读取配置失败：{err:#}"),
                Some(trigger),
            )
            .await?;
            return Ok(());
        }
    };
    let Some(repo) = repo.filter(|repo| !repo.trim().is_empty()) else {
        reply(
            bot,
            chat_id,
            "未配置 update_repo；运行 pish setup 或 pish config set update_repo owner/name。",
            Some(trigger),
        )
        .await?;
        return Ok(());
    };
    if let Err(err) = crate::update::ensure_managed_install(force) {
        // 该错误文案是给命令行写的（--force）；Telegram 里只有 /update force。
        let hint = if force {
            ""
        } else {
            "\n在 Telegram 里用 /update force 可跳过开发构建检查。"
        };
        reply(
            bot,
            chat_id,
            &format!("无法自动更新：{err:#}{hint}"),
            Some(trigger),
        )
        .await?;
        return Ok(());
    }
    // 版本查询是阻塞 HTTP：放到阻塞线程池，别卡住 Telegram 轮询。
    let checked = {
        let paths = state.paths.clone();
        let repo_for_check = repo.clone();
        tokio::task::spawn_blocking(move || crate::update::check_and_cache(&paths, &repo_for_check))
            .await
    };
    let info = match checked {
        Ok(Ok(info)) => info,
        Ok(Err(err)) => {
            reply(
                bot,
                chat_id,
                &format!("检查更新失败：{err:#}；daemon 继续运行。"),
                Some(trigger),
            )
            .await?;
            return Ok(());
        }
        Err(err) => {
            reply(
                bot,
                chat_id,
                &format!("检查更新失败：{err}；daemon 继续运行。"),
                Some(trigger),
            )
            .await?;
            return Ok(());
        }
    };
    // 与后台检查共享同一份内存状态，否则 /status 会一直显示旧结论（最长 24 小时）。
    if let Ok(mut guard) = state.update.lock() {
        *guard = info.clone();
    }
    let busy = state.sessions.busy_sessions();
    match update_gate(&info, &busy, force) {
        UpdateGate::Latest => {
            reply(
                bot,
                chat_id,
                &format!("已是最新版本 v{}。", info.current_version),
                Some(trigger),
            )
            .await?;
            return Ok(());
        }
        UpdateGate::Busy => {
            reply(
                bot,
                chat_id,
                &format!(
                    "{}。为避免打断未完成回合，未更新。用 /update force 强制更新。",
                    crate::handoff::format_busy(&busy)
                ),
                Some(trigger),
            )
            .await?;
            return Ok(());
        }
        UpdateGate::Proceed => {}
    }
    if !state.begin_handoff() {
        reply(
            bot,
            chat_id,
            "重启或更新已在进行中，请稍候。",
            Some(trigger),
        )
        .await?;
        return Ok(());
    }
    let launched = crate::handoff::prepare(
        &state.paths,
        &state.config,
        Some(chat_id.0),
        force,
        crate::handoff::HandoffAction::Update,
        Some(repo),
    )
    .and_then(|request| crate::handoff::launch(&state.paths, request));
    if let Err(err) = launched {
        state.abort_handoff();
        reply(
            bot,
            chat_id,
            &format!("更新未执行：{err:#}\n旧 daemon 继续运行。"),
            Some(trigger),
        )
        .await?;
        return Ok(());
    }
    let target = info.latest_version.as_deref().unwrap_or("新版本");
    if let Err(err) = reply(
        bot,
        chat_id,
        &format!("⬆️ 正在更新到 v{target}…daemon 会短暂离线，完成后会在这里通知。"),
        Some(trigger),
    )
    .await
    {
        // 回执失败也继续：helper 的 handoff.json 里已有 chat_id/token。
        log::warn!("发送更新回执失败: {err:#}");
    }
    state.shutdown.cancel();
    Ok(())
}

pub(crate) async fn cmd_usage(
    state: Arc<AppState>,
    bot: &Bot,
    chat_id: ChatId,
    route: &str,
    trigger: MessageId,
) -> Result<()> {
    if let Some(session) = current_route_session(&state, route).await? {
        let report = crate::report::session_report(&state, &session).await?;
        let _ = send_markdown_path(
            bot,
            chat_id,
            &crate::report::usage_markdown(&report),
            Some(trigger),
        )
        .await?;
    } else {
        reply(bot, chat_id, "当前没有会话。", Some(trigger)).await?;
    }
    Ok(())
}

pub(crate) async fn cmd_status(
    state: Arc<AppState>,
    bot: &Bot,
    chat_id: ChatId,
    route: &str,
    trigger: MessageId,
) -> Result<()> {
    let runtime = crate::report::RuntimeReport::collect(&state).await?;
    let session = current_route_session(&state, route).await?;
    let (report, to_ack) = match session {
        Some(session) => {
            let interrupted = session.info().interrupted_at.is_some();
            let report = crate::report::session_report(&state, &session).await?;
            (Some(report), interrupted.then_some(session))
        }
        None => (None, None),
    };
    let _ = send_markdown_path(
        bot,
        chat_id,
        &crate::report::status_markdown(&runtime, report.as_ref()),
        Some(trigger),
    )
    .await?;
    if let Some(session) = to_ack
        && let Err(err) = session.clear_interrupted(state.sessions.store()).await
    {
        log::warn!("清理 interrupted_at 失败: {err:#}");
    }
    Ok(())
}

pub(crate) async fn cmd_memory(
    state: Arc<AppState>,
    bot: &Bot,
    chat_id: ChatId,
    arg: &str,
    trigger: MessageId,
) -> Result<()> {
    if arg.is_empty() {
        let memory = memory::overview(&state.paths, MemoryTarget::Memory)?;
        let user = memory::overview(&state.paths, MemoryTarget::User)?;
        reply(bot, chat_id, &format!("{memory}\n\n{user}"), Some(trigger)).await?;
    } else {
        match memory::parse_command_argument(arg) {
            Ok(MemoryCommand::Add { target, content }) => {
                memory::append(&state.paths, target, content)?;
                let mut text = "已写入记忆（新会话生效）".to_string();
                // The write already succeeded; a failed overlap read must not
                // turn it into an error.
                if let Ok(similar) =
                    memory::similar_entries(&state.paths, target, &[content.to_string()])
                    && !similar.is_empty()
                {
                    text.push_str(&format!("\n注意：已有相似条目：{}", similar.join("；")));
                }
                reply(bot, chat_id, &text, Some(trigger)).await?;
            }
            Ok(MemoryCommand::Remove { target, content }) => {
                let label = target_label(target);
                let operation = memory::MemoryOperation {
                    action: "remove".to_string(),
                    content: None,
                    old_text: Some(content.to_string()),
                };
                match memory::apply_operations(&state.paths, target, &[operation]) {
                    Ok(_) => {
                        reply(
                            bot,
                            chat_id,
                            &format!("已删除{label}（新会话生效）"),
                            Some(trigger),
                        )
                        .await?;
                    }
                    Err(err) => {
                        let text = match err.kind {
                            "no_match" => format!(
                                "没有找到匹配的{label}条目；先用 /memory 查看原文，再复制其中一段。"
                            ),
                            "ambiguous" => {
                                format!("匹配到多条{label}条目；请提供更具体的原文。")
                            }
                            _ => format!("删除{label}失败：{}", err.message),
                        };
                        reply(bot, chat_id, &text, Some(trigger)).await?;
                    }
                }
            }
            Err(_) => {
                reply(
                    bot,
                    chat_id,
                    "用法: /memory | /memory add <text> | /memory user <text> | /memory remove <text> | /memory user remove <text>",
                    Some(trigger),
                )
                .await?;
            }
        }
    }
    Ok(())
}

/// Chinese name of a memory store, for chat replies.
fn target_label(target: MemoryTarget) -> &'static str {
    match target {
        MemoryTarget::Memory => "记忆",
        MemoryTarget::User => "用户画像",
    }
}

pub(crate) async fn cmd_discard(
    state: Arc<AppState>,
    bot: &Bot,
    chat_id: ChatId,
    route: &str,
    trigger: MessageId,
) -> Result<()> {
    if let Some(session) = current_route_session(&state, route).await? {
        let resolved = state.sessions.resolve_unknown(&session.id).await?;
        if let Ok(session) = state.sessions.resume(&session.id).await {
            daemon::start_next_queued(&state, &session);
        }
        reply(
            bot,
            chat_id,
            &format!("已丢弃 {resolved} 个未知回合"),
            Some(trigger),
        )
        .await?;
    } else {
        reply(bot, chat_id, "当前没有会话。", Some(trigger)).await?;
    }
    Ok(())
}

pub(crate) async fn cmd_queue(
    state: Arc<AppState>,
    bot: &Bot,
    chat_id: ChatId,
    arg: &str,
    route: &str,
    trigger: MessageId,
) -> Result<()> {
    if let Some(session) = current_route_session(&state, route).await? {
        let mut parts = arg.splitn(2, ' ');
        let action = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("").trim();
        match action {
            "" | "list" => {
                let items = session.queue_snapshot();
                if items.is_empty() {
                    reply(bot, chat_id, "队列为空。", Some(trigger)).await?;
                } else {
                    let mut text = format!(
                        "队列（{}）:\n取消某条: /queue cancel <n>；清空: /queue clear",
                        items.len()
                    );
                    for item in items {
                        text.push_str(&format!(
                            "\n{}. [{}] {}",
                            item.position, item.kind, item.text_preview
                        ));
                    }
                    reply(bot, chat_id, &text, Some(trigger)).await?;
                }
            }
            "cancel" => {
                let Ok(position) = rest.parse::<usize>() else {
                    reply(bot, chat_id, "用法: /queue cancel <n>", Some(trigger)).await?;
                    return Ok(());
                };
                let Some(item) = session
                    .queue_snapshot()
                    .into_iter()
                    .find(|item| item.position == position)
                else {
                    reply(
                        bot,
                        chat_id,
                        &format!("没有第 {position} 条排队消息。"),
                        Some(trigger),
                    )
                    .await?;
                    return Ok(());
                };
                match session.remove_queued(&item.admission_id) {
                    Some((index, prompt)) => {
                        let cancelled = state
                            .sessions
                            .store()
                            .cancel_admission(&prompt.admission_id, "user cancelled")
                            .await?;
                        if cancelled {
                            daemon::start_next_queued(&state, &session);
                            reply(bot, chat_id, "已取消该排队消息。", Some(trigger)).await?;
                        } else {
                            session.restore_queued_at(index, prompt);
                            reply(bot, chat_id, "该消息已开始运行，无法取消。", Some(trigger))
                                .await?;
                        }
                    }
                    None => {
                        reply(bot, chat_id, "该消息已不在队列中。", Some(trigger)).await?;
                    }
                }
            }
            "clear" => {
                let prompts = session.clear_queue();
                let mut cancelled = 0usize;
                for (index, prompt) in prompts.into_iter().enumerate() {
                    if state
                        .sessions
                        .store()
                        .cancel_admission(&prompt.admission_id, "queue cleared")
                        .await?
                    {
                        cancelled += 1;
                    } else {
                        session.restore_queued_at(index, prompt);
                    }
                }
                reply(
                    bot,
                    chat_id,
                    &format!("已清空队列（取消 {cancelled} 条）。"),
                    Some(trigger),
                )
                .await?;
            }
            _ => {
                reply(
                    bot,
                    chat_id,
                    "用法: /queue [list] | /queue cancel <n> | /queue clear",
                    Some(trigger),
                )
                .await?;
            }
        }
    } else {
        reply(bot, chat_id, "当前没有会话。", Some(trigger)).await?;
    }
    Ok(())
}

pub(crate) async fn cmd_compact(
    state: Arc<AppState>,
    bot: &Bot,
    chat_id: ChatId,
    route: &str,
    trigger: MessageId,
) -> Result<()> {
    if let Some(session) = current_route_session(&state, route).await? {
        let (events, rx) = crate::turn::turn_events();
        tokio::spawn(telegram_compaction_events(
            state.clone(),
            chat_id,
            trigger,
            rx,
        ));
        match crate::compression::start_compaction(state.clone(), session, events).await {
            Ok(turn_id) => {
                reply(
                    bot,
                    chat_id,
                    &format!("压缩已开始（{turn_id}）"),
                    Some(trigger),
                )
                .await?;
            }
            Err(err) => {
                reply(bot, chat_id, &format!("错误: {err:#}"), Some(trigger)).await?;
            }
        }
    } else {
        reply(bot, chat_id, "当前没有会话。", Some(trigger)).await?;
    }
    Ok(())
}

pub(crate) enum UpdateGate {
    Latest,
    Busy,
    Proceed,
}

/// `/update` 是否真的要在本回合做更新。
pub(crate) fn update_gate(
    info: &crate::update::UpdateInfo,
    busy: &[String],
    force: bool,
) -> UpdateGate {
    if !info.available {
        UpdateGate::Latest
    } else if !force && !busy.is_empty() {
        UpdateGate::Busy
    } else {
        UpdateGate::Proceed
    }
}
