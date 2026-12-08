use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use teloxide::{
    net::Download,
    prelude::*,
    types::{
        BotCommand, ChatAction, ChatId, Document, FileMeta, InputFile, MessageId, ParseMode,
        PhotoSize, ReactionType,
    },
};
use tokio_util::sync::CancellationToken;

use crate::config::TelegramConfig;
use crate::daemon::{self, AppState};
use crate::memory::{self, MemoryTarget};
use crate::paths::PishPaths;
use crate::prompt::build_system_prompt;
use crate::session::{PendingClarifyInfo, Session};
use crate::telegram_album::{
    AlbumBatch, AlbumItem, AlbumMedia, ReplyInput, album_submission_id, album_text,
    media_attachment,
};
use crate::telegram_chunk::utf16_len;
use crate::telegram_markdown::{strip_markdown_v2, to_markdown_v2};
use crate::telegram_rich;
use crate::telegram_send_errors::{SendError, fallback_allowed};
use crate::tools::skills;
use crate::turn::{ImageData, TurnEvent, TurnInput};

/// The process-wide Telegram client: one `Bot`, one HTTP connection pool.
///
/// Building a `Bot` per send threw away the connection pool on every message, so
/// a multi-part reply opened a fresh TLS connection per part. One client per
/// daemon reuses the pool and keeps the token binding explicit.
pub struct TelegramClient {
    pub(crate) bot: Bot,
}

impl TelegramClient {
    pub fn new(config: &TelegramConfig) -> Result<Arc<Self>> {
        let client = teloxide::net::default_reqwest_settings()
            .pool_max_idle_per_host(8)
            .build()
            .context("构建 Telegram HTTP 客户端失败")?;
        #[cfg(test)]
        crate::perf::bump_bot_construction();
        Ok(Arc::new(Self {
            bot: Bot::with_client(config.bot_token.trim().to_string(), client),
        }))
    }
}

const HELP: &str = "\
/start            欢迎
/id               获取你的 Telegram 用户 ID
/help             命令列表
/new              新建会话
/resume [id|序号] 列出或恢复会话
/delete [id|序号] 删除当前或指定会话
/history [N] [--before <seq>] 查看当前会话历史（可向前翻页）
/search <query>   搜索历史消息
/read <id> [N]    读取某条消息前后的上下文（N 默认 5，最大 20）
/usage            查看当前会话用量、缓存命中与上下文
/model <name>     切换当前会话模型
/reasoning [level] 查看或设置思考等级（auto/none/minimal/low/medium/high/xhigh/max；auto = 不发送该字段，用提供商默认）
/title <text>     设置会话标题
/stop             中断当前回合
/restart [force]  重启 daemon；忙时默认拒绝
/update [force]   更新到最新版本；忙时默认拒绝
/status           显示 daemon 与会话状态
/memory           查看记忆
/memory add <text> 写记忆
/memory user <text> 写用户画像
/compact          压缩当前会话
/queue            查看/取消排队消息
/discard          丢弃未知回合并恢复队列
/skill [name]     列出或加载技能
/learn [request]  从代码/文档/对话中提炼技能
/cron list|show|add|create|pause|resume|remove|run|cancel|status|runs|incidents";

const COMMANDS: &[(&str, &str)] = &[
    ("start", "欢迎使用"),
    ("id", "获取 Telegram 用户 ID"),
    ("help", "命令列表"),
    ("new", "新建会话"),
    ("resume", "列出或恢复会话"),
    ("delete", "删除会话"),
    ("history", "查看当前会话历史"),
    ("search", "搜索历史消息"),
    ("read", "读取消息上下文"),
    ("usage", "查看 token 用量"),
    ("model", "切换当前会话模型"),
    ("reasoning", "查看或设置思考等级"),
    ("title", "设置会话标题"),
    ("stop", "中断当前回合"),
    ("restart", "重启 daemon"),
    ("update", "更新 pish 到最新版本"),
    ("status", "显示状态"),
    ("memory", "查看或写入记忆"),
    ("compact", "压缩当前会话"),
    ("queue", "查看/取消排队消息"),
    ("discard", "丢弃未知回合并恢复队列"),
    ("skill", "列出或加载技能"),
    ("learn", "从代码/文档/对话中提炼技能"),
    ("cron", "管理定时任务"),
];

pub async fn run(state: Arc<AppState>, config: TelegramConfig) -> Result<()> {
    let bot = state.telegram_client()?.bot.clone();
    state.set_telegram_health("running", None);
    log::info!("telegram long-poll starting");
    register_commands(&bot, config.allowed_user_id.is_none()).await;

    let handler = teloxide::dptree::entry()
        .branch(Update::filter_message().endpoint(on_message))
        .branch(Update::filter_callback_query().endpoint(on_callback));
    teloxide::dispatching::Dispatcher::builder(bot, handler)
        .dependencies(teloxide::dptree::deps![state, config])
        .build()
        .dispatch()
        .await;

    Ok(())
}

async fn on_message(
    state: Arc<AppState>,
    config: TelegramConfig,
    bot: Bot,
    msg: Message,
) -> std::result::Result<(), teloxide::RequestError> {
    let chat_id = msg.chat.id;
    let reply_bot = bot.clone();
    if let Err(err) = handle_message(state, config, bot, msg).await {
        log::warn!("telegram message failed: {err:#}");
        let _ = reply_bot
            .send_message(
                chat_id,
                truncate(&format!("错误: {err:#}"), MAX_MESSAGE_UTF16),
            )
            .await;
    }
    Ok(())
}

async fn on_callback(
    state: Arc<AppState>,
    config: TelegramConfig,
    bot: Bot,
    query: CallbackQuery,
) -> std::result::Result<(), teloxide::RequestError> {
    let query_id = query.id.clone();
    if let Err(err) =
        crate::telegram_interaction::handle_callback(state, config, bot.clone(), query).await
    {
        log::warn!("telegram callback failed: {err:#}");
        // A handler that fails before answering leaves the button spinning
        // until Telegram gives up; stop it here.
        let _ = bot.answer_callback_query(query_id).await;
    }
    Ok(())
}

async fn register_commands(bot: &Bot, allow_id: bool) {
    let commands = COMMANDS
        .iter()
        .filter(|(name, _)| *name != "id" || allow_id)
        .map(|(name, description)| BotCommand::new(*name, *description))
        .collect::<Vec<_>>();
    let count = commands.len();
    match bot.set_my_commands(commands).await {
        Ok(_) => log::info!("telegram command menu registered ({count} commands)"),
        Err(err) => log::warn!("telegram set_my_commands failed: {err}"),
    }
}

fn message_has_media(msg: &Message) -> bool {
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
const QUOTE_MAX_CHARS: usize = 2000;

/// Used when the replied message's body cannot be recovered at all. A reply is
/// a fact about the conversation, so the prefix stays even without the text.
const QUOTE_UNAVAILABLE: &str =
    "[引用: 引用消息的正文不可用：可能是图片/文件，或超过 7 天的旧消息]\n\n";

fn truncate_chars(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        None => text.to_string(),
        Some((index, _)) => format!("{}…", &text[..index]),
    }
}

/// The injection prefix for a quoted body.
fn quote_block(text: &str, selected: bool) -> String {
    let text = truncate_chars(text.trim(), QUOTE_MAX_CHARS);
    if selected {
        format!("[引用（选中片段）: 「{text}」]\n\n")
    } else {
        format!("[引用: 「{text}」]\n\n")
    }
}

/// Resolve the replied message's body, falling back to the delivery record for
/// messages the bot sent itself (a rich message does not echo its text back).
async fn quote_prefix(state: &AppState, chat_id: ChatId, reply: &ReplyInput) -> String {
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
const REACTION_SEEN: &str = "👀";
const REACTION_DONE: &str = "👍";
const REACTION_FAILED: &str = "👎";

/// Set (or with `None` clear) the bot's reaction on a message.
///
/// Every failure is a debug line: a deleted message or a missing permission
/// must never turn into a failed turn.
async fn set_reaction(bot: &Bot, chat_id: ChatId, message_id: MessageId, emoji: Option<&str>) {
    let reaction: Vec<ReactionType> = emoji
        .map(|emoji| ReactionType::Emoji {
            emoji: emoji.to_string(),
        })
        .into_iter()
        .collect();
    if let Err(err) = bot
        .set_message_reaction(chat_id, message_id)
        .reaction(reaction)
        .await
    {
        log::debug!("telegram set_message_reaction failed ({emoji:?}): {err}");
    }
}

/// The reaction a terminal event leaves behind.
///
/// `Interrupted` means the user stopped the turn (`/stop` or a cancel), which
/// is not a failure: the reaction is cleared instead of turned into 👎.
fn terminal_reaction(event: &TurnEvent) -> Option<Option<&'static str>> {
    match event {
        TurnEvent::Completed { .. } => Some(Some(REACTION_DONE)),
        TurnEvent::Failed { .. } => Some(Some(REACTION_FAILED)),
        TurnEvent::Interrupted { .. } => Some(None),
        _ => None,
    }
}

/// Flush the buffered album once the debounce expires.
///
/// A later item of the same group bumps the generation, so a superseded timer
/// takes nothing and simply returns.
fn spawn_album_timer(
    state: Arc<AppState>,
    bot: Bot,
    chat_id: ChatId,
    generation: u64,
    delay_ms: u64,
) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        let album = state.telegram_albums.chat(chat_id);
        let _gate = album.gate.lock().await;
        if let Some(batch) = album.take(Some(generation)) {
            let _ = flush_album(&state, &bot, chat_id, batch).await;
        }
    });
}

/// Read one downloaded album picture into the turn's images.
async fn read_album_image(path: &Path, mime: &str, images: &mut Vec<ImageData>) {
    match tokio::fs::read(path).await {
        Ok(data) => images.push(ImageData {
            mime: mime.to_string(),
            data,
        }),
        Err(err) => log::warn!("telegram album read failed ({}): {err}", path.display()),
    }
}

/// Submit one buffered album as a single turn.
async fn flush_album(
    state: &Arc<AppState>,
    bot: &Bot,
    chat_id: ChatId,
    batch: AlbumBatch,
) -> Result<()> {
    let route = format!("telegram:{}", chat_id.0);
    let session = match ensure_route_session(state, &route).await {
        Ok(session) => session,
        Err(err) => {
            reply(bot, chat_id, &format!("错误: {err:#}")).await.ok();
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
        reply(bot, chat_id, "相册里的内容下载失败，已跳过这一组。")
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
            origin: Some(route),
            clarify: true,
        },
        album_submission_id(chat_id, &batch.group_id, first.message_id),
        first.message_id,
    )
    .await
}

async fn handle_message(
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

    // An album arrives as one update per item; buffering them turns the group
    // into a single turn. The gate serializes buffering against flushing, so a
    // timer can never submit an album a newer message is still extending.
    let album = state.telegram_albums.chat(chat_id);
    let _intake_guard = album.gate.lock().await;

    let group = msg.media_group_id().map(|group| group.0.clone());
    let debounce = state.config.telegram.album_debounce_ms;

    // Every member is buffered, videos and documents included: an album that
    // mixes them still has to become one turn, and a member left to the
    // single-message path would flush the group instead.
    if let Some(group) = group.filter(|_| debounce > 0)
        && let Some(item) = AlbumItem::from_message(&msg)
    {
        // A different group means the previous album is complete: submit it
        // before starting to buffer this one.
        if album.pending_group().as_deref() != Some(group.as_str())
            && let Some(batch) = album.take(None)
        {
            flush_album(&state, &bot, chat_id, batch).await?;
        }
        let generation = album.push(&group, item);
        // The 👀 goes on the album's first message, once per group.
        if generation == 1 && state.config.telegram.reactions {
            set_reaction(&bot, chat_id, msg.id, Some(REACTION_SEEN)).await;
        }
        spawn_album_timer(state.clone(), bot.clone(), chat_id, generation, debounce);
        return Ok(());
    }

    // Not an album item: close the pending album first so the chat keeps the
    // order in which its messages were sent.
    if let Some(batch) = album.take(None) {
        flush_album(&state, &bot, chat_id, batch).await?;
    }

    // Commands are dispatched before session creation, matching Hermes: /help and friends
    // must not create an empty conversation.
    if text.starts_with('/') {
        return handle_command(state, &bot, chat_id, &route, &text, msg.id).await;
    }

    let reply = ReplyInput::from_message(&msg);

    // A pending question owns the next plain message: answer it here instead of
    // queueing a prompt the model would read as unrelated chatter. A reply that
    // points at the question card is still an answer; only a reply to some other
    // message starts a new turn. Commands and media take their normal path.
    if !text.is_empty()
        && !message_has_media(&msg)
        && crate::telegram_interaction::answer_pending_clarify(
            &state,
            &bot,
            &route,
            chat_id,
            &text,
            reply.as_ref().map(|reply| reply.id.0),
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
        set_reaction(&bot, chat_id, msg.id, Some(REACTION_SEEN)).await;
    }

    start_turn(
        state,
        &bot,
        chat_id,
        session,
        TurnInput {
            text: input_text,
            images,
            origin: Some(format!("telegram:{}", chat_id.0)),
            clarify: true,
        },
        telegram_submission_id(chat_id, msg.id),
        msg.id,
    )
    .await
}

/// Telegram redelivers updates; this key makes the duplicate a no-op instead of
/// a second turn.
fn telegram_submission_id(chat_id: ChatId, message_id: MessageId) -> String {
    format!("telegram:{}:{}", chat_id.0, message_id.0)
}

pub(crate) async fn current_route_session(
    state: &AppState,
    route: &str,
) -> Result<Option<Arc<Session>>> {
    let Some(session_id) = state.sessions.store().get_route(route).await? else {
        return Ok(None);
    };
    Ok(state.sessions.get(&session_id).await.ok())
}

async fn ensure_route_session(state: &AppState, route: &str) -> Result<Arc<Session>> {
    let model = state.config.model.clone();
    let prompt = build_system_prompt(
        &state.paths,
        &state.config,
        &state.config.workspace,
        &model,
        None,
        None,
    );
    state
        .sessions
        .get_or_create_route(route, &model, prompt)
        .await
}

fn append_media_note(input: &mut String, kind: &str, path: &Path) {
    if input.trim().is_empty() {
        input.push_str("请查看这个附件。");
    }
    input.push_str(&format!("\n[{kind}: {}]", path.display()));
}

fn image_document_mime(document: &Document) -> Option<&'static str> {
    if let Some(mime) = &document.mime_type {
        let mime = mime.essence_str().to_ascii_lowercase();
        match mime.as_str() {
            "image/png" => return Some("image/png"),
            "image/jpeg" | "image/jpg" => return Some("image/jpeg"),
            "image/webp" => return Some("image/webp"),
            "image/gif" => return Some("image/gif"),
            _ => {}
        }
    }
    let extension = Path::new(document.file_name.as_deref()?)
        .extension()
        .and_then(|extension| extension.to_str())?
        .to_ascii_lowercase();
    match extension.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        _ => None,
    }
}

async fn download_media_file(
    bot: &Bot,
    paths: &PishPaths,
    session: &Session,
    file: &FileMeta,
    default_name: &str,
) -> Result<PathBuf> {
    ensure_file_size(u64::from(file.size), MAX_DOWNLOAD_BYTES, "Telegram 下载")?;
    let remote = bot.get_file(file.id.clone()).await?;
    let dir = paths.attachments.join(&session.id);
    tokio::fs::create_dir_all(&dir).await?;
    let safe_name = safe_file_name(default_name);
    // Prefix the Telegram file id so two files with the same display name do
    // not overwrite each other in one session.
    let unique_id = file.unique_id.to_string();
    let name = if safe_name.contains(&unique_id) {
        safe_name
    } else {
        format!("{unique_id}-{safe_name}")
    };
    let path = dir.join(name);
    let mut dst = tokio::fs::File::create(&path).await?;
    bot.download_file(&remote.path, &mut dst).await?;
    Ok(path)
}

async fn start_turn(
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
            if outcome.paused {
                bot.send_message(chat_id, "上一回合结果未知：请先发送 /discard 再继续")
                    .await?;
            } else if outcome.queued {
                bot.send_message(chat_id, format!("已排队（第 {} 位）", outcome.position))
                    .await?;
            }
        }
        Err(err) => {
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

/// Buffers streamed prose and cuts it into one message per iteration, so a
/// multi-iteration turn does not arrive as one merged blob.
///
/// Dedup is by normalized content, not by a position counter: an event
/// sequence that repeats a boundary still delivers each distinct segment
/// exactly once, and nothing assumes a `Step` arrives before the `Text` of
/// its own iteration. Ported from the interim-message dedup in
/// hermes-agent's `agent/stream_delivery.py`.
#[derive(Debug, Default)]
struct ReplySegments {
    text: String,
    sent: std::collections::HashSet<String>,
}

impl ReplySegments {
    /// Fold one event, returning the text to deliver now, if any.
    fn apply(&mut self, event: &TurnEvent) -> Option<String> {
        match event {
            TurnEvent::Text { text, .. } => {
                self.text.push_str(text);
                None
            }
            // A new iteration means the prose buffered so far is complete.
            TurnEvent::Step { .. } => self.take(),
            // A tool call follows completed prose: same boundary, same rule.
            TurnEvent::ToolStarted { .. } => self.take(),
            TurnEvent::Completed { .. } => self.on_completed(),
            _ => None,
        }
    }

    /// `None` when nothing is left and a segment already reached the chat;
    /// `Some("")` keeps the old "完成" placeholder for a turn that never
    /// produced prose.
    fn on_completed(&mut self) -> Option<String> {
        match self.take() {
            Some(text) => Some(text),
            None if !self.sent.is_empty() => None,
            None => Some(String::new()),
        }
    }

    /// Take the buffered prose as one message, unless it is blank or an
    /// identical segment already went out.
    fn take(&mut self) -> Option<String> {
        let buffered = std::mem::take(&mut self.text);
        let trimmed = buffered.trim();
        if trimmed.is_empty() {
            return None;
        }
        if !self.sent.insert(normalize_segment(trimmed)) {
            return None;
        }
        Some(trimmed.to_string())
    }
}

/// Collapse whitespace so two deliveries of the same prose compare equal
/// regardless of how the stream split it.
fn normalize_segment(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One-line account of a context-compaction event. The boolean marks a warning
/// (blocked, timeout, failure) that must not repeat every round.
fn compaction_notice(
    status: &str,
    before_tokens: u64,
    after_tokens: u64,
    error: Option<&str>,
) -> Option<(String, bool)> {
    match status {
        "completed" => Some((
            format!(
                "已压缩上下文 {} → {} tokens，继续处理",
                crate::report::thousands(before_tokens),
                crate::report::thousands(after_tokens)
            ),
            false,
        )),
        "timeout" => Some(("上下文压缩超时，继续处理".to_string(), true)),
        "failed" => Some((
            format!("上下文压缩失败：{}；继续处理", error.unwrap_or("未知错误")),
            true,
        )),
        "floor" => Some((
            "系统提示与工具定义本身已超过阈值，压缩无法解决".to_string(),
            true,
        )),
        "blocked" | "limit" | "cooldown" | "noop" => Some((
            "上下文接近上限，但当前无法继续压缩；可用 /new 开新会话".to_string(),
            true,
        )),
        _ => None,
    }
}

async fn telegram_events(
    state: Arc<AppState>,
    bot: Bot,
    chat_id: ChatId,
    trigger: MessageId,
    session: Arc<Session>,
    mut rx: tokio::sync::broadcast::Receiver<TurnEvent>,
) {
    let mut segments = ReplySegments::default();
    let mut started = false;
    // Cards still on screen, keyed by question id: (message, question text).
    let mut clarify_cards: std::collections::HashMap<String, (MessageId, String)> =
        std::collections::HashMap::new();
    // One warning per turn: the compression gate reports every round, the chat
    // needs the blocked/timeout text once.
    let mut compaction_issue_notified = false;
    let mut typing = tokio::time::interval(Duration::from_secs(4));
    typing.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = typing.tick(), if started => {
                if let Err(err) = bot.send_chat_action(chat_id, ChatAction::Typing).await {
                    log::debug!("telegram typing failed: {err}");
                }
            }
            event = rx.recv() => {
                let event = match event {
                    Ok(event) => event,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                        log::warn!("telegram 事件流落后，丢弃 {missed} 条增量");
                        continue;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };
                // The acknowledgement follows the turn's terminal state, whichever
                // branch below does the delivering.
                if let Some(reaction) = terminal_reaction(&event)
                    && state.config.telegram.reactions
                {
                    set_reaction(&bot, chat_id, trigger, reaction).await;
                }
                match event {
                    TurnEvent::Started { .. } => {
                        started = true;
                        if let Err(err) = bot.send_chat_action(chat_id, ChatAction::Typing).await {
                            log::debug!("telegram typing failed: {err}");
                        }
                    }
                    TurnEvent::Interrupted { reason, .. } => {
                        if let Some(text) = segments.take() {
                            deliver_text(&state, chat_id, &text).await;
                        }
                        deliver_text(&state, chat_id, &format!("已中断（{reason}）")).await;
                        break;
                    }
                    TurnEvent::Failed { error, .. } => {
                        if let Some(text) = segments.take() {
                            deliver_text(&state, chat_id, &text).await;
                        }
                        deliver_text(&state, chat_id, &format!("失败: {error}")).await;
                        break;
                    }
                    TurnEvent::ClarifyRequested {
                        session_id,
                        clarify_id,
                        question,
                        choices,
                        multi_select,
                        index,
                        total,
                        ..
                    } => {
                        if let Some(text) = segments.take() {
                            deliver_text(&state, chat_id, &text).await;
                        }
                        // The bot is waiting on a person, not generating.
                        started = false;
                        let pending = PendingClarifyInfo {
                            id: clarify_id.clone(),
                            question: question.clone(),
                            choices,
                            multi_select,
                            index,
                            total,
                            chat_id: Some(chat_id.0),
                            selected: Vec::new(),
                            awaiting_text: false,
                            card_message_id: None,
                        };
                        match crate::telegram_interaction::send_clarify_card(
                            &bot,
                            chat_id,
                            &session_id,
                            &pending,
                        )
                        .await
                        {
                            Ok(message_id) => {
                                session.set_clarify_card(&clarify_id, message_id.0);
                                clarify_cards.insert(clarify_id, (message_id, question));
                            }
                            Err(err) => {
                                // No buttons is survivable; an invisible
                                // question is not. Re-ask as plain text so the
                                // numbered reply path still works.
                                log::warn!("telegram clarify card failed: {err:#}");
                                let fallback =
                                    crate::telegram_interaction::clarify_card_text(&pending);
                                match crate::telegram_interaction::send_plain_clarify_card(
                                    &bot, chat_id, &fallback,
                                )
                                .await
                                {
                                    Ok(message_id) => {
                                        session.set_clarify_card(&clarify_id, message_id.0);
                                        clarify_cards
                                            .insert(clarify_id, (message_id, question));
                                    }
                                    Err(err) => {
                                        log::warn!("telegram clarify fallback failed: {err:#}")
                                    }
                                }
                            }
                        }
                    }
                    TurnEvent::ClarifySettled {
                        clarify_id,
                        reason,
                        detail,
                    } => {
                        if let Some((message_id, question)) = clarify_cards.remove(&clarify_id) {
                            crate::telegram_interaction::settle_clarify_card(
                                &bot,
                                chat_id,
                                message_id,
                                &question,
                                &reason,
                                detail.as_deref(),
                            )
                            .await;
                        }
                        started = true;
                    }
                    TurnEvent::Retrying { .. } => {
                        let _ = bot.send_chat_action(chat_id, ChatAction::Typing).await;
                    }
                    TurnEvent::Compaction {
                        status,
                        before_tokens,
                        after_tokens,
                        error,
                        ..
                    } => {
                        let _ = bot.send_chat_action(chat_id, ChatAction::Typing).await;
                        if let Some((message, is_issue)) = compaction_notice(
                            &status,
                            before_tokens,
                            after_tokens,
                            error.as_deref(),
                        ) && (!is_issue || !compaction_issue_notified)
                        {
                            // Flush the prose that preceded the notice so the
                            // chat keeps chronological order.
                            if let Some(text) = segments.take() {
                                deliver_text(&state, chat_id, &text).await;
                            }
                            deliver_text(&state, chat_id, &message).await;
                            if is_issue {
                                compaction_issue_notified = true;
                            }
                        }
                    }
                    settled => {
                        let completed = matches!(settled, TurnEvent::Completed { .. });
                        if let Some(text) = segments.apply(&settled) {
                            deliver_text(&state, chat_id, &text).await;
                        }
                        if completed {
                            break;
                        }
                    }
                }
            }
        }
    }
}

/// `/compact` returns before the work finishes; report only its terminal event.
async fn telegram_compaction_events(
    state: Arc<AppState>,
    chat_id: ChatId,
    mut rx: tokio::sync::broadcast::Receiver<TurnEvent>,
) {
    loop {
        let event = match rx.recv().await {
            Ok(event) => event,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                log::warn!("压缩事件流落后，丢弃 {missed} 条增量");
                continue;
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
        };
        let TurnEvent::Compaction {
            status,
            before_tokens,
            after_tokens,
            error,
            ..
        } = event
        else {
            continue;
        };
        let message = match status.as_str() {
            "completed" => format!(
                "压缩完成：{} → {} tokens",
                crate::report::thousands(before_tokens),
                crate::report::thousands(after_tokens)
            ),
            "failed" => format!("压缩失败: {}", error.as_deref().unwrap_or("未知错误")),
            "cancelled" => "压缩已取消".to_string(),
            "timeout" => "压缩超时".to_string(),
            "noop" => "没有可压缩的内容".to_string(),
            "limit" => "已达到压缩次数上限，本次未压缩".to_string(),
            "floor" => "系统提示与工具定义本身已超过阈值，压缩无法解决".to_string(),
            "cooldown" => "压缩冷却中，请稍后再试".to_string(),
            _ => continue,
        };
        if let Err(err) =
            crate::telegram_outbox::enqueue_and_send(&state, chat_id.0, &message).await
        {
            log::warn!("发送压缩状态失败: {err:#}");
        }
        return;
    }
}

fn interrupt_message(outcome: &crate::session::InterruptOutcome, killed: usize) -> String {
    let mut text = match outcome {
        crate::session::InterruptOutcome::Interrupted { turn_id } => {
            format!("已中断回合 {turn_id}")
        }
        crate::session::InterruptOutcome::Stale { current_turn_id } => {
            format!("该回合已结束（当前是 {current_turn_id}）")
        }
        crate::session::InterruptOutcome::NotRunning => "没有正在运行的回合".to_string(),
        crate::session::InterruptOutcome::ReviewCancelled { review_id } => {
            format!("已取消后台自审 {review_id}")
        }
        crate::session::InterruptOutcome::Starting => "回合正在启动，请稍后再试".to_string(),
    };
    if killed > 0 {
        text.push_str(&format!("\n已停止 {killed} 个后台进程"));
    }
    text
}

/// Deliver through the outbox so a crash between generation and send cannot
/// lose the answer; fall back to one direct send when the ledger is unusable.
async fn deliver_text(state: &AppState, chat_id: ChatId, text: &str) {
    let final_text = if text.trim().is_empty() {
        "完成"
    } else {
        text.trim()
    };
    if let Err(err) = crate::telegram_outbox::enqueue_and_send(state, chat_id.0, final_text).await {
        log::warn!("telegram outbox enqueue failed, direct fallback: {err:#}");
        match state.telegram_client() {
            Ok(client) => {
                if let Err(err) =
                    send_text_with_id(client, &state.config.telegram, chat_id.0, final_text).await
                {
                    log::warn!("telegram direct fallback failed: {err:#}");
                }
            }
            Err(err) => log::warn!("telegram direct fallback unavailable: {err:#}"),
        }
    }
}

/// Render a reply once, then split the rendered text.
///
/// Rendering per chunk was the expensive half of the old path: every chunk was
/// re-parsed from raw markdown (twice, once to measure and once to send), so a
/// long reply paid the full CommonMark walk several times and could still lose
/// an entity the renderer had emitted across a cut.
fn render_markdown_chunks(text: &str) -> (Vec<String>, bool) {
    let formatted = to_markdown_v2(text);
    let chunks = crate::telegram_chunk::split_formatted_markdown(&formatted, MAX_MESSAGE_UTF16);
    let oversized = chunks
        .iter()
        .any(|chunk| utf16_len(chunk) > MAX_MESSAGE_UTF16);
    (chunks, oversized)
}

/// Deliver a reply as MarkdownV2 messages, or as one `.md` document when it does
/// not fit the message protocol (too many parts, or a part no split can shrink).
async fn send_markdown_path(bot: &Bot, chat_id: ChatId, text: &str) -> Result<Option<i32>> {
    let (chunks, oversized) = render_markdown_chunks(text);
    if oversized || chunks.len() > MAX_SPLIT_MESSAGES {
        return send_document(bot, chat_id, text).await;
    }
    let mut last_id = None;
    for chunk in &chunks {
        last_id = send_formatted_or_plain(bot, chat_id, chunk).await?;
    }
    Ok(last_id)
}

async fn send_document(bot: &Bot, chat_id: ChatId, text: &str) -> Result<Option<i32>> {
    let file = InputFile::memory(text.as_bytes().to_vec()).file_name("reply.md");
    let message = bot.send_document(chat_id, file).await?;
    Ok(Some(message.id.0))
}

/// Whether a reply is worth a rich message: only the constructs MarkdownV2
/// degrades, never CJK unless asked, never math inside `<details>`.
fn rich_ok(config: &TelegramConfig, text: &str) -> bool {
    config.rich_messages
        && !telegram_rich::disabled()
        && telegram_rich::needs_rich_rendering(text)
        && (config.allow_cjk_rich_messages || !telegram_rich::has_cjk(text))
        && !telegram_rich::has_details_math_crash_shape(text)
}

/// One rich part: the raw markdown a fallback sends, plus the normalized text it
/// was measured with. Normalizing once here keeps the send path from redoing the
/// whole normalization just to measure the same part again.
#[derive(Debug)]
struct RenderedRichPart {
    raw: String,
    normalized: String,
}

/// Split a rich-eligible reply into raw parts whose *normalized* text still fits
/// one `sendRichMessage`; the raw part is what a MarkdownV2 fallback sends, so a
/// rich refusal never loses the table it was made for.
fn prepare_rich_parts(text: &str) -> Vec<RenderedRichPart> {
    let mut limit = telegram_rich::RICH_MAX_CHARS;
    for _ in 0..8 {
        let raw = telegram_rich::split_rich_markdown(text, limit);
        let rendered = raw
            .into_iter()
            .map(|raw| {
                let normalized = telegram_rich::normalize_rich(&raw);
                RenderedRichPart { raw, normalized }
            })
            .collect::<Vec<_>>();
        let worst = rendered
            .iter()
            .map(|part| part.normalized.chars().count())
            .max()
            .unwrap_or(0);
        if worst <= telegram_rich::RICH_MAX_CHARS {
            return rendered;
        }
        let next = (limit * telegram_rich::RICH_MAX_CHARS / worst).max(1);
        if next >= limit {
            break;
        }
        limit = next;
    }
    telegram_rich::split_rich_markdown(text, telegram_rich::RICH_MAX_CHARS / 2)
        .into_iter()
        .map(|raw| {
            let normalized = telegram_rich::normalize_rich(&raw);
            RenderedRichPart { raw, normalized }
        })
        .collect()
}

/// Send one rich part; a refusal falls back to the same raw markdown through the
/// chunking path, a failure that may have landed is reported for the outbox.
async fn send_one_rich_or_fallback(
    bot: &Bot,
    config: &TelegramConfig,
    chat_id: ChatId,
    part: &RenderedRichPart,
) -> Result<Option<i32>> {
    if part.normalized.chars().count() <= telegram_rich::RICH_MAX_CHARS {
        match telegram_rich::send_rich_message(config, chat_id.0, &part.normalized).await {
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
    send_markdown_path(bot, chat_id, &part.raw).await
}

/// Send one already-rendered chunk as MarkdownV2; a refusal the formatting caused
/// is resent as plain text with the markers stripped, so the reader never sees
/// `**` or `|`. A failure that may already be in the chat is reported instead of
/// resent.
async fn send_formatted_or_plain(
    bot: &Bot,
    chat_id: ChatId,
    markdown: &str,
) -> Result<Option<i32>> {
    match bot
        .send_message(chat_id, markdown)
        .parse_mode(ParseMode::MarkdownV2)
        .await
    {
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
            match bot.send_message(chat_id, &plain).await {
                Ok(message) => Ok(Some(message.id.0)),
                Err(err) => Err(anyhow::Error::new(SendError::from_teloxide(&err))),
            }
        }
    }
}

enum UpdateGate {
    Latest,
    Busy,
    Proceed,
}

/// `/update` 是否真的要在本回合做更新。
fn update_gate(info: &crate::update::UpdateInfo, busy: &[String], force: bool) -> UpdateGate {
    if !info.available {
        UpdateGate::Latest
    } else if !force && !busy.is_empty() {
        UpdateGate::Busy
    } else {
        UpdateGate::Proceed
    }
}

async fn handle_command(
    state: Arc<AppState>,
    bot: &Bot,
    chat_id: ChatId,
    route: &str,
    text: &str,
    message_id: MessageId,
) -> Result<()> {
    let mut parts = text.splitn(2, ' ');
    let command = parts.next().unwrap_or("");
    let arg = parts.next().unwrap_or("").trim();

    match command {
        "/start" => {
            reply(bot, chat_id, "pish 已连接。直接发消息，或 /help 查看命令。").await?;
        }
        "/id" => {
            let text = match state.config.telegram.allowed_user_id {
                Some(id) => format!("当前 Telegram 用户 ID: {id}"),
                None => "尚未配置 Telegram 用户 ID。".to_string(),
            };
            reply(bot, chat_id, &text).await?;
        }
        "/help" => {
            reply(bot, chat_id, HELP).await?;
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
            reply(bot, chat_id, &format!("新会话: {}", new_session.id)).await?;
        }
        "/resume" => {
            if arg.is_empty() {
                let sessions = state.sessions.list(20, false).await?;
                if sessions.is_empty() {
                    reply(bot, chat_id, "没有会话。").await?;
                } else {
                    bot.send_message(
                        chat_id,
                        truncate(
                            &crate::telegram_interaction::resume_prompt(&sessions),
                            MAX_MESSAGE_UTF16,
                        ),
                    )
                    .reply_markup(crate::telegram_interaction::resume_keyboard(&sessions))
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
                    crate::telegram_interaction::switch_session(&state, route, target).await?;
                reply(bot, chat_id, &message).await?;
            }
        }
        "/delete" => {
            let Some(info) = crate::telegram_interaction::delete_target(&state, route, arg).await?
            else {
                reply(bot, chat_id, "当前没有会话，或序号超出范围。").await?;
                return Ok(());
            };
            crate::telegram_interaction::send_delete_prompt(bot, chat_id, &info).await?;
        }
        "/search" => {
            if arg.is_empty() {
                reply(bot, chat_id, "用法: /search <query>").await?;
            } else {
                let rows = state
                    .sessions
                    .store()
                    .search_messages(arg, 20, crate::store::SearchOptions::default())
                    .await?;
                if rows.is_empty() {
                    reply(bot, chat_id, "没有匹配结果。").await?;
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
                    reply(bot, chat_id, &text).await?;
                }
            }
        }
        "/history" => {
            let Some(session) = current_route_session(&state, route).await? else {
                reply(bot, chat_id, "当前没有会话。").await?;
                return Ok(());
            };
            let (limit, before_seq) = match parse_history_args(arg) {
                Ok(parsed) => parsed,
                Err(message) => {
                    reply(bot, chat_id, &message).await?;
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
                reply(bot, chat_id, "（没有可显示的历史）").await?;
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
            reply(bot, chat_id, &text).await?;
        }
        "/read" => {
            let (message_id, window) = match parse_read_args(arg) {
                Ok(parsed) => parsed,
                Err(message) => {
                    reply(bot, chat_id, &message).await?;
                    return Ok(());
                }
            };
            let store = state.sessions.store();
            let Some(message) = store.load_message_by_id(message_id).await? else {
                reply(bot, chat_id, &format!("消息不存在: {message_id}")).await?;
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
            reply(bot, chat_id, &text).await?;
        }
        "/model" => {
            if arg.is_empty() {
                reply(bot, chat_id, "用法: /model <name>").await?;
            } else if let Some(session) = current_route_session(&state, route).await? {
                session.set_model(state.sessions.store(), arg).await?;
                crate::daemon::refresh_system_prompt(&state, &session).await?;
                reply(bot, chat_id, &format!("模型已切换为 {arg}（仅当前会话）")).await?;
            } else {
                reply(bot, chat_id, "当前没有会话；先发一条消息或 /new。").await?;
            }
        }
        "/reasoning" => {
            let session = current_route_session(&state, route).await?;
            let Some(session) = session else {
                reply(bot, chat_id, "当前没有会话；先发一条消息或 /new。").await?;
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
                            reply(bot, chat_id, &format!("错误: {err}")).await?;
                            return Ok(());
                        }
                    }
                };
                session
                    .set_reasoning_effort(state.sessions.store(), level)
                    .await?;
                match level {
                    None => reply(bot, chat_id, "思考等级已恢复为继承全局").await?,
                    Some(level) => {
                        reply(
                            bot,
                            chat_id,
                            &format!("思考等级已设置为 {}（仅当前会话）", level.as_str()),
                        )
                        .await?;
                    }
                }
            }
        }
        "/title" => {
            if arg.is_empty() {
                reply(bot, chat_id, "用法: /title <text>").await?;
            } else if let Some(session) = current_route_session(&state, route).await? {
                session.set_title(state.sessions.store(), arg).await?;
                reply(bot, chat_id, "标题已更新").await?;
            } else {
                reply(bot, chat_id, "当前没有会话；先发一条消息或 /new。").await?;
            }
        }
        "/stop" => {
            if let Some(session) = current_route_session(&state, route).await? {
                let outcome = session.interrupt(None);
                let killed = state.processes.kill_session(&session.id).await;
                reply(bot, chat_id, &interrupt_message(&outcome, killed)).await?;
            } else {
                reply(bot, chat_id, "当前没有会话。").await?;
            }
        }
        "/restart" => {
            let force = match arg {
                "" => false,
                "force" => true,
                _ => {
                    reply(bot, chat_id, "用法: /restart [force]").await?;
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
                    )
                    .await?;
                    return Ok(());
                }
            }
            if !state.begin_handoff() {
                reply(bot, chat_id, "重启或更新已在进行中，请稍候。").await?;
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
                )
                .await?;
                return Ok(());
            }
            if let Err(err) = reply(
                bot,
                chat_id,
                "♻️ 正在重启 daemon…旧进程退出后会自动拉起；完成或失败都会在这里通知。",
            )
            .await
            {
                // 回执失败也继续：helper 的 handoff.json 里已有 chat_id/token，
                // 成功/失败信息会直接由 helper 发送。
                log::warn!("发送重启回执失败: {err:#}");
            }
            state.shutdown.cancel();
        }
        "/update" => {
            let force = match arg {
                "" => false,
                "force" => true,
                _ => {
                    reply(bot, chat_id, "用法: /update [force]").await?;
                    return Ok(());
                }
            };
            // 用磁盘上的配置而不是启动快照：`pish config set update_repo` 之后
            // daemon 不会重载配置，拿快照会让用户按提示改完仍然无效。
            let repo = match crate::config::Config::load(&state.paths) {
                Ok(config) => config.update_repo,
                Err(err) => {
                    reply(bot, chat_id, &format!("读取配置失败：{err:#}")).await?;
                    return Ok(());
                }
            };
            let Some(repo) = repo.filter(|repo| !repo.trim().is_empty()) else {
                reply(
                    bot,
                    chat_id,
                    "未配置 update_repo；运行 pish setup 或 pish config set update_repo owner/name。",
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
                reply(bot, chat_id, &format!("无法自动更新：{err:#}{hint}")).await?;
                return Ok(());
            }
            // 版本查询是阻塞 HTTP：放到阻塞线程池，别卡住 Telegram 轮询。
            let checked = {
                let paths = state.paths.clone();
                let repo_for_check = repo.clone();
                tokio::task::spawn_blocking(move || {
                    crate::update::check_and_cache(&paths, &repo_for_check)
                })
                .await
            };
            let info = match checked {
                Ok(Ok(info)) => info,
                Ok(Err(err)) => {
                    reply(
                        bot,
                        chat_id,
                        &format!("检查更新失败：{err:#}；daemon 继续运行。"),
                    )
                    .await?;
                    return Ok(());
                }
                Err(err) => {
                    reply(
                        bot,
                        chat_id,
                        &format!("检查更新失败：{err}；daemon 继续运行。"),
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
                    )
                    .await?;
                    return Ok(());
                }
                UpdateGate::Proceed => {}
            }
            if !state.begin_handoff() {
                reply(bot, chat_id, "重启或更新已在进行中，请稍候。").await?;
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
                )
                .await?;
                return Ok(());
            }
            let target = info.latest_version.as_deref().unwrap_or("新版本");
            if let Err(err) = reply(
                bot,
                chat_id,
                &format!("⬆️ 正在更新到 v{target}…daemon 会短暂离线，完成后会在这里通知。"),
            )
            .await
            {
                // 回执失败也继续：helper 的 handoff.json 里已有 chat_id/token。
                log::warn!("发送更新回执失败: {err:#}");
            }
            state.shutdown.cancel();
        }
        "/usage" => {
            if let Some(session) = current_route_session(&state, route).await? {
                let report = crate::report::session_report(&state, &session).await?;
                let _ = send_markdown_path(bot, chat_id, &crate::report::usage_markdown(&report))
                    .await?;
            } else {
                reply(bot, chat_id, "当前没有会话。").await?;
            }
        }
        "/status" => {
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
            )
            .await?;
            if let Some(session) = to_ack
                && let Err(err) = session.clear_interrupted(state.sessions.store()).await
            {
                log::warn!("清理 interrupted_at 失败: {err:#}");
            }
        }
        "/memory" => {
            if arg.is_empty() {
                let agent = memory::read(&state.paths, MemoryTarget::Memory)?;
                let user = memory::read(&state.paths, MemoryTarget::User)?;
                reply(
                    bot,
                    chat_id,
                    &format!(
                        "== MEMORY ==\n{}\n== USER ==\n{}",
                        agent.trim(),
                        user.trim()
                    ),
                )
                .await?;
            } else {
                match memory::parse_command_argument(arg) {
                    Ok((target, content)) => {
                        memory::append(&state.paths, target, content)?;
                        reply(bot, chat_id, "已写入记忆（新会话生效）").await?;
                    }
                    Err(_) => {
                        reply(
                            bot,
                            chat_id,
                            "用法: /memory | /memory add <text> | /memory user <text>",
                        )
                        .await?;
                    }
                }
            }
        }
        "/discard" => {
            if let Some(session) = current_route_session(&state, route).await? {
                let resolved = state.sessions.resolve_unknown(&session.id).await?;
                if let Ok(session) = state.sessions.resume(&session.id).await {
                    daemon::start_next_queued(&state, &session);
                }
                reply(bot, chat_id, &format!("已丢弃 {resolved} 个未知回合")).await?;
            } else {
                reply(bot, chat_id, "当前没有会话。").await?;
            }
        }
        "/queue" => {
            if let Some(session) = current_route_session(&state, route).await? {
                let mut parts = arg.splitn(2, ' ');
                let action = parts.next().unwrap_or("");
                let rest = parts.next().unwrap_or("").trim();
                match action {
                    "" | "list" => {
                        let items = session.queue_snapshot();
                        if items.is_empty() {
                            reply(bot, chat_id, "队列为空。").await?;
                        } else {
                            let mut text = format!("队列（{}）:", items.len());
                            for item in items {
                                text.push_str(&format!(
                                    "\n{}. [{}] {}",
                                    item.position, item.kind, item.text_preview
                                ));
                            }
                            reply(bot, chat_id, &text).await?;
                        }
                    }
                    "cancel" => {
                        let Ok(position) = rest.parse::<usize>() else {
                            reply(bot, chat_id, "用法: /queue cancel <n>").await?;
                            return Ok(());
                        };
                        let Some(item) = session
                            .queue_snapshot()
                            .into_iter()
                            .find(|item| item.position == position)
                        else {
                            reply(bot, chat_id, &format!("没有第 {position} 条排队消息。")).await?;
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
                                    reply(bot, chat_id, "已取消该排队消息。").await?;
                                } else {
                                    session.restore_queued_at(index, prompt);
                                    reply(bot, chat_id, "该消息已开始运行，无法取消。").await?;
                                }
                            }
                            None => {
                                reply(bot, chat_id, "该消息已不在队列中。").await?;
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
                        )
                        .await?;
                    }
                    _ => {
                        reply(
                            bot,
                            chat_id,
                            "用法: /queue [list] | /queue cancel <n> | /queue clear",
                        )
                        .await?;
                    }
                }
            } else {
                reply(bot, chat_id, "当前没有会话。").await?;
            }
        }
        "/compact" => {
            if let Some(session) = current_route_session(&state, route).await? {
                let (events, rx) = crate::turn::turn_events();
                tokio::spawn(telegram_compaction_events(state.clone(), chat_id, rx));
                match crate::compression::start_compaction(state.clone(), session, events).await {
                    Ok(turn_id) => {
                        reply(bot, chat_id, &format!("压缩已开始（{turn_id}）")).await?;
                    }
                    Err(err) => {
                        reply(bot, chat_id, &format!("错误: {err:#}")).await?;
                    }
                }
            } else {
                reply(bot, chat_id, "当前没有会话。").await?;
            }
        }
        "/skill" => {
            if arg.is_empty() {
                let names = crate::tools::skills::skill_names(&state.paths);
                if names.is_empty() {
                    reply(bot, chat_id, "没有技能。").await?;
                } else {
                    reply(bot, chat_id, &names.join("\n")).await?;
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
                            telegram_submission_id(chat_id, message_id),
                            message_id,
                        )
                        .await?;
                    }
                    Err(err) => {
                        reply(bot, chat_id, &format!("错误: {err:#}")).await?;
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
                telegram_submission_id(chat_id, message_id),
                message_id,
            )
            .await?;
        }
        "/cron" => {
            let message = cron_command(&state, arg).await;
            reply(bot, chat_id, &message).await?;
        }
        _ => {
            reply(bot, chat_id, "未知命令，/help 查看").await?;
        }
    }

    Ok(())
}

/// Chat-side cron management; errors are returned as text, never as `Err`.
async fn cron_command(state: &Arc<AppState>, arg: &str) -> String {
    let mut parts = arg.splitn(2, ' ');
    let sub = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("").trim();
    let result: std::result::Result<String, String> = match sub {
        "" => state
            .cron
            .jobs
            .all()
            .map(|all| {
                format!(
                    "定时任务: {} 个（scheduled {} / paused {} / completed {} / error {}）\n用 /cron list 查看，/cron create <schedule> | <prompt> 创建。",
                    all.len(),
                    all.iter().filter(|job| job.effective_state() == "scheduled").count(),
                    all.iter().filter(|job| job.effective_state() == "paused").count(),
                    all.iter().filter(|job| job.effective_state() == "completed").count(),
                    all.iter().filter(|job| job.effective_state() == "error").count(),
                )
            })
            .map_err(|err| format!("{err:#}")),
        "list" => {
            let all = rest.contains("--all");
            crate::cron::jobs::summary(&state.cron.jobs, all)
                .map_err(|err| format!("{err:#}"))
        }
        "show" => {
            if rest.is_empty() {
                Err("用法: /cron show <id>".to_string())
            } else {
                match state.cron.jobs.resolve(rest) {
                    Ok(job) => serde_json::to_string_pretty(&crate::cron::jobs::public_job(&job))
                        .map_err(|err| format!("{err:#}")),
                    Err(err) => Err(format!("{err:#}")),
                }
            }
        }
        "add" | "create" => {
            match crate::cron::jobs::parse_slash_add(rest) {
                Ok((schedule, prompt)) => {
                    let new = crate::cron::jobs::NewJob {
                        schedule,
                        prompt: Some(prompt),
                        deliver: Some("telegram".to_string()),
                        ..crate::cron::jobs::NewJob::default()
                    };
                    match crate::cron::jobs::create_job(&state.cron.jobs, true, new) {
                        Ok(job) => Ok(format!(
                            "已创建 cron 任务 {}（{}），下次运行: {}",
                            job.id,
                            job.name,
                            job.next_run_at.as_deref().unwrap_or("-")
                        )),
                        Err(err) => Err(format!("{err:#}")),
                    }
                }
                Err(err) => Err(format!("{err:#}")),
            }
        }
        "pause" => {
            if rest.is_empty() {
                Err("用法: /cron pause <id> [reason]".to_string())
            } else {
                let mut split = rest.splitn(2, ' ');
                let target = split.next().unwrap_or("");
                let reason = split.next().map(str::trim).filter(|value| !value.is_empty());
                match crate::cron::jobs::pause_job(&state.cron.jobs, target, reason.map(ToString::to_string)) {
                    Ok(job) => Ok(format!("已暂停 cron 任务 {}（{}）", job.id, job.name)),
                    Err(err) => Err(format!("{err:#}")),
                }
            }
        }
        "resume" => {
            if rest.is_empty() {
                Err("用法: /cron resume <id>".to_string())
            } else {
                match crate::cron::jobs::resume_job(&state.cron.jobs, rest) {
                    Ok(job) => Ok(format!(
                        "已恢复 cron 任务 {}（{}），下次运行: {}",
                        job.id,
                        job.name,
                        job.next_run_at.as_deref().unwrap_or("-")
                    )),
                    Err(err) => Err(format!("{err:#}")),
                }
            }
        }
        "remove" | "rm" | "delete" => {
            if rest.is_empty() {
                Err("用法: /cron remove <id>".to_string())
            } else {
                match state.cron.jobs.resolve(rest) {
                    Ok(job) => {
                        if state.cron.is_running(&job.id) {
                            state
                                .cron
                                .cancel_and_wait(&job.id, std::time::Duration::from_secs(5))
                                .await;
                        }
                        match crate::cron::jobs::remove_job(&state.cron.jobs, &job.id) {
                            Ok(removed) => {
                                let _ = state.cron.store.delete_notepad(&removed.id).await;
                                Ok(format!("已删除 cron 任务 {}（{}）", removed.id, removed.name))
                            }
                            Err(err) => Err(format!("{err:#}")),
                        }
                    }
                    Err(err) => Err(format!("{err:#}")),
                }
            }
        }
        "run" => {
            if rest.is_empty() {
                Err("用法: /cron run <id>".to_string())
            } else {
                match state.cron.jobs.resolve(rest) {
                    Ok(job) => {
                        if job.is_completed() {
                            Err("job is completed; create a new job".to_string())
                        } else if state.cron.is_running(&job.id) {
                            Err("job is already running".to_string())
                        } else {
                            let trigger = crate::cron::service::CronTrigger {
                                job_id: job.id.clone(),
                                prompt: None,
                                source: "telegram".to_string(),
                                notify_session: None,
                            };
                            match state.cron.trigger_tx.send(trigger) {
                                Ok(()) => Ok(format!("已开始运行 cron 任务 {}", job.id)),
                                Err(_) => Err("cron scheduler unavailable".to_string()),
                            }
                        }
                    }
                    Err(err) => Err(format!("{err:#}")),
                }
            }
        }
        "cancel" => {
            if rest.is_empty() {
                Err("用法: /cron cancel <id>".to_string())
            } else {
                match state.cron.jobs.resolve(rest) {
                    Ok(job) => {
                        let cancelled = state.cron.cancel(&job.id);
                        Ok(if cancelled {
                            format!("已请求取消 cron 任务 {}", job.id)
                        } else {
                            format!("该任务当前没有运行中的实例: {}", job.id)
                        })
                    }
                    Err(err) => Err(format!("{err:#}")),
                }
            }
        }
        "status" => match crate::cron::scheduler::status(state).await {
            Ok(status) => serde_json::to_string_pretty(&status).map_err(|err| format!("{err:#}")),
            Err(err) => Err(format!("{err:#}")),
        },
        "runs" => {
            let job_id = if rest.is_empty() {
                None
            } else {
                match state.cron.jobs.resolve(rest) {
                    Ok(job) => Some(job.id),
                    Err(err) => return format!("错误: {err:#}"),
                }
            };
            match state.cron.store.list_executions(job_id.as_deref(), 10).await {
                Ok(rows) if rows.is_empty() => Ok("没有运行记录。".to_string()),
                Ok(rows) => Ok(rows
                    .iter()
                    .map(crate::cron::store::describe_execution)
                    .collect::<Vec<_>>()
                    .join("\n")),
                Err(err) => Err(format!("{err:#}")),
            }
        }
        "incidents" => {
            let mut split = rest.splitn(2, ' ');
            let action = split.next().unwrap_or("");
            let id = split.next().unwrap_or("").trim();
            if action == "ack" {
                if id.is_empty() {
                    Err("用法: /cron incidents ack <id>".to_string())
                } else {
                    match state.cron.store.ack_incident(id).await {
                        Ok(true) => Ok("已关闭该 incident".to_string()),
                        Ok(false) => Err("未找到该 incident".to_string()),
                        Err(err) => Err(format!("{err:#}")),
                    }
                }
            } else {
                match state.cron.store.list_incidents(None).await {
                    Ok(rows) if rows.is_empty() => Ok("没有 incident。".to_string()),
                    Ok(rows) => Ok(rows
                        .iter()
                        .take(10)
                        .map(|row| {
                            format!(
                                "{} state={} occurrences={} last={}\n{}",
                                row.id, row.state, row.occurrences, row.last_at, row.detail
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")),
                    Err(err) => Err(format!("{err:#}")),
                }
            }
        }
        other => Err(format!(
            "未知 /cron 子命令 {other}；可用: list, show, add, create, pause, resume, remove, run, cancel, status, runs, incidents"
        )),
    };
    match result {
        Ok(text) => text,
        Err(err) => format!("错误: {err}"),
    }
}

pub async fn send_text(
    client: &TelegramClient,
    config: &TelegramConfig,
    chat_id: i64,
    text: &str,
) -> Result<()> {
    send_text_with_id(client, config, chat_id, text)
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
) -> Result<Option<i32>> {
    ensure_allowed_chat(config, chat_id)?;
    let bot = &client.bot;
    let chat = ChatId(chat_id);
    if rich_ok(config, text) {
        let parts = prepare_rich_parts(text);
        if parts.len() <= MAX_SPLIT_MESSAGES {
            let mut last_id = None;
            for part in &parts {
                last_id = send_one_rich_or_fallback(bot, config, chat, part).await?;
            }
            return Ok(last_id);
        }
        return send_document(bot, chat, text).await;
    }
    send_markdown_path(bot, chat, text).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TelegramMediaKind {
    Photo,
    Animation,
    Voice,
    Audio,
    Video,
    Document,
}

fn media_kind(path: &Path) -> TelegramMediaKind {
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
    let result = match kind {
        TelegramMediaKind::Photo => bot
            .send_photo(chat, InputFile::file(path))
            .await
            .map(|_| ()),
        TelegramMediaKind::Animation => bot
            .send_animation(chat, InputFile::file(path))
            .await
            .map(|_| ()),
        TelegramMediaKind::Voice => bot
            .send_voice(chat, InputFile::file(path))
            .await
            .map(|_| ()),
        TelegramMediaKind::Audio => bot
            .send_audio(chat, InputFile::file(path))
            .await
            .map(|_| ()),
        TelegramMediaKind::Video => bot
            .send_video(chat, InputFile::file(path))
            .await
            .map(|_| ()),
        TelegramMediaKind::Document => bot
            .send_document(chat, InputFile::file(path))
            .await
            .map(|_| ()),
    };
    if let Err(err) = result {
        if kind == TelegramMediaKind::Document {
            return Err(err.into());
        }
        log::warn!(
            "Telegram {kind:?} 发送失败，降级为 document: {err} ({})",
            path.display()
        );
        bot.send_document(chat, InputFile::file(path)).await?;
    }
    Ok(())
}

fn ensure_allowed_chat(config: &TelegramConfig, chat_id: i64) -> Result<()> {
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

const MAX_DOWNLOAD_BYTES: u64 = 20 * 1024 * 1024;
const MAX_UPLOAD_BYTES: u64 = 50 * 1024 * 1024;
/// Past this many chunks a reply goes out as one `.md` file: hundreds of
/// back-to-back `sendMessage` calls trip Telegram flood control.
const MAX_SPLIT_MESSAGES: usize = 8;
pub(crate) const MAX_MESSAGE_UTF16: usize = 4096;

fn ensure_file_size(size: u64, limit: u64, operation: &str) -> Result<()> {
    if size > limit {
        bail!(
            "文件过大（{} 字节），超过 {operation} 上限 {} 字节",
            size,
            limit
        );
    }
    Ok(())
}

pub(crate) async fn reply(bot: &Bot, chat_id: ChatId, text: &str) -> Result<()> {
    bot.send_message(chat_id, truncate(text, MAX_MESSAGE_UTF16))
        .await?;
    Ok(())
}

async fn download_photo(
    bot: &Bot,
    paths: &PishPaths,
    session: &Session,
    photo: &PhotoSize,
) -> Result<PathBuf> {
    ensure_file_size(
        u64::from(photo.file.size),
        MAX_DOWNLOAD_BYTES,
        "Telegram 下载",
    )?;
    let file = bot.get_file(photo.file.id.clone()).await?;
    let dir = paths.attachments.join(&session.id);
    tokio::fs::create_dir_all(&dir).await?;
    let path = dir.join(format!("{}.jpg", photo.file.unique_id));
    let mut dst = tokio::fs::File::create(&path).await?;
    bot.download_file(&file.path, &mut dst).await?;
    Ok(path)
}

async fn download_document(
    bot: &Bot,
    paths: &PishPaths,
    session: &Session,
    document: &Document,
) -> Result<PathBuf> {
    ensure_file_size(
        u64::from(document.file.size),
        MAX_DOWNLOAD_BYTES,
        "Telegram 下载",
    )?;
    let file = bot.get_file(document.file.id.clone()).await?;
    let dir = paths.attachments.join(&session.id);
    tokio::fs::create_dir_all(&dir).await?;
    let name = document
        .file_name
        .clone()
        .unwrap_or_else(|| document.file.unique_id.to_string());
    let name = safe_file_name(&name);
    let unique_id = document.file.unique_id.to_string();
    let name = if name.contains(&unique_id) {
        name
    } else {
        format!("{unique_id}-{name}")
    };
    let path = dir.join(name);
    let mut dst = tokio::fs::File::create(&path).await?;
    bot.download_file(&file.path, &mut dst).await?;
    Ok(path)
}

fn safe_file_name(name: &str) -> String {
    let name = Path::new(name)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("file");
    if name.is_empty() || name == "." || name == ".." {
        "file".to_string()
    } else {
        name.to_string()
    }
}

fn clean_message_text(text: &str) -> String {
    text.chars()
        .filter(|ch| *ch == '\n' || *ch == '\t' || !ch.is_control())
        .collect()
}

fn parse_history_args(arg: &str) -> std::result::Result<(usize, Option<i64>), String> {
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

fn parse_read_args(arg: &str) -> std::result::Result<(&str, usize), String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn step_event(iteration: u32) -> TurnEvent {
        TurnEvent::Step {
            turn_id: "t".into(),
            iteration,
            max_iterations: 8,
        }
    }

    fn text_event(text: &str) -> TurnEvent {
        TurnEvent::Text {
            turn_id: "t".into(),
            text: text.into(),
        }
    }

    fn tool_event() -> TurnEvent {
        TurnEvent::ToolStarted {
            turn_id: "t".into(),
            call_id: "c".into(),
            name: "shell".into(),
            index: 0,
            total: 1,
        }
    }

    fn completed_event() -> TurnEvent {
        TurnEvent::Completed {
            turn_id: "t".into(),
            message_id: "m".into(),
            exit_reason: "completed".into(),
            usage: crate::usage::TokenUsage::default(),
            estimated_cost_usd: 0.0,
        }
    }

    fn msg(json: &str) -> Message {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn update_gate_covers_latest_busy_force_and_idle() {
        let info = |available: bool| crate::update::UpdateInfo {
            available,
            current_version: "0.0.5".to_string(),
            latest_version: Some("0.0.6".to_string()),
            ..Default::default()
        };
        let busy = ["s1".to_string()];
        assert!(matches!(
            update_gate(&info(false), &[], false),
            UpdateGate::Latest
        ));
        assert!(matches!(
            update_gate(&info(false), &busy, false),
            UpdateGate::Latest
        ));
        assert!(matches!(
            update_gate(&info(true), &busy, false),
            UpdateGate::Busy
        ));
        assert!(matches!(
            update_gate(&info(true), &busy, true),
            UpdateGate::Proceed
        ));
        assert!(matches!(
            update_gate(&info(true), &[], false),
            UpdateGate::Proceed
        ));
    }

    #[test]
    fn reply_input_prefers_partial_quote() {
        let quoted = msg(r#"{
              "message_id": 10,
              "date": 0,
              "chat": {"id": 1, "type": "private"},
              "text": "这个为什么失败",
              "quote": {"text": "原始", "position": 0},
              "reply_to_message": {
                "message_id": 9,
                "date": 0,
                "chat": {"id": 1, "type": "private"},
                "text": "原始问题"
              }
            }"#);
        let reply = ReplyInput::from_message(&quoted).expect("reply");
        assert_eq!(reply.partial.as_deref(), Some("原始"));
        assert_eq!(reply.full.as_deref(), Some("原始问题"));
        assert_eq!(reply.id, MessageId(9));
    }

    #[test]
    fn reply_input_falls_back_to_full_text() {
        let quoted = msg(r#"{
              "message_id": 10,
              "date": 0,
              "chat": {"id": 1, "type": "private"},
              "text": "这个为什么失败",
              "reply_to_message": {
                "message_id": 9,
                "date": 0,
                "chat": {"id": 1, "type": "private"},
                "text": "原始问题"
              }
            }"#);
        let reply = ReplyInput::from_message(&quoted).expect("reply");
        assert_eq!(reply.partial, None);
        assert_eq!(reply.full.as_deref(), Some("原始问题"));
    }

    #[test]
    fn reply_input_without_reply_is_none() {
        let plain = msg(r#"{
              "message_id": 10,
              "date": 0,
              "chat": {"id": 1, "type": "private"},
              "text": "没有引用"
            }"#);
        assert!(ReplyInput::from_message(&plain).is_none());
    }

    #[test]
    fn reply_to_media_has_no_body() {
        let quoted = msg(r#"{
              "message_id": 10,
              "date": 0,
              "chat": {"id": 1, "type": "private"},
              "text": "这张图哪里有问题",
              "reply_to_message": {
                "message_id": 9,
                "date": 0,
                "chat": {"id": 1, "type": "private"},
                "photo": [
                  {"file_id": "f", "file_unique_id": "u", "width": 1, "height": 1}
                ]
              }
            }"#);
        let reply = ReplyInput::from_message(&quoted).expect("reply");
        assert_eq!(reply.full, None);
        assert_eq!(reply.partial, None);
    }

    #[test]
    fn quote_prefix_labels_and_truncates() {
        assert_eq!(
            quote_block("  原始问题  ", false),
            "[引用: 「原始问题」]\n\n"
        );
        assert_eq!(
            quote_block("选中", true),
            "[引用（选中片段）: 「选中」]\n\n"
        );

        let long = "字".repeat(2200);
        let truncated = truncate_chars(&long, QUOTE_MAX_CHARS);
        assert_eq!(truncated.chars().count(), QUOTE_MAX_CHARS + 1);
        assert!(truncated.ends_with('…'));
        assert_eq!(truncate_chars("短", QUOTE_MAX_CHARS), "短");
    }

    #[test]
    fn terminal_reaction_maps_each_terminal_event() {
        assert_eq!(
            terminal_reaction(&completed_event()),
            Some(Some(REACTION_DONE))
        );
        assert_eq!(
            terminal_reaction(&TurnEvent::Failed {
                turn_id: "t".into(),
                error: "boom".into(),
                exit_reason: "failed".into(),
            }),
            Some(Some(REACTION_FAILED))
        );
        // A stop is the user's own decision, not a failure: clear the reaction.
        assert_eq!(
            terminal_reaction(&TurnEvent::Interrupted {
                turn_id: "t".into(),
                reason: "user".into(),
            }),
            Some(None)
        );
        // Nothing in between touches the acknowledgement.
        assert_eq!(terminal_reaction(&step_event(1)), None);
        assert_eq!(terminal_reaction(&text_event("继续")), None);
        assert_eq!(
            terminal_reaction(&TurnEvent::Started {
                turn_id: "t".into(),
                admission_id: None,
            }),
            None
        );
    }

    #[test]
    fn reaction_defaults_are_on() {
        let config = TelegramConfig::default();
        assert!(config.reactions);
        assert_eq!(config.album_debounce_ms, 800);
    }

    /// Drives the exact segmentation the event loop uses and collects the text
    /// it would hand to `deliver_text`.
    fn reply_messages(events: &[TurnEvent]) -> Vec<String> {
        let mut segments = ReplySegments::default();
        events
            .iter()
            .filter_map(|event| segments.apply(event))
            .collect()
    }

    #[test]
    fn each_iteration_becomes_its_own_message() {
        let messages = reply_messages(&[
            step_event(1),
            text_event("A"),
            step_event(2),
            text_event("B"),
            completed_event(),
        ]);
        assert_eq!(messages, ["A", "B"]);
    }

    #[test]
    fn tool_call_flushes_pending_prose() {
        let messages = reply_messages(&[
            step_event(1),
            text_event("先查一下"),
            tool_event(),
            text_event("结果如下"),
            completed_event(),
        ]);
        assert_eq!(messages, ["先查一下", "结果如下"]);
    }

    #[test]
    fn completed_after_flush_sends_no_placeholder() {
        let messages = reply_messages(&[
            step_event(1),
            text_event("A"),
            tool_event(),
            completed_event(),
        ]);
        assert_eq!(messages, ["A"]);
    }

    #[test]
    fn empty_turn_keeps_completion_placeholder() {
        assert_eq!(reply_messages(&[step_event(1), completed_event()]), [""]);
    }

    #[test]
    fn every_boundary_flushes_the_prose_before_it() {
        // Dedup is by content, not by iteration number, so any Step or
        // ToolStarted is a boundary. A duplicate Step therefore splits: the
        // text between the two boundaries is two distinct segments.
        let messages = reply_messages(&[
            step_event(1),
            text_event("A"),
            step_event(1),
            text_event("B"),
            completed_event(),
        ]);
        assert_eq!(messages, ["A", "B"]);
    }

    #[test]
    fn identical_segment_is_never_sent_twice() {
        // Same prose before and after a boundary: the second delivery is
        // suppressed by content dedup instead of duplicating the message.
        let messages = reply_messages(&[
            step_event(1),
            text_event("same text"),
            step_event(2),
            text_event("same   text"),
            completed_event(),
        ]);
        assert_eq!(messages, ["same text"]);
    }

    #[test]
    fn prose_survives_reordered_step_events() {
        // A Step arriving before its own Text must not lose or merge it.
        let messages = reply_messages(&[
            step_event(2),
            text_event("second"),
            step_event(1),
            text_event(" first"),
            completed_event(),
        ]);
        assert_eq!(messages, ["second", "first"]);
    }

    #[test]
    fn file_size_limit_rejects_oversized() {
        assert!(ensure_file_size(20, 20, "test").is_ok());
        let err = ensure_file_size(21, 20, "test").unwrap_err();
        assert!(err.to_string().contains("文件过大"));
    }

    #[test]
    fn rich_delivery_is_gated_for_cjk_and_details_math() {
        let table = "| 名称 | 数值 |\n| --- | --- |\n| 甲 | 1 |";
        let defaults = TelegramConfig::default();
        assert!(telegram_rich::has_cjk(table));
        assert!(rich_ok(
            &TelegramConfig::default(),
            "| a | b |\n| --- | --- |\n| 1 | 2 |"
        ));
        assert!(
            !rich_ok(&defaults, table),
            "CJK rich rendering is off by default"
        );
        let cjk_allowed = TelegramConfig {
            allow_cjk_rich_messages: true,
            ..TelegramConfig::default()
        };
        assert!(rich_ok(&cjk_allowed, table));
        let disabled = TelegramConfig {
            rich_messages: false,
            ..TelegramConfig::default()
        };
        assert!(!rich_ok(&disabled, "| a | b |\n| --- | --- |\n| 1 | 2 |"));
        assert!(!rich_ok(
            &TelegramConfig::default(),
            "<details><summary>s</summary>$$x$$</details>"
        ));
    }

    #[test]
    fn prepare_rich_parts_keeps_normalized_parts_under_the_cap() {
        // Each soft break gains two spaces, so a raw part at the cap grows past it.
        let text = "abcdefghij\n".repeat(4000);
        let parts = prepare_rich_parts(&text);
        assert!(parts.len() > 1, "{parts:?}");
        for part in &parts {
            let normalized = part.normalized.chars().count();
            assert!(
                normalized <= telegram_rich::RICH_MAX_CHARS,
                "normalized part over the cap: {normalized}"
            );
            // The raw part is what a MarkdownV2 fallback sends.
            assert!(part.raw.contains("abcdefghij"), "{}", part.raw);
        }
    }

    #[test]
    fn render_markdown_chunks_stays_under_the_ceiling_in_one_render() {
        // The counters are process-global; hold the perf guard so a concurrent
        // test cannot reset them mid-measurement.
        let _perf = crate::perf::guard();
        crate::perf::reset();
        // Every `.` escapes to `\.`, so the rendered text is much longer than
        // the raw markdown.
        let text = format!("**{}**", "a. ".repeat(3000));
        let (chunks, oversized) = render_markdown_chunks(&text);
        assert!(
            !oversized,
            "a scalable reply must not need the document fallback"
        );
        assert!(chunks.len() > 1);
        for chunk in &chunks {
            assert!(
                utf16_len(chunk) <= MAX_MESSAGE_UTF16,
                "formatted chunk over the ceiling: {}",
                utf16_len(chunk)
            );
        }
        assert_eq!(
            crate::perf::snapshot().markdown_renders,
            1,
            "the whole reply is rendered exactly once"
        );
    }

    #[test]
    fn truncate_counts_utf16_units() {
        let text = "😀".repeat(3000);
        assert_eq!(utf16_len(&text), 6000);
        let truncated = truncate(&text, MAX_MESSAGE_UTF16);
        assert!(utf16_len(&truncated) <= MAX_MESSAGE_UTF16);
        assert!(truncated.ends_with("[truncated]"));
        assert!(truncated.starts_with('😀'));
    }

    #[test]
    fn stop_reports_no_running_turn() {
        assert_eq!(
            super::interrupt_message(&crate::session::InterruptOutcome::NotRunning, 0),
            "没有正在运行的回合"
        );
        assert!(
            super::interrupt_message(
                &crate::session::InterruptOutcome::Interrupted {
                    turn_id: "turn-1".to_string()
                },
                2
            )
            .contains("已停止 2 个后台进程")
        );
        assert_eq!(
            super::interrupt_message(
                &crate::session::InterruptOutcome::ReviewCancelled {
                    review_id: "review-1".to_string()
                },
                0
            ),
            "已取消后台自审 review-1"
        );
    }

    #[test]
    fn command_menu_is_valid() {
        let mut seen = std::collections::HashSet::new();
        for (name, description) in COMMANDS {
            assert!(!name.is_empty() && name.len() <= 32, "{name}");
            assert!(
                name.chars()
                    .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_'),
                "{name}"
            );
            assert!(seen.insert(*name), "duplicate command: {name}");
            assert!(
                (3..=256).contains(&description.chars().count()),
                "{name}: {description}"
            );
        }
        assert!(COMMANDS.len() >= 10);
    }

    #[test]
    fn history_and_read_args_parse() {
        assert_eq!(parse_history_args("").unwrap(), (100, None));
        assert_eq!(parse_history_args("20 --before 7").unwrap(), (20, Some(7)));
        assert!(parse_history_args("--before").is_err());
        assert!(parse_history_args("--before x").is_err());
        assert!(parse_history_args("oops").is_err());
        assert_eq!(parse_read_args("abc").unwrap(), ("abc", 5));
        assert_eq!(parse_read_args("abc 12").unwrap(), ("abc", 12));
        assert!(parse_read_args("abc 21").is_err());
        assert!(parse_read_args("").is_err());
    }

    #[tokio::test]
    async fn duplicate_telegram_message_creates_one_admission() {
        let dir = std::env::temp_dir().join(format!("pish-tg-admit-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = PishPaths {
            home: dir.to_path_buf(),
            config: dir.join("config.json"),
            db: dir.join("state.db"),
            lock: dir.join("pish.lock"),
            socket: dir.join("pish.sock"),
            logs: dir.join("logs"),
            memories: dir.join("memories"),
            skills: dir.join("skills"),
            attachments: dir.join("attachments"),
        };
        let store = crate::store::Store::open(&paths).await.unwrap();
        store
            .create_session("s1", "t", "m", "system")
            .await
            .unwrap();
        let submission_id = telegram_submission_id(ChatId(42), MessageId(7));
        let mut ids = Vec::new();
        for admission_id in ["a1", "a2"] {
            let (row, created) = store
                .enqueue_admission(crate::store::SubmitAdmission {
                    kind: "user",
                    id: admission_id,
                    session_id: "s1",
                    submission_id: &submission_id,
                    text: "hi",
                    origin: Some("telegram:42"),
                    images_json: "[]",
                })
                .await
                .unwrap();
            ids.push((row.id, created));
        }
        assert!(ids[0].1, "first delivery must enqueue");
        assert!(!ids[1].1, "redelivery must reuse the admission");
        assert_eq!(ids[0].0, ids[1].0);

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn submission_ids_are_unique_per_message() {
        assert_eq!(
            telegram_submission_id(ChatId(42), MessageId(7)),
            "telegram:42:7"
        );
        assert_ne!(
            telegram_submission_id(ChatId(42), MessageId(7)),
            telegram_submission_id(ChatId(42), MessageId(8))
        );
    }

    #[test]
    fn media_kind_routes_by_extension() {
        assert_eq!(media_kind(Path::new("a.jpg")), TelegramMediaKind::Photo);
        assert_eq!(media_kind(Path::new("a.gif")), TelegramMediaKind::Animation);
        assert_eq!(media_kind(Path::new("a.ogg")), TelegramMediaKind::Voice);
        assert_eq!(media_kind(Path::new("a.mp3")), TelegramMediaKind::Audio);
        assert_eq!(media_kind(Path::new("a.mp4")), TelegramMediaKind::Video);
        assert_eq!(media_kind(Path::new("a.pdf")), TelegramMediaKind::Document);
    }

    #[test]
    fn outbound_targets_must_match_whitelist() {
        let config = TelegramConfig {
            bot_token: "token".to_string(),
            allowed_user_id: Some(42),
            ..TelegramConfig::default()
        };
        assert!(ensure_allowed_chat(&config, 42).is_ok());
        assert!(ensure_allowed_chat(&config, 43).is_err());
        assert!(ensure_allowed_chat(&config, -100).is_err());
    }

    #[test]
    fn image_document_detection_uses_mime_and_extension() {
        let png = Document {
            file: FileMeta {
                id: "id".into(),
                unique_id: "unique".into(),
                size: 0,
            },
            thumbnail: None,
            file_name: Some("shot.png".to_string()),
            mime_type: None,
        };
        assert_eq!(image_document_mime(&png), Some("image/png"));

        let text = Document {
            file: FileMeta {
                id: "id".into(),
                unique_id: "unique".into(),
                size: 0,
            },
            thumbnail: None,
            file_name: Some("notes.txt".to_string()),
            mime_type: None,
        };
        assert_eq!(image_document_mime(&text), None);
    }
}
