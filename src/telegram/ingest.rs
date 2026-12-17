use std::sync::Arc;

use anyhow::Result;
use teloxide::prelude::*;
use teloxide::types::{ChatId, MessageId};

use crate::channel::ChannelRoute;
use crate::config::TelegramConfig;
use crate::daemon::AppState;
use crate::turn::{ImageData, TurnInput};

use super::album::{AlbumBatch, AlbumItem, ReplyInput, media_attachment};
use super::album_flow::{flush_album, spawn_album_timer};
use super::commands::handle_command;
use super::media::{
    append_media_note, download_document, download_media_file, download_photo, image_document_mime,
};
use super::reactions::{REACTION_SEEN, set_reaction};
use super::sending::reply;
use super::session_route::ensure_route_session;
use super::turn_start::start_turn;

pub(crate) fn message_has_media(msg: &Message) -> bool {
    msg.photo().is_some()
        || msg.document().is_some()
        || msg.voice().is_some()
        || msg.audio().is_some()
        || msg.video().is_some()
        || msg.video_note().is_some()
        || msg.animation().is_some()
}

/// Longest quoted body injected into a turn: a wall of quoted text would crowd
/// out the actual question.
pub(crate) const QUOTE_MAX_CHARS: usize = 2000;

/// Used when the replied message's body cannot be recovered at all. A reply is
/// a fact about the conversation, so the prefix stays even without the text.
pub(crate) const QUOTE_UNAVAILABLE: &str = "[引用消息（仅作上下文，不是本次指令）: 引用消息的正文不可用：可能是图片/文件，或超过 7 天的旧消息]\n\n";

pub(crate) fn truncate_chars(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        None => text.to_string(),
        Some((index, _)) => format!("{}…", &text[..index]),
    }
}

/// The injection prefix for a quoted body.
pub(crate) fn quote_block(text: &str, selected: bool) -> String {
    let text = truncate_chars(text.trim(), QUOTE_MAX_CHARS);
    if selected {
        format!("[引用消息（仅作上下文，不是本次指令；选中片段）: 「{text}」]\n\n")
    } else {
        format!("[引用消息（仅作上下文，不是本次指令）: 「{text}」]\n\n")
    }
}

/// Resolve the replied message's body, falling back to the delivery record for
/// messages the bot sent itself (a rich message does not echo its text back).
pub(crate) async fn quote_prefix(state: &AppState, chat_id: ChatId, reply: &ReplyInput) -> String {
    let selected = reply.partial.is_some();
    let text = match (&reply.partial, &reply.full) {
        (Some(partial), _) => Some(partial.clone()),
        (None, Some(full)) => Some(full.clone()),
        (None, None) => state
            .sessions
            .store()
            .telegram_outbox_text(chat_id.0, i64::from(reply.id.0))
            .await
            .ok()
            .flatten()
            .filter(|text| !text.trim().is_empty()),
    };
    match text {
        Some(text) => quote_block(&text, selected),
        None => QUOTE_UNAVAILABLE.to_string(),
    }
}

/// The trigger message carries the acknowledgement: seen, done, failed.
pub(crate) async fn handle_message(
    state: Arc<AppState>,
    config: TelegramConfig,
    bot: Bot,
    msg: Message,
) -> Result<()> {
    let Some(user) = msg.from.as_ref() else {
        return Ok(());
    };
    let text = msg
        .text()
        .or_else(|| msg.caption())
        .unwrap_or("")
        .trim()
        .to_string();

    if config.allowed_user_id.is_none() {
        if msg.chat.is_private() && matches!(text.as_str(), "/id" | "/start") {
            reply(
                &bot,
                msg.chat.id,
                &format!(
                    "你的 Telegram 用户 ID 是 {}。\n把它填到 ~/.pish/config.json 的 telegram.allowed_user_id，或重新运行 pish setup。",
                    user.id.0
                ),
                Some(msg.id),
            )
            .await?;
        }
        return Ok(());
    }
    if config.allowed_user_id != Some(user.id.0) {
        return Ok(());
    }
    if !msg.chat.is_private() {
        return Ok(());
    }

    let chat_id = msg.chat.id;
    let route = format!("telegram:{}", chat_id.0);
    log::debug!(
        "Telegram 收到消息: 会话={} 消息={} 字符={} 媒体={} 命令={}",
        chat_id.0,
        msg.id.0,
        text.chars().count(),
        message_has_media(&msg),
        text.starts_with('/'),
    );

    // Commands are dispatched before any intake gate or media work so /stop
    // and status commands stay responsive while an upload is in flight.
    if text.starts_with('/') {
        log::info!(
            "Telegram 收到命令: 会话={} 消息={} 命令={}",
            chat_id.0,
            msg.id.0,
            text.split_whitespace().next().unwrap_or(""),
        );
        return handle_command(state, &bot, chat_id, &route, &text, msg.id).await;
    }

    // An album arrives as one update per item; buffering them turns the group
    // into a single turn. The gate only serializes the short in-memory
    // buffer/take steps; media downloads happen outside it so a slow upload
    // never blocks later messages.
    let album = state.telegram_albums.chat(chat_id);
    let group = msg.media_group_id().map(|group| group.0.clone());
    let debounce = state.config.telegram.album_debounce_ms;
    enum AlbumIntake {
        Album {
            generation: u64,
            previous: Option<AlbumBatch>,
        },
        Flush(Option<AlbumBatch>),
    }
    let intake = {
        let _intake_guard = album.gate.lock().await;
        // Every member is buffered, videos and documents included: an album
        // that mixes them still has to become one turn, and a member left to
        // the single-message path would flush the group instead.
        if let Some(group) = group.filter(|_| debounce > 0)
            && let Some(item) = AlbumItem::from_message(&msg)
        {
            // A different group means the previous album is complete: submit
            // it before starting to buffer this one.
            let previous = if album.pending_group().as_deref() != Some(group.as_str()) {
                album.take(None)
            } else {
                None
            };
            let generation = album.push(&group, item);
            AlbumIntake::Album {
                generation,
                previous,
            }
        } else {
            // Not an album item: close the pending album first so the chat
            // keeps the order in which its messages were sent.
            AlbumIntake::Flush(album.take(None))
        }
    };
    match intake {
        AlbumIntake::Album {
            generation,
            previous,
        } => {
            if let Some(batch) = previous {
                flush_album(&state, &bot, chat_id, batch).await?;
            }
            // The 👀 goes on the album's first message, once per group.
            if generation == 1 && state.config.telegram.reactions {
                let reaction_bot = bot.clone();
                let trigger_id = msg.id;
                tokio::spawn(async move {
                    set_reaction(&reaction_bot, chat_id, trigger_id, Some(REACTION_SEEN)).await;
                });
            }
            spawn_album_timer(state.clone(), bot.clone(), chat_id, generation, debounce);
            return Ok(());
        }
        AlbumIntake::Flush(Some(batch)) => {
            flush_album(&state, &bot, chat_id, batch).await?;
        }
        AlbumIntake::Flush(None) => {}
    }

    let reply = ReplyInput::from_message(&msg);

    // A pending question owns the next plain message: answer it here instead of
    // queueing a prompt the model would read as unrelated chatter. A reply that
    // points at the question card is still an answer; only a reply to some other
    // message starts a new turn. Commands and media take their normal path.
    if !text.is_empty()
        && !message_has_media(&msg)
        && crate::telegram::interaction::answer_pending_clarify(
            &state,
            &bot,
            &route,
            chat_id,
            &text,
            reply.as_ref().map(|reply| reply.id.0),
            msg.id,
        )
        .await?
    {
        return Ok(());
    }

    let session = ensure_route_session(&state, &route).await?;
    let mut input_text = text;
    let mut images = Vec::new();

    if let Some(photos) = msg.photo()
        && let Some(photo) = photos.last()
    {
        let path = download_photo(&bot, &state.paths, &session, photo).await?;
        images.push(ImageData {
            mime: "image/jpeg".to_string(),
            data: tokio::fs::read(&path).await?,
        });
        if input_text.is_empty() {
            input_text = "请查看这张图片".to_string();
        }
    } else if let Some(document) = msg.document() {
        let path = download_document(&bot, &state.paths, &session, document).await?;
        if let Some(mime) = image_document_mime(document) {
            images.push(ImageData {
                mime: mime.to_string(),
                data: tokio::fs::read(&path).await?,
            });
            if input_text.is_empty() {
                input_text = "请查看这张图片".to_string();
            }
        } else {
            if input_text.is_empty() {
                input_text = "请查看这个文件".to_string();
            }
            input_text.push_str(&format!("\n[file: {}]", path.display()));
        }
    } else if let Some((file, name, label)) = media_attachment(&msg) {
        let path = download_media_file(&bot, &state.paths, &session, &file, &name).await?;
        append_media_note(&mut input_text, label, &path);
    }

    // After the media branch on purpose: a picture without a caption already
    // fell back to its default text, and the prefix must not replace it.
    if let Some(reply) = &reply {
        let prefix = quote_prefix(&state, chat_id, reply).await;
        input_text = format!("{prefix}{input_text}");
    }

    if input_text.trim().is_empty() {
        return Ok(());
    }

    // Seen, not done: the reaction only turns into 👍/👎 once the turn reports
    // a terminal state, which a rejected or ignored message never does.
    if state.config.telegram.reactions {
        let reaction_bot = bot.clone();
        let trigger_id = msg.id;
        tokio::spawn(async move {
            set_reaction(&reaction_bot, chat_id, trigger_id, Some(REACTION_SEEN)).await;
        });
    }

    start_turn(
        state,
        &bot,
        chat_id,
        session,
        TurnInput {
            text: input_text,
            images,
            attachments: Vec::new(),
            background: false,
            origin: Some(ChannelRoute::Telegram { chat_id: chat_id.0 }),
            origin_message_id: Some(msg.id.0),
            clarify: true,
        },
        telegram_submission_id(chat_id, msg.id),
        msg.id,
    )
    .await
}

/// Telegram redelivers updates; this key makes the duplicate a no-op instead of
/// a second turn.
pub(crate) fn telegram_submission_id(chat_id: ChatId, message_id: MessageId) -> String {
    format!("telegram:{}:{}", chat_id.0, message_id.0)
}
