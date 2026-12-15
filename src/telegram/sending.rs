use std::path::Path;

use anyhow::{Context, Result, bail};
use teloxide::prelude::*;
use teloxide::types::{ChatId, InputFile, MessageId, ParseMode, ReplyParameters};

use crate::config::TelegramConfig;

use super::chunk::utf16_len;
use super::client::TelegramClient;
use super::markdown::{strip_markdown_v2, to_markdown_v2};
use super::rich;
use super::send_errors::{SendError, fallback_allowed};

/// The reply header that hangs an answer under the message that triggered it.
/// `allow_sending_without_reply` keeps the answer deliverable when the trigger
/// is deleted: Telegram drops the header instead of failing the send.
pub(crate) fn reply_parameters(message_id: MessageId) -> ReplyParameters {
    ReplyParameters::new(message_id).allow_sending_without_reply()
}

/// Render a reply once, then split the rendered text.
///
/// Rendering per chunk would re-parse raw markdown for every part (twice, once
/// to measure and once to send), so a long reply would pay the full CommonMark
/// walk several times and could still lose an entity emitted across a cut.
pub(crate) fn render_markdown_chunks(text: &str) -> (Vec<String>, bool) {
    let formatted = to_markdown_v2(text);
    let chunks = crate::telegram::chunk::split_formatted_markdown(&formatted, MAX_MESSAGE_UTF16);
    let oversized = chunks
        .iter()
        .any(|chunk| utf16_len(chunk) > MAX_MESSAGE_UTF16);
    (chunks, oversized)
}

/// Deliver a reply as MarkdownV2 messages, or as one `.md` document when it does
/// not fit the message protocol (too many parts, or a part no split can shrink).
pub(crate) async fn send_markdown_path(
    bot: &Bot,
    chat_id: ChatId,
    text: &str,
    reply_to: Option<MessageId>,
) -> Result<Option<i32>> {
    let (chunks, oversized) = render_markdown_chunks(text);
    if oversized || chunks.len() > MAX_SPLIT_MESSAGES {
        return send_document(bot, chat_id, text, reply_to).await;
    }
    // Only the first part carries the header: the rest are continuations of the
    // same answer, not separate replies.
    let mut last_id = None;
    for (index, chunk) in chunks.iter().enumerate() {
        let anchor = if index == 0 { reply_to } else { None };
        last_id = send_formatted_or_plain(bot, chat_id, chunk, anchor).await?;
    }
    Ok(last_id)
}

pub(crate) async fn send_document(
    bot: &Bot,
    chat_id: ChatId,
    text: &str,
    reply_to: Option<MessageId>,
) -> Result<Option<i32>> {
    let file = InputFile::memory(text.as_bytes().to_vec()).file_name("reply.md");
    let mut request = bot.send_document(chat_id, file);
    if let Some(message_id) = reply_to {
        request = request.reply_parameters(reply_parameters(message_id));
    }
    let message = request
        .await
        .map_err(|err| anyhow::Error::new(SendError::from_teloxide(&err)))?;
    Ok(Some(message.id.0))
}

/// Whether a reply is worth a rich message: only the constructs MarkdownV2
/// degrades, never CJK unless asked, never math inside `<details>`.
pub(crate) fn rich_ok(config: &TelegramConfig, text: &str) -> bool {
    config.rich_messages
        && !rich::disabled()
        && rich::needs_rich_rendering(text)
        && (config.allow_cjk_rich_messages || !rich::has_cjk(text))
        && !rich::has_details_math_crash_shape(text)
}

/// One rich part: the raw markdown a fallback sends, plus the normalized text it
/// was measured with. Normalizing once here keeps the send path from redoing the
/// whole normalization just to measure the same part again.
#[derive(Debug)]
pub(crate) struct RenderedRichPart {
    pub(crate) raw: String,
    pub(crate) normalized: String,
}

/// Split a rich-eligible reply into raw parts whose *normalized* text still fits
/// one `sendRichMessage`; the raw part is what a MarkdownV2 fallback sends, so a
/// rich refusal never loses the table it was made for.
pub(crate) fn prepare_rich_parts(text: &str) -> Vec<RenderedRichPart> {
    let mut limit = rich::RICH_MAX_CHARS;
    for _ in 0..8 {
        let raw = rich::split_rich_markdown(text, limit);
        let rendered = raw
            .into_iter()
            .map(|raw| {
                let normalized = rich::normalize_rich(&raw);
                RenderedRichPart { raw, normalized }
            })
            .collect::<Vec<_>>();
        let worst = rendered
            .iter()
            .map(|part| part.normalized.chars().count())
            .max()
            .unwrap_or(0);
        if worst <= rich::RICH_MAX_CHARS {
            return rendered;
        }
        let next = (limit * rich::RICH_MAX_CHARS / worst).max(1);
        if next >= limit {
            break;
        }
        limit = next;
    }
    rich::split_rich_markdown(text, rich::RICH_MAX_CHARS / 2)
        .into_iter()
        .map(|raw| {
            let normalized = rich::normalize_rich(&raw);
            RenderedRichPart { raw, normalized }
        })
        .collect()
}

/// Send one rich part; a refusal falls back to the same raw markdown through the
/// chunking path, a failure that may have landed is reported for the outbox.
pub(crate) async fn send_one_rich_or_fallback(
    bot: &Bot,
    config: &TelegramConfig,
    chat_id: ChatId,
    part: &RenderedRichPart,
    reply_to: Option<MessageId>,
) -> Result<Option<i32>> {
    if part.normalized.chars().count() <= rich::RICH_MAX_CHARS {
        match rich::send_rich_message(config, chat_id.0, &part.normalized, reply_to).await {
            Ok(id) => return Ok(id),
            Err(error) => {
                log::warn!(
                    "telegram rich send failed kind={:?} message={}",
                    error.kind,
                    error.message.chars().take(200).collect::<String>()
                );
                if !fallback_allowed(error.kind) {
                    return Err(anyhow::Error::new(error));
                }
            }
        }
    }
    send_markdown_path(bot, chat_id, &part.raw, reply_to).await
}

/// Send one already-rendered chunk as MarkdownV2; a refusal the formatting caused
/// is resent as plain text with the markers stripped, so the reader never sees
/// `**` or `|`. A failure that may already be in the chat is reported instead of
/// resent.
pub(crate) async fn send_formatted_or_plain(
    bot: &Bot,
    chat_id: ChatId,
    markdown: &str,
    reply_to: Option<MessageId>,
) -> Result<Option<i32>> {
    let mut request = bot
        .send_message(chat_id, markdown)
        .parse_mode(ParseMode::MarkdownV2);
    if let Some(message_id) = reply_to {
        request = request.reply_parameters(reply_parameters(message_id));
    }
    match request.await {
        Ok(message) => Ok(Some(message.id.0)),
        Err(err) => {
            let error = SendError::from_teloxide(&err);
            log::warn!(
                "telegram markdown send failed kind={:?} message={}",
                error.kind,
                error.message.chars().take(200).collect::<String>()
            );
            if !fallback_allowed(error.kind) {
                return Err(anyhow::Error::new(error));
            }
            let plain = strip_markdown_v2(markdown);
            // The plain fallback keeps the anchor: a formatting refusal must
            // not cost the reply header.
            let mut request = bot.send_message(chat_id, &plain);
            if let Some(message_id) = reply_to {
                request = request.reply_parameters(reply_parameters(message_id));
            }
            match request.await {
                Ok(message) => Ok(Some(message.id.0)),
                Err(err) => Err(anyhow::Error::new(SendError::from_teloxide(&err))),
            }
        }
    }
}

/// Cron and other pushes with no triggering message: always a plain send.
pub async fn send_text(
    client: &TelegramClient,
    config: &TelegramConfig,
    chat_id: i64,
    text: &str,
) -> Result<()> {
    send_text_with_id(client, config, chat_id, text, None)
        .await
        .map(|_| ())
}

/// Send one message and return its Telegram id, so the outbox can record the
/// delivery. Large replies become a document; both paths return the id.
pub async fn send_text_with_id(
    client: &TelegramClient,
    config: &TelegramConfig,
    chat_id: i64,
    text: &str,
    reply_to: Option<MessageId>,
) -> Result<Option<i32>> {
    ensure_allowed_chat(config, chat_id)?;
    let bot = &client.bot;
    let chat = ChatId(chat_id);
    if rich_ok(config, text) {
        let parts = prepare_rich_parts(text);
        if parts.len() <= MAX_SPLIT_MESSAGES {
            // Only the first part carries the header; the rest continue it.
            let mut last_id = None;
            for (index, part) in parts.iter().enumerate() {
                let anchor = if index == 0 { reply_to } else { None };
                last_id = send_one_rich_or_fallback(bot, config, chat, part, anchor).await?;
            }
            return Ok(last_id);
        }
        return send_document(bot, chat, text, reply_to).await;
    }
    send_markdown_path(bot, chat, text, reply_to).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TelegramMediaKind {
    Photo,
    Animation,
    Voice,
    Audio,
    Video,
    Document,
}

pub(crate) fn media_kind(path: &Path) -> TelegramMediaKind {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match extension.as_str() {
        "jpg" | "jpeg" | "png" | "webp" => TelegramMediaKind::Photo,
        "gif" => TelegramMediaKind::Animation,
        "ogg" | "oga" | "opus" => TelegramMediaKind::Voice,
        "mp3" | "m4a" => TelegramMediaKind::Audio,
        "mp4" | "mov" | "m4v" | "webm" => TelegramMediaKind::Video,
        _ => TelegramMediaKind::Document,
    }
}

pub async fn send_file(
    client: &TelegramClient,
    config: &TelegramConfig,
    chat_id: i64,
    path: &Path,
    reply_to: Option<MessageId>,
) -> Result<()> {
    ensure_allowed_chat(config, chat_id)?;
    let metadata =
        std::fs::metadata(path).with_context(|| format!("读取文件失败: {}", path.display()))?;
    if !metadata.is_file() {
        bail!("不是普通文件: {}", path.display());
    }
    ensure_file_size(metadata.len(), MAX_UPLOAD_BYTES, "Telegram 上传")?;
    let bot = &client.bot;
    let chat = ChatId(chat_id);
    let kind = media_kind(path);
    // Every media kind answers the same trigger, so each arm carries the anchor.
    let anchor = reply_to;
    let result = match kind {
        TelegramMediaKind::Photo => {
            let mut request = bot.send_photo(chat, InputFile::file(path));
            if let Some(message_id) = anchor {
                request = request.reply_parameters(reply_parameters(message_id));
            }
            request.await.map(|_| ())
        }
        TelegramMediaKind::Animation => {
            let mut request = bot.send_animation(chat, InputFile::file(path));
            if let Some(message_id) = anchor {
                request = request.reply_parameters(reply_parameters(message_id));
            }
            request.await.map(|_| ())
        }
        TelegramMediaKind::Voice => {
            let mut request = bot.send_voice(chat, InputFile::file(path));
            if let Some(message_id) = anchor {
                request = request.reply_parameters(reply_parameters(message_id));
            }
            request.await.map(|_| ())
        }
        TelegramMediaKind::Audio => {
            let mut request = bot.send_audio(chat, InputFile::file(path));
            if let Some(message_id) = anchor {
                request = request.reply_parameters(reply_parameters(message_id));
            }
            request.await.map(|_| ())
        }
        TelegramMediaKind::Video => {
            let mut request = bot.send_video(chat, InputFile::file(path));
            if let Some(message_id) = anchor {
                request = request.reply_parameters(reply_parameters(message_id));
            }
            request.await.map(|_| ())
        }
        TelegramMediaKind::Document => {
            let mut request = bot.send_document(chat, InputFile::file(path));
            if let Some(message_id) = anchor {
                request = request.reply_parameters(reply_parameters(message_id));
            }
            request.await.map(|_| ())
        }
    };
    if let Err(err) = result {
        let err = SendError::from_teloxide(&err);
        if kind == TelegramMediaKind::Document {
            return Err(anyhow::Error::new(err));
        }
        log::warn!(
            "Telegram {kind:?} 发送失败，降级为 document: {err} ({})",
            path.display()
        );
        let mut request = bot.send_document(chat, InputFile::file(path));
        if let Some(message_id) = anchor {
            request = request.reply_parameters(reply_parameters(message_id));
        }
        request
            .await
            .map_err(|err| anyhow::Error::new(SendError::from_teloxide(&err)))?;
    }
    Ok(())
}

pub(crate) fn ensure_allowed_chat(config: &TelegramConfig, chat_id: i64) -> Result<()> {
    if !config.enabled() {
        bail!("Telegram 未配置 token 或用户 ID");
    }
    let Some(allowed) = config.allowed_user_id else {
        bail!("Telegram 未配置白名单用户 ID");
    };
    if chat_id <= 0 || chat_id as u64 != allowed {
        bail!("Telegram 目标聊天不在白名单内: {chat_id}");
    }
    Ok(())
}

pub(crate) const MAX_DOWNLOAD_BYTES: u64 = 20 * 1024 * 1024;
pub(crate) const MAX_UPLOAD_BYTES: u64 = 50 * 1024 * 1024;
/// Past this many chunks a reply goes out as one `.md` file: hundreds of
/// back-to-back `sendMessage` calls trip Telegram flood control.
pub(crate) const MAX_SPLIT_MESSAGES: usize = 8;
pub(crate) const MAX_MESSAGE_UTF16: usize = 4096;

pub(crate) fn ensure_file_size(size: u64, limit: u64, operation: &str) -> Result<()> {
    if size > limit {
        bail!(
            "文件过大（{} 字节），超过 {operation} 上限 {} 字节",
            size,
            limit
        );
    }
    Ok(())
}

pub(crate) async fn reply(
    bot: &Bot,
    chat_id: ChatId,
    text: &str,
    reply_to: Option<MessageId>,
) -> Result<()> {
    let mut request = bot.send_message(chat_id, truncate(text, MAX_MESSAGE_UTF16));
    if let Some(message_id) = reply_to {
        request = request.reply_parameters(reply_parameters(message_id));
    }
    request
        .await
        .map_err(|err| anyhow::Error::new(SendError::from_teloxide(&err)))?;
    Ok(())
}

pub(crate) fn truncate(text: &str, limit: usize) -> String {
    if utf16_len(text) <= limit {
        return text.to_string();
    }
    let marker = "\n[truncated]";
    let budget = limit.saturating_sub(utf16_len(marker));
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let width = ch.len_utf16();
        if used + width > budget {
            break;
        }
        out.push(ch);
        used += width;
    }
    out.push_str(marker);
    out
}
