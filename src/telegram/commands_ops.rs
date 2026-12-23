use std::sync::Arc;

use anyhow::Result;
use teloxide::prelude::*;
use teloxide::types::{ChatId, MessageId};
use tokio_util::sync::CancellationToken;

use crate::channel::ChannelRoute;
use crate::daemon::{self, AppState};
use crate::session::{PromptKind, QueuePlacement, retryable_text};
use crate::turn::TurnInput;

use super::events::{telegram_compaction_events, telegram_events};
use super::sending::{reply, send_markdown_path};
use super::session_route::current_route_session;

/// Guidance shown when the user sends or steers while a restart-interrupted
/// turn still pauses the session queue.
pub(crate) const PAUSED_RECOVERY_GUIDANCE: &str = "上一回合因程序重启或中断没有正常结束，结果可能不完整。发送 /retry 可重试上一轮，发送 /discard 可丢弃未知回合并继续。已有排队消息时，请先用 /queue clear 清空再 /retry；/status 可查看当前状态。";

/// Telegram `/retry`: rewind the latest user-originated turn and immediately
/// resend its text and images as a fresh turn. After a restart-interrupted turn
/// it first marks the unknown admission interrupted and resumes the queue, then
/// rewinds and resends the last real prompt (skipping the recovery notice). On
/// submit failure the archived rows are restored so the transcript is never
/// left truncated.
pub(crate) async fn cmd_retry(
    state: Arc<AppState>,
    bot: &Bot,
    chat_id: ChatId,
    route: &str,
    trigger: MessageId,
) -> Result<()> {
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
    let _lock = state.sessions.lock_session_ops(&session.id).await;
    let submission_id = format!("telegram:retry:{}:{}", chat_id.0, trigger.0);
    if let Some(existing) = state
        .sessions
        .store()
        .admission_by_submission(&session.id, &submission_id)
        .await?
    {
        if matches!(existing.status.as_str(), "unknown" | "interrupted")
            && session.is_queue_paused()
        {
            reply(
                bot,
                chat_id,
                "上次重试提交尚未完成（上一回合仍处于恢复暂停）；请在恢复指引中选择 /discard 丢弃未知回合，或重新发送 /retry。",
                Some(trigger),
            )
            .await?;
            return Ok(());
        }
        // Telegram redelivered the same /retry update: the first one already
        // rewound and submitted, so the transcript must not be cut again.
        log::info!(
            "Telegram 忽略重复重试请求: 会话={} 提交={submission_id}",
            session.id
        );
        return Ok(());
    }
    let target = match session.recovery_retry_target(None) {
        Ok(target) => target,
        Err(err) => {
            reply(bot, chat_id, &format!("无法重试：{err}"), Some(trigger)).await?;
            return Ok(());
        }
    };
    if let Err(err) = session
        .validate_recovery_retry(state.sessions.store(), &target)
        .await
    {
        reply(bot, chat_id, &format!("无法重试：{err}"), Some(trigger)).await?;
        return Ok(());
    }
    let images = match crate::attachments::load_images(
        &state.paths.attachments,
        &session.id,
        target.attachments_json.as_deref(),
    ) {
        Ok(images) => images,
        Err(err) => {
            reply(
                bot,
                chat_id,
                &format!("无法重试：原消息的图片附件无法读取: {err:#}"),
                Some(trigger),
            )
            .await?;
            return Ok(());
        }
    };
    let input = TurnInput {
        text: retryable_text(&target.content).to_string(),
        images,
        attachments: crate::attachments::parse_stored_files(target.files_json.as_deref()),
        background: false,
        origin: Some(ChannelRoute::Telegram { chat_id: chat_id.0 }),
        origin_message_id: Some(trigger.0),
        clarify: true,
    };
    let archived = match session
        .rewind_to_message(state.sessions.store(), &target)
        .await
    {
        Ok(archived) => archived,
        Err(err) => {
            reply(bot, chat_id, &format!("撤回失败：{err:#}"), Some(trigger)).await?;
            return Ok(());
        }
    };
    let recovered = match daemon::resolve_recovery_pause(&state, &session).await {
        Ok(recovered) => recovered,
        Err(err) => {
            if let Err(restore_err) = session
                .restore_rewind(state.sessions.store(), &archived)
                .await
            {
                log::error!("解除恢复暂停失败后恢复撤回消息失败: {restore_err:#}");
            }
            reply(
                bot,
                chat_id,
                &format!("无法解除恢复暂停：{err:#}"),
                Some(trigger),
            )
            .await?;
            return Ok(());
        }
    };
    session.set_clarify_available(true);
    let (events, event_rx) = crate::turn::turn_events();
    tokio::spawn(telegram_events(
        state.clone(),
        bot.clone(),
        chat_id,
        trigger,
        session.clone(),
        event_rx,
    ));
    match daemon::submit_turn(
        state.clone(),
        session.clone(),
        input,
        CancellationToken::new(),
        events,
        PromptKind::User,
        QueuePlacement::Back,
        Some(submission_id),
    )
    .await
    {
        Ok(outcome) => {
            log::info!(
                "Telegram 撤回并重试: 会话={} 原消息={} 归档数={} 已启动={} 已排队={} 恢复暂停={}",
                session.id,
                target.id,
                archived.len(),
                outcome.started,
                outcome.queued,
                recovered.resolved,
            );
            if outcome.queued {
                reply(
                    bot,
                    chat_id,
                    &format!("已撤回上一轮，并排队（第 {} 位）", outcome.position),
                    Some(trigger),
                )
                .await?;
            }
        }
        Err(err) => {
            log::warn!(
                "Telegram 重试提交失败，恢复已撤回消息: 会话={} 错误={err}",
                session.id
            );
            if let Err(restore_err) = session
                .restore_rewind(state.sessions.store(), &archived)
                .await
            {
                log::error!("恢复已撤回的 Telegram 消息失败: {restore_err:#}");
            }
            if let Err(rollback_err) =
                daemon::rollback_recovery_pause(&state, &session, &recovered).await
            {
                log::error!("重试提交失败后回滚恢复暂停失败: {rollback_err:#}");
            }
            reply(
                bot,
                chat_id,
                &format!("重试提交失败，已恢复原消息与恢复暂停状态：{err}"),
                Some(trigger),
            )
            .await?;
        }
    }
    Ok(())
}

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
    // 更新前先按当前版本补全磁盘配置，避免新版本新增配置项缺失；已有值不改。
    match crate::config::Config::complete(&state.paths) {
        Ok(added) if !added.is_empty() => {
            log::info!("已自动补全配置项: {}", added.join(", "));
        }
        Ok(_) => {}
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
    }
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
    *state.update.lock().expect("lock poisoned") = info.clone();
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

pub(crate) async fn cmd_discard(
    state: Arc<AppState>,
    bot: &Bot,
    chat_id: ChatId,
    route: &str,
    trigger: MessageId,
) -> Result<()> {
    if let Some(session) = current_route_session(&state, route).await? {
        let _lock = state.sessions.lock_session_ops(&session.id).await;
        let resolved = state.sessions.resolve_unknown(&session.id).await?;
        if let Ok(session) = state.sessions.resume(&session.id).await {
            daemon::start_next_queued(&state, &session);
        }
        let text = if resolved > 0 {
            format!("已丢弃 {resolved} 个未知回合并恢复队列")
        } else {
            "当前没有待丢弃的未知回合".to_string()
        };
        reply(bot, chat_id, &text, Some(trigger)).await?;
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
