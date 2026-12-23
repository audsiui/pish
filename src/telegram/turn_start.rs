use std::sync::Arc;

use anyhow::Result;
use teloxide::prelude::*;
use teloxide::types::{ChatId, MessageId};
use tokio_util::sync::CancellationToken;

use crate::daemon::{self, AppState};
use crate::session::Session;
use crate::turn::TurnInput;

use super::events::telegram_events;
use super::reactions::{REACTION_FAILED, set_reaction};

pub(crate) async fn start_turn(
    state: Arc<AppState>,
    bot: &Bot,
    chat_id: ChatId,
    session: Arc<Session>,
    input: TurnInput,
    submission_id: String,
    trigger: MessageId,
) -> Result<()> {
    // This bot renders `clarify` cards and answers them; the session's turns
    // snapshot that capability at start.
    session.set_clarify_available(true);
    let session_id = session.id.clone();
    let (events, event_rx) = crate::turn::turn_events();
    let event_bot = bot.clone();
    // The event task renders the clarify card and records its message id, so the
    // intake can tell an answer to that card from a new question.
    let event_session = Arc::clone(&session);
    tokio::spawn(telegram_events(
        state.clone(),
        event_bot,
        chat_id,
        trigger,
        event_session,
        event_rx,
    ));

    let cancel = CancellationToken::new();
    // `state` moves into the submit below; the reaction flag is needed after it.
    let reactions = state.config.telegram.reactions;
    // Serialize with /retry and /discard for this session so a new message
    // cannot race the recovery rewind/submit.
    let _lock = state.sessions.lock_session_ops(&session_id).await;
    match daemon::submit_turn(
        state,
        session,
        input,
        cancel,
        events,
        crate::session::PromptKind::User,
        crate::session::QueuePlacement::Back,
        Some(submission_id),
    )
    .await
    {
        Ok(outcome) => {
            log::info!(
                "Telegram 回合已提交: 会话={} pish会话={} admission={} 已启动={} 已排队={} 暂停={} 位置={}",
                chat_id.0,
                session_id,
                outcome.admission_id,
                outcome.started,
                outcome.queued,
                outcome.paused,
                outcome.position,
            );
            if outcome.paused {
                bot.send_message(
                    chat_id,
                    format!(
                        "消息已排队，但队列已暂停：{}",
                        super::commands_ops::PAUSED_RECOVERY_GUIDANCE
                    ),
                )
                .await?;
            } else if outcome.queued {
                bot.send_message(chat_id, format!("已排队（第 {} 位）", outcome.position))
                    .await?;
            }
        }
        Err(err) => {
            log::warn!(
                "Telegram 回合提交失败: 会话={} pish会话={} 错误={err}",
                chat_id.0,
                session_id,
            );
            // No event stream will ever deliver a terminal state here, so the
            // 👍/👎 has to be set on this path too.
            if reactions {
                set_reaction(bot, chat_id, trigger, Some(REACTION_FAILED)).await;
            }
            bot.send_message(chat_id, err).await?;
        }
    }
    Ok(())
}
