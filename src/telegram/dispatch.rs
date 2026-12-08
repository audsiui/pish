use std::sync::Arc;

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

pub(crate) const COMMANDS: &[(&str, &str)] = &[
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
    ("stop", "中断当前回合并停止后台子代理"),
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

pub(crate) async fn on_message(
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
        log::warn!("telegram callback failed: {err:#}");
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
        Ok(_) => log::info!("telegram command menu registered ({count} commands)"),
        Err(err) => log::warn!("telegram set_my_commands failed: {err}"),
    }
}
