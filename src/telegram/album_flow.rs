use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use teloxide::prelude::*;
use teloxide::types::{ChatId, MessageId};

use crate::channel::ChannelRoute;
use crate::daemon::AppState;
use crate::turn::{ImageData, TurnInput};

use super::album::{AlbumBatch, AlbumMedia, album_submission_id, album_text};
use super::ingest::quote_prefix;
use super::media::{download_document, download_media_file, download_photo, image_document_mime};
use super::sending::reply;
use super::session_route::ensure_route_session;
use super::turn_start::start_turn;

/// Flush the buffered album once the debounce expires.
///
/// A later item of the same group bumps the generation, so a superseded timer
/// takes nothing and simply returns.
pub(crate) fn spawn_album_timer(
    state: Arc<AppState>,
    bot: Bot,
    chat_id: ChatId,
    generation: u64,
    delay_ms: u64,
) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        let album = state.telegram_albums.chat(chat_id);
        let batch = {
            let _gate = album.gate.lock().await;
            album.take(Some(generation))
        };
        if let Some(batch) = batch {
            let _ = flush_album(&state, &bot, chat_id, batch).await;
        }
    });
}

/// The message an album turn answers: its first member, matching the anchor the
/// turn itself carries.
fn album_anchor(batch: &AlbumBatch) -> Option<MessageId> {
    batch.items.first().map(|item| item.message_id)
}

/// Read one downloaded album picture into the turn's images.
pub(crate) async fn read_album_image(path: &Path, mime: &str, images: &mut Vec<ImageData>) {
    match tokio::fs::read(path).await {
        Ok(data) => images.push(ImageData {
            mime: mime.to_string(),
            data,
        }),
        Err(err) => log::warn!("telegram album read failed ({}): {err}", path.display()),
    }
}

/// Submit one buffered album as a single turn.
pub(crate) async fn flush_album(
    state: &Arc<AppState>,
    bot: &Bot,
    chat_id: ChatId,
    batch: AlbumBatch,
) -> Result<()> {
    let route = format!("telegram:{}", chat_id.0);
    let session = match ensure_route_session(state, &route).await {
        Ok(session) => session,
        Err(err) => {
            reply(
                bot,
                chat_id,
                &format!("错误: {err:#}"),
                album_anchor(&batch),
            )
            .await
            .ok();
            return Ok(());
        }
    };

    let mut images = Vec::new();
    let mut notes = String::new();
    for item in &batch.items {
        // One unreachable member must not lose the rest of the album.
        match &item.media {
            AlbumMedia::Photo(photo) => {
                match download_photo(bot, &state.paths, &session, photo).await {
                    Ok(path) => read_album_image(&path, "image/jpeg", &mut images).await,
                    Err(err) => log::warn!("telegram album download failed: {err:#}"),
                }
            }
            AlbumMedia::Document(document) => {
                match download_document(bot, &state.paths, &session, document).await {
                    Ok(path) => match image_document_mime(document) {
                        Some(mime) => read_album_image(&path, mime, &mut images).await,
                        None => notes.push_str(&format!("\n[file: {}]", path.display())),
                    },
                    Err(err) => log::warn!("telegram album download failed: {err:#}"),
                }
            }
            AlbumMedia::File { file, name, label } => {
                match download_media_file(bot, &state.paths, &session, file, name).await {
                    Ok(path) => notes.push_str(&format!("\n[{label}: {}]", path.display())),
                    Err(err) => log::warn!("telegram album download failed: {err:#}"),
                }
            }
        }
    }
    if images.is_empty() && notes.is_empty() {
        reply(
            bot,
            chat_id,
            "相册里的内容下载失败，已跳过这一组。",
            album_anchor(&batch),
        )
        .await
        .ok();
        return Ok(());
    }

    let first = &batch.items[0];
    let mut text = album_text(&batch.items, images.len());
    text.push_str(&notes);
    if let Some(reply_input) = &first.reply {
        text = format!(
            "{}{}",
            quote_prefix(state, chat_id, reply_input).await,
            text
        );
    }

    start_turn(
        Arc::clone(state),
        bot,
        chat_id,
        session,
        TurnInput {
            text,
            images,
            attachments: Vec::new(),
            background: false,
            origin: Some(ChannelRoute::Telegram { chat_id: chat_id.0 }),
            origin_message_id: Some(first.message_id.0),
            clarify: true,
        },
        album_submission_id(chat_id, &batch.group_id, first.message_id),
        first.message_id,
    )
    .await
}
