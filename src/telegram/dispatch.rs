use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use teloxide::prelude::*;
use teloxide::types::BotCommand;

use crate::config::TelegramConfig;
use crate::daemon::AppState;

use super::ingest::handle_message;
use super::sending::{MAX_MESSAGE_UTF16, truncate};

pub(crate) const HELP: &str = "\
/start            欢迎
/id               获取你的 Telegram 用户 ID
/help             命令列表
/new              新建会话
/resume [id|序号] 列出或恢复会话
/usage            查看当前会话用量、缓存命中与上下文
/model <name>     切换当前会话模型
/reasoning [level] 查看或设置思考等级（auto/none/minimal/low/medium/high/xhigh/max；auto = 不发送该字段，用提供商默认）
/refresh          重建系统提示（下一次模型请求时生效）
/title <text>     设置会话标题
/steer <text>     不打断当前回合，把纠正插到下一次模型请求前
/retry            撤回上一轮提问并重新发送（中断后也可用）
/stop             中断当前回合
/restart [force]  重启 daemon；忙时默认拒绝
/update [force]   更新到最新版本；忙时默认拒绝
/status           显示 daemon 与会话状态
/compact          压缩当前会话
/queue            查看排队消息（含序号）
/queue cancel <n> 取消第 n 条排队消息
/queue clear      清空队列
/discard          丢弃未知回合并恢复队列
/skill [name]     列出或加载技能";

pub(crate) const COMMANDS: &[(&str, &str)] = &[
    ("start", "欢迎使用"),
    ("id", "获取 Telegram 用户 ID"),
    ("help", "命令列表"),
    ("new", "新建会话"),
    ("resume", "列出或恢复会话"),
    ("usage", "查看 token 用量"),
    ("model", "切换当前会话模型"),
    ("reasoning", "查看或设置思考等级"),
    ("refresh", "重建系统提示"),
    ("title", "设置会话标题"),
    ("steer", "插话到当前回合（下一步生效）"),
    ("retry", "撤回上一轮提问并重新发送（中断后也可用）"),
    ("stop", "中断当前回合并停止后台子代理"),
    ("restart", "重启 daemon"),
    ("update", "更新 pish 到最新版本"),
    ("status", "显示状态"),
    ("compact", "压缩当前会话"),
    ("queue", "查看队列、取消第 n 条或清空"),
    ("discard", "丢弃未知回合并恢复队列"),
    ("skill", "列出或加载技能"),
];

/// Base delay before restarting the adapter after a failed attempt.
pub(super) const RETRY_BASE_DELAY: Duration = Duration::from_secs(1);
/// Upper bound for the exponential backoff between adapter restarts.
pub(super) const RETRY_MAX_DELAY: Duration = Duration::from_secs(60);

/// One failed adapter attempt. `connected` records whether the bot identity
/// was verified before the failure, so the supervisor resets its backoff once
/// a real connection was established and later dropped.
pub(super) struct AttemptFailure {
    connected: bool,
    message: String,
}

impl AttemptFailure {
    pub(super) fn before_connect(message: impl Into<String>) -> Self {
        Self {
            connected: false,
            message: message.into(),
        }
    }

    pub(super) fn after_connect(message: impl Into<String>) -> Self {
        Self {
            connected: true,
            message: message.into(),
        }
    }
}

/// Exponential backoff capped at [`RETRY_MAX_DELAY`]. `failures` counts
/// consecutive failed attempts since the last successful connection:
/// 0 -> base, 1 -> 2x, 2 -> 4x, and so on.
pub(super) fn retry_delay(failures: u32, base: Duration) -> Duration {
    let factor = 1u32 << failures.min(16);
    base.saturating_mul(factor).min(RETRY_MAX_DELAY)
}

/// Runs one adapter attempt. The initial `get_me` is checked explicitly
/// because `Dispatcher::dispatch()` panics when it fails; this returns a
/// retryable failure instead and only marks the adapter `running` after
/// Telegram accepted the bot.
async fn run_once(
    state: Arc<AppState>,
    config: TelegramConfig,
    bot: Bot,
) -> std::result::Result<(), AttemptFailure> {
    bot.get_me()
        .send()
        .await
        .map_err(|err| AttemptFailure::before_connect(format!("Telegram get_me 失败: {err}")))?;
    log::info!("Telegram 长轮询启动");
    register_commands(&bot, config.allowed_user_id.is_none()).await;

    let handler = teloxide::dptree::entry()
        .branch(Update::filter_message().endpoint(on_message))
        .branch(Update::filter_callback_query().endpoint(on_callback));
    // `try_dispatch_with_listener` returns the initial `get_me` error instead
    // of letting the `.expect(...)` inside `Dispatcher::dispatch()` panic.
    let listener = teloxide::update_listeners::polling_default(bot.clone()).await;
    state.set_telegram_health("running", None);
    let mut dispatcher = teloxide::dispatching::Dispatcher::builder(bot, handler)
        .dependencies(teloxide::dptree::deps![state, config])
        .build();
    dispatcher
        .try_dispatch_with_listener(
            listener,
            teloxide::error_handlers::LoggingErrorHandler::with_custom_text(
                "Telegram 更新监听错误",
            ),
        )
        .await
        .map_err(|err| AttemptFailure::after_connect(format!("Telegram 更新轮询失败: {err}")))?;
    Err(AttemptFailure::after_connect("Telegram 长轮询意外停止"))
}

/// Supervises adapter attempts until the daemon shuts down. A failed attempt
/// marks the adapter health as `error` and is restarted with exponential
/// backoff; a successful `get_me` inside `run_once` marks it `running` again.
/// Shutdown cancels both an active attempt and the wait between retries.
pub(super) async fn supervise_attempts<F, Fut>(
    state: &AppState,
    base_delay: Duration,
    mut attempt: F,
) -> Result<()>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::result::Result<(), AttemptFailure>>,
{
    let mut failures: u32 = 0;
    loop {
        if state.shutdown.is_cancelled() {
            break;
        }
        let result = tokio::select! {
            biased;
            _ = state.shutdown.cancelled() => break,
            result = attempt() => result,
        };
        let (connected, message) = match result {
            Ok(()) => (true, "Telegram 长轮询意外停止".to_string()),
            Err(failure) => (failure.connected, failure.message),
        };
        if connected {
            failures = 0;
        }
        log::warn!("Telegram 适配器停止，将重启: {message}");
        state.set_telegram_health("error", Some(message));
        let delay = retry_delay(failures, base_delay);
        failures = failures.saturating_add(1);
        log::info!(
            "Telegram 适配器将在 {:.1}s 后重试（连续失败 {} 次）",
            delay.as_secs_f64(),
            failures
        );
        tokio::select! {
            biased;
            _ = state.shutdown.cancelled() => break,
            _ = tokio::time::sleep(delay) => {}
        }
    }
    Ok(())
}

pub async fn run(state: Arc<AppState>, config: TelegramConfig) -> Result<()> {
    let bot = state.telegram_client()?.bot.clone();
    run_with_bot(state, config, bot, RETRY_BASE_DELAY).await
}

/// Split from [`run`] so tests can inject a bot pointed at a local endpoint
/// and a short retry delay without talking to the real Telegram API.
pub(super) async fn run_with_bot(
    state: Arc<AppState>,
    config: TelegramConfig,
    bot: Bot,
    base_delay: Duration,
) -> Result<()> {
    let attempt_state = state.clone();
    let attempt_config = config.clone();
    let attempt_bot = bot.clone();
    supervise_attempts(state.as_ref(), base_delay, move || {
        let state = attempt_state.clone();
        let config = attempt_config.clone();
        let bot = attempt_bot.clone();
        async move { run_once(state, config, bot).await }
    })
    .await
}

pub(crate) async fn on_message(
    state: Arc<AppState>,
    config: TelegramConfig,
    bot: Bot,
    msg: Message,
) -> std::result::Result<(), teloxide::RequestError> {
    let chat_id = msg.chat.id;
    let reply_bot = bot.clone();
    if let Err(err) = handle_message(state, config, bot, msg).await {
        log::warn!("Telegram 消息处理失败: {err:#}");
        let _ = reply_bot
            .send_message(
                chat_id,
                truncate(&format!("错误: {err:#}"), MAX_MESSAGE_UTF16),
            )
            .await;
    }
    Ok(())
}

pub(crate) async fn on_callback(
    state: Arc<AppState>,
    config: TelegramConfig,
    bot: Bot,
    query: CallbackQuery,
) -> std::result::Result<(), teloxide::RequestError> {
    let query_id = query.id.clone();
    if let Err(err) =
        crate::telegram::interaction::handle_callback(state, config, bot.clone(), query).await
    {
        log::warn!("Telegram 回调处理失败: {err:#}");
        // A handler that fails before answering leaves the button spinning
        // until Telegram gives up; stop it here.
        let _ = bot.answer_callback_query(query_id).await;
    }
    Ok(())
}

pub(crate) async fn register_commands(bot: &Bot, allow_id: bool) {
    let commands = COMMANDS
        .iter()
        .filter(|(name, _)| *name != "id" || allow_id)
        .map(|(name, description)| BotCommand::new(*name, *description))
        .collect::<Vec<_>>();
    let count = commands.len();
    match bot.set_my_commands(commands).await {
        Ok(_) => log::info!("Telegram 命令菜单已注册（{count} 个命令）"),
        Err(err) => log::warn!("Telegram 设置命令菜单失败: {err}"),
    }
}
