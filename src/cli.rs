use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::io::{self, IsTerminal, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use tokio::runtime::Runtime;

use dialoguer::Select;

use crate::config::{Config, expand_tilde};
use crate::ipc::IpcClient;
use crate::paths::PishPaths;
use crate::protocol::WireMsg;
use crate::reasoning::ReasoningLevel;

#[derive(Parser, Debug)]
#[command(name = "pish", version, about = "pish - 个人 AI agent")]
pub struct Cli {
    /// 非交互执行一条提示词，打印结果后退出
    #[arg(short = 'p', long = "print", value_name = "PROMPT")]
    pub prompt: Option<String>,

    /// 继续最近一个会话
    #[arg(short = 'c', long = "continue")]
    pub continue_session: bool,

    /// 恢复指定会话 ID
    #[arg(long = "session")]
    pub session: Option<String>,

    /// 本次会话临时使用的模型
    #[arg(long = "model")]
    pub model: Option<String>,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug)]
#[allow(clippy::large_enum_variant)]
pub enum Command {
    /// 在前台运行守护进程
    Daemon,
    /// 交互式写入配置
    Setup,
    /// 显示 daemon 状态
    Status,
    /// 查看最近日志
    Logs {
        /// 持续跟随新日志
        #[arg(short = 'f', long)]
        follow: bool,
    },
    /// 后台启动 daemon
    Start,
    /// 停止 daemon
    Stop,
    /// 重启 daemon
    Restart,
    /// 检查配置、自动启动和 daemon 状态
    Doctor,
    /// 检查并安装新版本
    Update {
        /// 只检查，不下载安装
        #[arg(long)]
        check: bool,
        /// 强制更新：忽略忙碌会话和开发构建检查
        #[arg(long)]
        force: bool,
    },
    /// 读写配置
    Config {
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
    /// 管理会话
    Sessions {
        #[command(subcommand)]
        cmd: SessionsCmd,
    },
    /// 管理定时任务
    Cron {
        #[command(subcommand)]
        cmd: CronCmd,
    },
    #[command(name = "__handoff-helper", hide = true)]
    HandoffHelper {
        #[arg(long)]
        pid: u32,
    },
}

#[derive(Subcommand, Debug)]
pub enum CronCmd {
    /// 添加任务（旧参数形式，等同 create）
    Add {
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        schedule: String,
        #[arg(long)]
        prompt: String,
        #[arg(long)]
        deliver: Option<String>,
    },
    /// 创建任务
    Create(CreateArgs),
    /// 列出任务
    List {
        /// 也显示已完成/禁用的任务
        #[arg(long)]
        all: bool,
    },
    /// 显示任务详情
    Show { job: String },
    /// 修改任务
    Edit(EditArgs),
    /// 暂停任务
    Pause {
        job: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// 恢复任务
    Resume {
        job: String,
        /// 直接设定下一次运行时间（RFC3339）
        #[arg(long)]
        at: Option<String>,
        /// 立即运行一次
        #[arg(long)]
        run_now: bool,
    },
    /// 删除任务
    #[command(alias = "rm", alias = "delete")]
    Remove { job: String },
    /// 立即运行一次（不影响计划）
    Run {
        job: String,
        /// 本次运行的附加上下文
        #[arg(long)]
        prompt: Option<String>,
    },
    /// 取消正在运行的任务
    Cancel {
        job: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// 调度器状态
    Status,
    /// 运行历史
    Runs {
        job: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// 失败事件
    Incidents {
        #[arg(long)]
        state: Option<String>,
        /// ack
        #[arg(long)]
        action: Option<String>,
        #[arg(long)]
        id: Option<String>,
    },
    /// 任务 notepad
    Notepad {
        job: String,
        /// list | get | set | delete
        #[arg(long)]
        action: Option<String>,
        #[arg(long)]
        key: Option<String>,
        #[arg(long)]
        value: Option<String>,
    },
    /// 检查任务配置
    Doctor,
    /// 手动触发一次 tick（daemon 内执行）
    Tick,
}

#[derive(clap::Args, Debug, Default)]
pub struct CreateArgs {
    /// 计划：cron 表达式、`30m`、`every 2h`、`in 30m`、ISO 时间或自然语言
    pub schedule: String,
    /// 任务提示词
    pub prompt: Option<String>,
    /// 任务名（默认取 prompt 首行）
    #[arg(long)]
    pub name: Option<String>,
    /// 投递目标：telegram（白名单私聊）或 local；省略则 Telegram 启用时用 telegram
    #[arg(long)]
    pub deliver: Option<String>,
    /// 失败通知目标：telegram 或 local；省略则跟随 deliver
    #[arg(long)]
    pub failure_deliver: Option<String>,
    /// 运行次数上限；0 表示永久
    #[arg(long)]
    pub repeat: Option<i64>,
    /// 停机后是否补跑一次：on/off
    #[arg(long)]
    pub catch_up: Option<String>,
    /// 是否给投递内容加 cron 包装：on/off
    #[arg(long)]
    pub wrap_response: Option<String>,
    /// 注入的 skill，可重复
    #[arg(long = "skill")]
    pub skills: Vec<String>,
    /// 预处理脚本（绝对路径或 <PISH_HOME>/scripts 下的相对路径）
    #[arg(long)]
    pub script: Option<String>,
    /// 只运行脚本并投递 stdout，不调用模型
    #[arg(long)]
    pub no_agent: bool,
    /// 监控来源：URL 或脚本；输出变化时才运行 agent
    #[arg(long)]
    pub monitor: Option<String>,
    /// 作为上下文的上游任务，可重复
    #[arg(long = "context-from")]
    pub context_from: Vec<String>,
    /// 把本任务上一次输出注入 prompt
    #[arg(long)]
    pub continuity: bool,
    /// 逗号分隔的 toolset 名；空表示不使用工具
    #[arg(long)]
    pub enabled_toolsets: Option<String>,
    /// 运行目录（绝对路径）；省略则用 workspace
    #[arg(long)]
    pub workdir: Option<String>,
    /// 计划使用的 IANA 时区
    #[arg(long)]
    pub timezone: Option<String>,
    /// 宽限分钟数；0 表示不补跑
    #[arg(long)]
    pub grace_minutes: Option<u32>,
    /// 创建后立即暂停
    #[arg(long)]
    pub paused: bool,
    /// 暂停原因
    #[arg(long)]
    pub paused_reason: Option<String>,
}

#[derive(clap::Args, Debug, Default)]
pub struct EditArgs {
    pub job: String,
    #[arg(long)]
    pub schedule: Option<String>,
    #[arg(long)]
    pub prompt: Option<String>,
    #[arg(long)]
    pub name: Option<String>,
    #[arg(long)]
    pub deliver: Option<String>,
    #[arg(long)]
    pub failure_deliver: Option<String>,
    #[arg(long)]
    pub repeat: Option<i64>,
    #[arg(long)]
    pub catch_up: Option<String>,
    /// on | off | inherit
    #[arg(long)]
    pub wrap_response: Option<String>,
    #[arg(long = "skill")]
    pub skills: Vec<String>,
    #[arg(long)]
    pub script: Option<String>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    pub no_agent: Option<bool>,
    #[arg(long)]
    pub monitor: Option<String>,
    #[arg(long = "context-from")]
    pub context_from: Vec<String>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    pub continuity: Option<bool>,
    #[arg(long)]
    pub enabled_toolsets: Option<String>,
    #[arg(long)]
    pub clear_enabled_toolsets: bool,
    #[arg(long)]
    pub workdir: Option<String>,
    #[arg(long)]
    pub timezone: Option<String>,
    #[arg(long)]
    pub grace_minutes: Option<u32>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    pub paused: Option<bool>,
    #[arg(long)]
    pub paused_reason: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum ConfigCmd {
    Get { key: String },
    Set { key: String, value: String },
}

#[derive(Subcommand, Debug)]
pub enum SessionsCmd {
    List {
        /// Include cron run sessions (hidden by default).
        #[arg(long)]
        all: bool,
    },
    Show {
        id: String,
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    Rm {
        id: String,
    },
}

pub fn run(cli: Cli, paths: PishPaths, rt: &Runtime) -> Result<()> {
    match cli.command {
        Some(Command::Setup) => setup(&paths, rt),
        Some(Command::Daemon) => {
            let config = Config::load(&paths)?;
            rt.block_on(crate::daemon::run(paths, config))
        }
        Some(Command::Status) => status(&paths, rt),
        Some(Command::Logs { follow }) => logs(&paths, follow),
        Some(Command::Start) => start(&paths, rt),
        Some(Command::Stop) => stop(&paths, rt),
        Some(Command::Restart) => restart(&paths, rt),
        Some(Command::Doctor) => crate::doctor::run(&paths, rt),
        Some(Command::HandoffHelper { pid }) => crate::handoff::run_helper(&paths, rt, pid),
        Some(Command::Update { check, force }) => update(&paths, rt, check, force),
        Some(Command::Config { cmd }) => config_cmd(&paths, cmd),
        Some(Command::Sessions { cmd }) => sessions_cmd(&paths, rt, cmd),
        Some(Command::Cron { cmd }) => cron_command(&paths, rt, cmd),
        None => {
            if let Some(prompt) = cli.prompt {
                rt.block_on(headless(
                    &paths,
                    &prompt,
                    cli.continue_session,
                    cli.session.as_deref(),
                    cli.model.as_deref(),
                ))
            } else {
                rt.block_on(repl(
                    &paths,
                    cli.continue_session,
                    cli.session.as_deref(),
                    cli.model.as_deref(),
                ))
            }
        }
    }
}

fn setup(paths: &PishPaths, rt: &Runtime) -> Result<()> {
    let mut existing = None;
    if paths.config.exists() {
        println!("配置文件已存在: {}", paths.config.display());
        let overwrite = ask("覆盖现有配置? [y/N]（n = 保留现有值作为默认值继续）", "n");
        if !overwrite.eq_ignore_ascii_case("y") {
            match Config::load_raw(paths) {
                Ok(config) => {
                    println!("现有配置已加载，下面直接回车保留当前值。");
                    existing = Some(config);
                }
                Err(err) => {
                    eprintln!("读取现有配置失败: {err:#}");
                    eprintln!("将继续使用空配置。");
                }
            }
        }
    }

    println!("pish setup：配置 OpenAI 兼容接口。");
    println!(
        "API key 会以明文写入 {}，之后也可以用环境变量覆盖。",
        paths.config.display()
    );
    let api_base_default = existing
        .as_ref()
        .map(|config| config.api_base.clone())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "https://api.openai.com/v1".to_string());
    let api_base = ask("API base URL", &api_base_default);

    let existing_api_key = existing.as_ref().map(|config| config.api_key.as_str());
    let api_key = loop {
        let value = ask_secret("API key", existing_api_key);
        if !value.trim().is_empty() {
            break value;
        }
        eprintln!("不能为空，请重新输入。");
    };

    let model_default = existing
        .as_ref()
        .map(|config| config.model.clone())
        .unwrap_or_default();
    let model = choose_model(rt, &api_base, &api_key, &model_default)?;

    let reasoning_default = existing
        .as_ref()
        .and_then(|config| config.reasoning_effort)
        .map(|level| level.as_str())
        .unwrap_or("auto");
    let reasoning_effort = loop {
        let raw = ask(
            "思考强度 (auto/none/minimal/low/medium/high/xhigh/max)",
            reasoning_default,
        );
        match ReasoningLevel::parse(&raw) {
            Ok(level) => break level,
            Err(err) => eprintln!("{err}"),
        }
    };

    let context_default = existing
        .as_ref()
        .map(|config| config.context_window)
        .filter(|value| *value > 0)
        .unwrap_or(128000)
        .to_string();
    let context_window = ask("上下文窗口 tokens", &context_default)
        .parse::<u64>()
        .context("context_window 必须是整数")?;

    let workspace_default = existing
        .as_ref()
        .map(|config| config.workspace.display().to_string())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "~/pish-workspace".to_string());
    let workspace = expand_tilde(Path::new(&ask("工作区目录", &workspace_default)));
    std::fs::create_dir_all(&workspace)
        .with_context(|| format!("创建工作区失败: {}", workspace.display()))?;
    if ensure_workspace_agents(&workspace)? {
        println!(
            "已生成默认项目上下文: {}",
            workspace.join("AGENTS.md").display()
        );
    }

    let existing_token = existing.as_ref().and_then(|config| {
        let token = config.telegram.bot_token.trim();
        (!token.is_empty()).then_some(token)
    });
    let telegram_token = ask_secret(
        "Telegram bot token（留空则暂不启用；输入 - 清除）",
        existing_token,
    );
    let mut telegram = existing
        .as_ref()
        .map(|config| config.telegram.clone())
        .unwrap_or_default();
    if telegram_token.trim().is_empty() {
        telegram.bot_token.clear();
        telegram.allowed_user_id = None;
    } else {
        let user_default = existing
            .as_ref()
            .and_then(|config| config.telegram.allowed_user_id)
            .map(|id| id.to_string())
            .unwrap_or_default();
        let allowed_user_id = loop {
            let raw = ask(
                "Telegram 用户 ID（可留空；输入 - 清除；之后私聊 bot 发送 /id 获取）",
                &user_default,
            );
            let raw = raw.trim();
            if raw.is_empty() || raw == "-" {
                break None;
            }
            match raw.parse::<u64>() {
                Ok(id) => break Some(id),
                Err(_) => eprintln!("Telegram 用户 ID 必须是整数，或留空"),
            }
        };
        telegram.bot_token = telegram_token.trim().to_string();
        telegram.allowed_user_id = allowed_user_id;
    }

    let update_default = match &existing {
        Some(config) => config.update_repo.clone().unwrap_or_default(),
        None => "audsiui/pish".to_string(),
    };
    let update_repo = ask(
        "GitHub 仓库 owner/name（用于 pish update，留空则禁用）",
        &update_default,
    );
    let update_repo = if update_repo.trim().is_empty() {
        None
    } else {
        crate::config::validate_repo(&update_repo)?;
        Some(update_repo.trim().to_string())
    };

    let mut config = existing.unwrap_or_else(Config::default);
    config.api_base = api_base.trim().to_string();
    config.api_key = api_key.trim().to_string();
    config.model = model.trim().to_string();
    config.context_window = context_window;
    config.workspace = workspace;
    config.telegram = telegram;
    config.update_repo = update_repo;
    config.reasoning_effort = (!reasoning_effort.is_auto()).then_some(reasoning_effort);
    config.save(paths)?;

    println!("配置已写入: {}", paths.config.display());
    println!(
        "人格文件: {}（可直接编辑）",
        paths.home.join("SOUL.md").display()
    );
    if ensure_default_skill(paths)? {
        println!(
            "已生成默认技能: {}",
            paths.skills.join("pish-guide").join("SKILL.md").display()
        );
    }
    if config.telegram.enabled() {
        println!("Telegram 已启用；启动 daemon 后会开始 long-poll。");
        if config.telegram.allowed_user_id.is_none() {
            println!(
                "Telegram 用户 ID 未设置；启动后在私聊里发送 /id 获取，再填到配置文件或重新运行 pish setup。"
            );
        }
    }
    let was_running = crate::service::is_running(paths, rt);
    match crate::service::install(paths).and_then(|()| {
        if was_running {
            crate::service::restart(paths, rt)
        } else {
            crate::service::start(paths, rt)
        }
    }) {
        Ok(()) => println!(
            "系统服务已安装并{}。",
            if was_running { "重启" } else { "启动" }
        ),
        Err(err) => {
            eprintln!("系统服务安装失败: {err:#}");
            println!("仍可手动运行 `pish daemon`。");
        }
    }
    Ok(())
}

fn status(paths: &PishPaths, rt: &Runtime) -> Result<()> {
    let service = crate::service::status(paths);
    match rt.block_on(IpcClient::connect(paths)) {
        Ok(mut client) => {
            let mut info = rt.block_on(client.call("runtime.describe", json!({})))?;
            info["service"] = serde_json::to_value(&service)?;
            println!("{}", serde_json::to_string_pretty(&info)?);
            Ok(())
        }
        Err(_) => {
            println!("pish daemon 未运行。");
            println!("{}", serde_json::to_string_pretty(&service)?);
            Ok(())
        }
    }
}

fn start(paths: &PishPaths, rt: &Runtime) -> Result<()> {
    let was_running = crate::service::is_running(paths, rt);
    crate::service::start(paths, rt)?;
    if was_running {
        println!("pish daemon 已在运行。");
    } else {
        println!("pish daemon 已启动。");
    }
    Ok(())
}

fn stop(paths: &PishPaths, rt: &Runtime) -> Result<()> {
    crate::service::stop(paths, rt)?;
    println!("已停止 pish daemon。");
    Ok(())
}

fn restart(paths: &PishPaths, rt: &Runtime) -> Result<()> {
    crate::service::restart(paths, rt)?;
    println!("pish daemon 已重启。");
    Ok(())
}

fn update(paths: &PishPaths, rt: &Runtime, check_only: bool, force: bool) -> Result<()> {
    let config = Config::load(paths)?;
    let repo = config.update_repo.as_deref().context(
        "未配置 update_repo；运行 `pish setup` 或 `pish config set update_repo owner/name`",
    )?;

    if check_only {
        let (latest, url) = crate::update::check(repo)?;
        println!(
            "当前版本 {}，最新 stable {}",
            env!("CARGO_PKG_VERSION"),
            latest
        );
        if let Some(url) = url {
            println!("{url}");
        }
        return Ok(());
    }

    let was_running = crate::service::is_running(paths, rt);
    if was_running && !force {
        let busy = busy_sessions(paths, rt);
        if !busy.is_empty() {
            bail!(
                "有 {} 个会话正在运行：{}；使用 `pish update --force` 强制中断",
                busy.len(),
                busy.join(", ")
            );
        }
    }
    if was_running {
        crate::service::stop(paths, rt).context("停止 daemon 以便替换二进制失败")?;
    }

    match crate::update::install(repo, force) {
        Ok(updated) => {
            if let Some(version) = updated {
                crate::update::record_installed(paths, &version).ok();
                println!("已更新到 {version}。");
            } else {
                println!("已是最新版本（{}）。", env!("CARGO_PKG_VERSION"));
            }
            if was_running {
                crate::service::start(paths, rt)?;
                println!("daemon 已启动。");
            } else {
                println!("daemon 未运行，未自动启动。");
            }
            Ok(())
        }
        Err(err) => {
            if was_running {
                let _ = crate::service::start(paths, rt);
            }
            Err(err)
        }
    }
}

fn busy_sessions(paths: &PishPaths, rt: &Runtime) -> Vec<String> {
    rt.block_on(async {
        let Ok(mut client) = IpcClient::connect(paths).await else {
            return Vec::new();
        };
        let Ok(info) = client.call("runtime.busy", json!({})).await else {
            return Vec::new();
        };
        info["sessions"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default()
    })
}

fn logs(paths: &PishPaths, follow: bool) -> Result<()> {
    let Some(path) = latest_log(paths)? else {
        if !follow {
            println!("暂无日志。");
            return Ok(());
        }
        println!("等待日志...");
        return follow_log(paths, None);
    };
    print_log_tail(&path)?;
    println!("(日志: {})", path.display());
    if follow {
        println!("(跟随中，Ctrl-C 退出)");
        follow_log(paths, Some(path))?;
    }
    Ok(())
}

fn print_log_tail(path: &Path) -> Result<()> {
    let content = std::fs::read_to_string(path)?;
    let lines: Vec<&str> = content.lines().collect();
    let start = lines.len().saturating_sub(100);
    for line in &lines[start..] {
        println!("{line}");
    }
    Ok(())
}

fn follow_log(paths: &PishPaths, mut current: Option<PathBuf>) -> Result<()> {
    let mut offset = current
        .as_ref()
        .and_then(|path| std::fs::metadata(path).ok())
        .map(|meta| meta.len())
        .unwrap_or(0);
    loop {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let Some(latest) = latest_log(paths)? else {
            continue;
        };
        if current.as_ref() != Some(&latest) {
            current = Some(latest);
            offset = 0;
        }
        let path = current.as_ref().context("日志路径缺失")?;
        let mut file = std::fs::File::open(path)?;
        let len = file.metadata()?.len();
        if len < offset {
            offset = 0;
        }
        if len == offset {
            continue;
        }
        file.seek(SeekFrom::Start(offset))?;
        let mut chunk = String::new();
        file.read_to_string(&mut chunk)?;
        if !chunk.is_empty() {
            print!("{chunk}");
            io::stdout().flush().ok();
            offset += chunk.len() as u64;
        }
    }
}

fn latest_log(paths: &PishPaths) -> Result<Option<PathBuf>> {
    let mut latest: Option<(std::time::SystemTime, PathBuf)> = None;
    let entries = match std::fs::read_dir(&paths.logs) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|v| v.to_str()) != Some("log") {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        if latest.as_ref().is_none_or(|(time, _)| modified > *time) {
            latest = Some((modified, path));
        }
    }
    Ok(latest.map(|(_, path)| path))
}

fn config_cmd(paths: &PishPaths, cmd: ConfigCmd) -> Result<()> {
    match cmd {
        ConfigCmd::Get { key } => {
            let config = Config::load(paths)?;
            match config.get(&key) {
                Some(value) => println!("{value}"),
                None => bail!("未知配置项 {key}"),
            }
        }
        ConfigCmd::Set { key, value } => {
            let mut config = Config::load_raw(paths)?;
            config.set(&key, &value)?;
            config.save(paths)?;
            println!("已更新 {key}");
        }
    }
    Ok(())
}

fn sessions_cmd(paths: &PishPaths, rt: &Runtime, cmd: SessionsCmd) -> Result<()> {
    let mut client = rt
        .block_on(IpcClient::connect(paths))
        .context("pish daemon 未运行")?;
    match cmd {
        SessionsCmd::List { all } => {
            let result = rt.block_on(client.call("session.list", json!({"all": all})))?;
            for line in format_sessions(&result)? {
                println!("{line}");
            }
        }
        SessionsCmd::Show { id, limit } => {
            for line in rt.block_on(history_lines(&mut client, &id, limit, None))? {
                println!("{line}");
            }
        }
        SessionsCmd::Rm { id } => {
            rt.block_on(client.call("session.delete", json!({"session_id": id})))?;
            println!("已删除会话 {id}");
        }
    }
    Ok(())
}

fn cron_command(paths: &PishPaths, rt: &Runtime, cmd: CronCmd) -> Result<()> {
    match cmd {
        CronCmd::Add {
            name,
            schedule,
            prompt,
            deliver,
        } => create_cron(
            paths,
            CreateArgs {
                schedule,
                prompt: Some(prompt),
                name,
                deliver,
                ..CreateArgs::default()
            },
        ),
        CronCmd::Create(args) => create_cron(paths, args),
        CronCmd::List { all } => {
            let (jobs, _) = cron_jobs(paths)?;
            println!("{}", crate::cron::jobs::summary(&jobs, all)?);
            Ok(())
        }
        CronCmd::Show { job } => {
            let (jobs, _) = cron_jobs(paths)?;
            let record = jobs.resolve(&job)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&crate::cron::jobs::public_job(&record))?
            );
            Ok(())
        }
        CronCmd::Edit(args) => {
            let (jobs, config) = cron_jobs(paths)?;
            let patch = patch_from_edit(&args)?;
            let updated =
                crate::cron::jobs::update_job(&jobs, config.telegram.enabled(), &args.job, patch)?;
            println!(
                "已更新 cron 任务 {}（{}），下次运行: {}",
                updated.id,
                updated.name,
                updated.next_run_at.as_deref().unwrap_or("-")
            );
            Ok(())
        }
        CronCmd::Pause { job, reason } => {
            let (jobs, _) = cron_jobs(paths)?;
            let paused = crate::cron::jobs::pause_job(&jobs, &job, reason)?;
            println!("已暂停 cron 任务 {}（{}）", paused.id, paused.name);
            Ok(())
        }
        CronCmd::Resume { job, at, run_now } => {
            let (jobs, _) = cron_jobs(paths)?;
            let resumed = if at.is_some() || run_now {
                let run_at = if run_now { Some("now".to_string()) } else { at };
                crate::cron::jobs::update_job(
                    &jobs,
                    false,
                    &job,
                    crate::cron::jobs::JobPatch {
                        run_at,
                        ..crate::cron::jobs::JobPatch::default()
                    },
                )?
            } else {
                crate::cron::jobs::resume_job(&jobs, &job)?
            };
            println!(
                "已恢复 cron 任务 {}（{}），下次运行: {}",
                resumed.id,
                resumed.name,
                resumed.next_run_at.as_deref().unwrap_or("-")
            );
            Ok(())
        }
        CronCmd::Remove { job } => {
            let (jobs, _) = cron_jobs(paths)?;
            let removed = jobs.resolve(&job)?;
            if let Ok(mut client) = rt.block_on(IpcClient::connect(paths)) {
                let _ =
                    rt.block_on(client.call("cron.cancel", json!({"job_id": removed.id.clone()})));
                // Give an in-flight run up to 5s to record `cancelled` first.
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while std::time::Instant::now() < deadline {
                    let running = rt
                        .block_on(client.call("cron.status", json!({})))
                        .ok()
                        .and_then(|status| {
                            status
                                .get("running_jobs")
                                .and_then(Value::as_array)
                                .map(|rows| {
                                    rows.iter()
                                        .any(|id| id.as_str() == Some(removed.id.as_str()))
                                })
                        })
                        .unwrap_or(false);
                    if !running {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            }
            let removed = crate::cron::jobs::remove_job(&jobs, &removed.id)?;
            if let Ok(store) = rt.block_on(crate::cron::store::CronStore::open(paths)) {
                let _ = rt.block_on(store.delete_notepad(&removed.id));
            }
            println!("已删除 cron 任务 {}（{}）", removed.id, removed.name);
            Ok(())
        }
        CronCmd::Run { job, prompt } => {
            let (jobs, _) = cron_jobs(paths)?;
            let record = jobs.resolve(&job)?;
            let result = daemon_call(
                paths,
                rt,
                "cron.trigger",
                json!({"job_id": record.id, "prompt": prompt, "source": "cli"}),
            )?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(())
        }
        CronCmd::Cancel { job, reason } => {
            let (jobs, _) = cron_jobs(paths)?;
            let record = jobs.resolve(&job)?;
            let result = daemon_call(paths, rt, "cron.cancel", json!({"job_id": record.id}))?;
            let ok = result.get("ok").and_then(Value::as_bool).unwrap_or(false);
            let note = reason
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(|value| format!("（{value}）"))
                .unwrap_or_default();
            if ok {
                println!("已请求取消 cron 任务 {}{note}", record.id);
            } else {
                println!("该任务当前没有运行中的实例: {}{note}", record.id);
            }
            Ok(())
        }
        CronCmd::Status => {
            let status = daemon_call(paths, rt, "cron.status", json!({}))?;
            println!("{}", serde_json::to_string_pretty(&status)?);
            Ok(())
        }
        CronCmd::Runs { job, limit } => {
            let limit = limit.clamp(1, 500);
            let job_id = match job {
                Some(job) => Some(cron_jobs(paths)?.0.resolve(&job)?.id),
                None => None,
            };
            let store = rt.block_on(crate::cron::store::CronStore::open(paths))?;
            let rows = rt.block_on(store.list_executions(job_id.as_deref(), limit))?;
            if rows.is_empty() {
                println!("没有运行记录。");
            } else {
                for row in rows {
                    println!("{}", crate::cron::store::describe_execution(&row));
                }
            }
            Ok(())
        }
        CronCmd::Incidents { state, action, id } => {
            let store = rt.block_on(crate::cron::store::CronStore::open(paths))?;
            match action.as_deref() {
                Some("ack") => {
                    let Some(id) = id else {
                        bail!("--action ack 需要 --id");
                    };
                    let ok = rt.block_on(store.ack_incident(&id))?;
                    println!(
                        "{}",
                        if ok {
                            "已关闭该 incident"
                        } else {
                            "未找到该 incident"
                        }
                    );
                }
                Some(other) => bail!("未知 --action {other}（可用: ack）"),
                None => {
                    if let Some(state) = state.as_deref()
                        && !crate::cron::store::INCIDENT_STATES.contains(&state)
                    {
                        bail!(
                            "未知 incident 状态 {state}（可用: {}）",
                            crate::cron::store::INCIDENT_STATES.join(", ")
                        );
                    }
                    let rows = rt.block_on(store.list_incidents(state.as_deref()))?;
                    if rows.is_empty() {
                        println!("没有 incident。");
                    } else {
                        for row in rows {
                            println!(
                                "{} {} job={} state={} occurrences={} last={}\n  {}",
                                row.id,
                                row.failure_type,
                                row.job_id,
                                row.state,
                                row.occurrences,
                                row.last_at,
                                row.detail.lines().next().unwrap_or("")
                            );
                        }
                    }
                }
            }
            Ok(())
        }
        CronCmd::Notepad {
            job,
            action,
            key,
            value,
        } => {
            let (jobs, _) = cron_jobs(paths)?;
            let record = jobs.resolve(&job)?;
            let store = rt.block_on(crate::cron::store::CronStore::open(paths))?;
            match action.as_deref().unwrap_or("list") {
                "list" => {
                    let rows = rt.block_on(store.notepad_list(&record.id))?;
                    if rows.is_empty() {
                        println!("notepad 为空。");
                    } else {
                        for (key, value) in rows {
                            println!("{key}: {value}");
                        }
                    }
                }
                "get" => {
                    let Some(key) = key else {
                        bail!("--action get 需要 --key");
                    };
                    match rt.block_on(store.notepad_get(&record.id, &key))? {
                        Some(value) => println!("{value}"),
                        None => println!("(没有 {key})"),
                    }
                }
                "set" => {
                    let (Some(key), Some(value)) = (key, value) else {
                        bail!("--action set 需要 --key 与 --value");
                    };
                    rt.block_on(store.notepad_set(&record.id, &key, &value))?;
                    println!("已写入 notepad {key}");
                }
                "delete" => {
                    let Some(key) = key else {
                        bail!("--action delete 需要 --key");
                    };
                    let deleted = rt.block_on(store.notepad_delete(&record.id, &key))?;
                    println!(
                        "{}",
                        if deleted {
                            "已删除"
                        } else {
                            "未找到该 key"
                        }
                    );
                }
                other => bail!("未知 --action {other}（可用: list/get/set/delete）"),
            }
            Ok(())
        }
        CronCmd::Doctor => {
            let (jobs, config) = cron_jobs(paths)?;
            let all = jobs.all()?;
            let issues = crate::cron::scheduler::doctor_report(
                &all,
                &config.cron,
                config.telegram.enabled(),
                jobs.scripts_dir(),
            );
            if issues.is_empty() {
                println!("没有发现问题（{} 个任务）。", all.len());
            } else {
                for issue in issues {
                    println!("- {issue}");
                }
            }
            Ok(())
        }
        CronCmd::Tick => {
            let result = daemon_call(paths, rt, "cron.tick", json!({}))?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(())
        }
    }
}

fn cron_jobs(paths: &PishPaths) -> Result<(crate::cron::jobs::Jobs, Config)> {
    let config = Config::load(paths)?;
    let zone = crate::cron::schedule::JobZone::from_config(config.cron.timezone.as_deref())?;
    Ok((crate::cron::jobs::Jobs::new(paths, zone), config))
}

fn create_cron(paths: &PishPaths, args: CreateArgs) -> Result<()> {
    let (jobs, config) = cron_jobs(paths)?;
    let enabled_toolsets = parse_toolsets(args.enabled_toolsets.as_deref())?;
    let new = crate::cron::jobs::NewJob {
        name: args.name,
        schedule: args.schedule,
        prompt: args.prompt,
        skills: clean_list(args.skills),
        deliver: args.deliver,
        failure_deliver: args.failure_deliver,
        repeat: args.repeat,
        catch_up: parse_switch(args.catch_up.as_deref(), "--catch-up")?,
        wrap_response: parse_switch(args.wrap_response.as_deref(), "--wrap-response")?,
        script: args.script,
        no_agent: args.no_agent,
        monitor: args.monitor,
        context_from: clean_list(args.context_from),
        continuity: args.continuity,
        enabled_toolsets,
        workdir: args.workdir,
        timezone: args.timezone,
        grace_minutes: args.grace_minutes,
        paused: args.paused,
        paused_reason: args.paused_reason,
        interpreter: None,
    };
    let job = crate::cron::jobs::create_job(&jobs, config.telegram.enabled(), new)?;
    println!(
        "已创建 cron 任务 {}（{}），下次运行: {}，投递: {}",
        job.id,
        job.name,
        job.next_run_at.as_deref().unwrap_or("-"),
        job.deliver_target()
    );
    Ok(())
}

fn patch_from_edit(args: &EditArgs) -> Result<crate::cron::jobs::JobPatch> {
    let wrap_response = match args.wrap_response.as_deref() {
        Some(value) => match value.trim().to_ascii_lowercase().as_str() {
            "inherit" | "default" => Some(None),
            "on" | "true" | "yes" => Some(Some(true)),
            "off" | "false" | "no" => Some(Some(false)),
            other => bail!("--wrap-response 只能是 on/off/inherit: {other}"),
        },
        None => None,
    };
    Ok(crate::cron::jobs::JobPatch {
        name: args.name.clone(),
        prompt: args.prompt.clone(),
        schedule: args.schedule.clone(),
        skills: (!args.skills.is_empty()).then(|| clean_list(args.skills.clone())),
        deliver: args.deliver.clone(),
        failure_deliver: args.failure_deliver.clone(),
        repeat: args.repeat,
        catch_up: parse_switch(args.catch_up.as_deref(), "--catch-up")?,
        wrap_response,
        script: args.script.clone(),
        no_agent: args.no_agent,
        monitor: args.monitor.clone(),
        context_from: (!args.context_from.is_empty())
            .then(|| clean_list(args.context_from.clone())),
        continuity: args.continuity,
        enabled_toolsets: parse_toolsets(args.enabled_toolsets.as_deref())?,
        clear_enabled_toolsets: args.clear_enabled_toolsets,
        workdir: args.workdir.clone(),
        timezone: args.timezone.clone(),
        grace_minutes: args.grace_minutes,
        paused: args.paused,
        paused_reason: args.paused_reason.clone(),
        run_at: None,
    })
}

fn clean_list(values: Vec<String>) -> Vec<String> {
    values
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect()
}

fn parse_toolsets(value: Option<&str>) -> Result<Option<Vec<String>>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let names: Vec<String> = value
        .split(',')
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .collect();
    let resolved = crate::tools::toolsets::resolve(&names).map_err(anyhow::Error::msg)?;
    Ok(Some(resolved))
}

fn parse_switch(value: Option<&str>, flag: &str) -> Result<Option<bool>> {
    let Some(value) = value else {
        return Ok(None);
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => Ok(Some(true)),
        "off" | "false" | "no" | "0" => Ok(Some(false)),
        other => bail!("{flag} 只能是 on/off: {other}"),
    }
}

fn daemon_call(paths: &PishPaths, rt: &Runtime, method: &str, params: Value) -> Result<Value> {
    let mut client = rt
        .block_on(IpcClient::connect(paths))
        .context("daemon 未运行，无法执行该操作")?;
    rt.block_on(client.call(method, params))
}

async fn headless(
    paths: &PishPaths,
    prompt: &str,
    continue_session: bool,
    session: Option<&str>,
    model: Option<&str>,
) -> Result<()> {
    let mut client = IpcClient::connect(paths)
        .await
        .context("pish daemon 未运行，请先运行 `pish daemon`")?;
    let init = init_session(&mut client, continue_session, session, model, "ephemeral").await?;
    let session_id = init.id;
    let baseline_seq = init.last_seq;
    match submit_and_stream(&mut client, &session_id, prompt).await {
        Ok(()) => Ok(()),
        Err(err) => {
            eprintln!("错误: {err:#}");
            match IpcClient::connect(paths).await {
                Ok(mut fresh) => {
                    let mut recovered = false;
                    if let Ok(page) = fetch_messages(&mut fresh, &session_id, 100, None).await {
                        for message in &page.messages {
                            let seq = message.get("seq").and_then(Value::as_i64).unwrap_or(0);
                            if seq <= baseline_seq
                                || message.get("role").and_then(Value::as_str) != Some("assistant")
                            {
                                continue;
                            }
                            if let Some(content) = message.get("content").and_then(Value::as_str)
                                && !content.trim().is_empty()
                            {
                                println!("{content}");
                                recovered = true;
                            }
                        }
                    }
                    if !recovered {
                        eprintln!(
                            "已重连，但还没有看到新的助手消息；可运行 `pish sessions show {session_id}` 查看。"
                        );
                    }
                }
                Err(reconnect) => eprintln!("重连失败: {reconnect:#}"),
            }
            Err(err)
        }
    }
}

trait LineSink {
    fn line(&mut self, text: &str);
}

enum Printer {
    External(Box<dyn rustyline::ExternalPrinter>),
    Stdout,
}

impl Printer {
    fn line(&mut self, text: &str) {
        match self {
            // `ExternalPrinter::print` does not add a trailing newline.
            Self::External(printer) => {
                let _ = printer.print(format!("{text}\n"));
            }
            Self::Stdout => println!("{text}"),
        }
    }
}

impl LineSink for Printer {
    fn line(&mut self, text: &str) {
        Printer::line(self, text);
    }
}

enum InputEvent {
    Line(String),
    Eof,
}

fn input_thread(
    mut editor: rustyline::DefaultEditor,
    history_path: PathBuf,
    tx: tokio::sync::mpsc::UnboundedSender<InputEvent>,
) {
    loop {
        match editor.readline("pish> ") {
            Ok(line) => {
                let line = line.trim().to_string();
                if line.is_empty() {
                    continue;
                }
                let _ = editor.add_history_entry(line.as_str());
                // Persist every line: /quit must not lose the history.
                let _ = editor.save_history(&history_path);
                if tx.send(InputEvent::Line(line)).is_err() {
                    break;
                }
            }
            Err(rustyline::error::ReadlineError::Interrupted) => continue,
            Err(rustyline::error::ReadlineError::Eof) => {
                let _ = editor.save_history(&history_path);
                let _ = tx.send(InputEvent::Eof);
                break;
            }
            Err(_) => {
                let _ = editor.save_history(&history_path);
                let _ = tx.send(InputEvent::Eof);
                break;
            }
        }
    }
}

#[derive(Clone, Debug)]
struct PendingPrompt {
    id: String,
    question: String,
    choices: Vec<String>,
    multi_select: bool,
    index: usize,
    total: usize,
    /// The user picked "Other" (or the question is open-ended): the next line
    /// is the answer verbatim.
    awaiting_text: bool,
}

struct CliDriver {
    session_id: String,
    active_turn: Option<String>,
    active_compaction: Option<String>,
    /// One compaction warning per turn; the compression gate reports every
    /// round, the user needs to read it once.
    compaction_warned: bool,
    submissions: std::collections::HashSet<String>,
    pending_clarify: Option<PendingPrompt>,
    line: String,
    at_line_start: bool,
}

impl CliDriver {
    fn new(session_id: String) -> Self {
        Self {
            session_id,
            active_turn: None,
            active_compaction: None,
            compaction_warned: false,
            submissions: std::collections::HashSet::new(),
            pending_clarify: None,
            line: String::new(),
            at_line_start: true,
        }
    }

    fn flush_line(&mut self, out: &mut dyn LineSink) {
        if self.line.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.line);
        out.line(&text);
        self.at_line_start = true;
    }

    fn on_submit_response(&mut self, response: &Value, out: &mut dyn LineSink) {
        if !response
            .get("accepted")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            let message = response
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("daemon 未接受请求");
            out.line(&format!("错误: {message}"));
            return;
        }
        let paused = response
            .get("paused")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let queued = response
            .get("queued")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let attached = response
            .get("attached")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let already_attached = response
            .get("already_attached")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let started = response
            .get("started")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let admission_id = response
            .get("admission_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if paused {
            out.line("上一回合结果未知；该消息已排队，/discard 后继续。");
        }
        if queued {
            let position = response
                .get("position")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            out.line(&format!("已排队（第 {position} 位）"));
        }
        if already_attached {
            out.line("该提交已有前台接收者，本次不重复接收。");
        } else if !attached {
            if started {
                out.line("该提交已在运行；用 /history 查看当前结果（不重复流式输出）。");
            } else if queued && !paused {
                out.line("未能附加事件，可用 /history 查看结果");
            }
        }
        if attached && !admission_id.is_empty() {
            self.submissions.insert(admission_id);
        }
    }

    fn on_stop_response(&mut self, response: &Value, out: &mut dyn LineSink) {
        let killed = response
            .get("background_killed")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let interrupt = &response["interrupt"];
        let status = interrupt
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let message = match status {
            "interrupted" => format!(
                "已中断回合 {}",
                interrupt
                    .get("turn_id")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
            ),
            "stale" => format!(
                "该回合已结束（当前是 {}）",
                interrupt
                    .get("current_turn_id")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
            ),
            "not_running" => "没有正在运行的回合".to_string(),
            "review_cancelled" => format!(
                "已取消后台自审 {}",
                interrupt
                    .get("review_id")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
            ),
            "starting" => "回合正在启动，请稍后再试".to_string(),
            other => format!("中断状态: {other}"),
        };
        out.line(&message);
        if killed > 0 {
            out.line(&format!("已停止 {killed} 个后台进程"));
        }
        match status {
            "interrupted" | "not_running" | "review_cancelled" => {
                self.active_turn = None;
                self.active_compaction = None;
            }
            "stale" => {
                self.active_turn = interrupt
                    .get("current_turn_id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
            }
            _ => {}
        }
    }

    fn stop_target(&self) -> Option<String> {
        self.active_turn
            .clone()
            .or_else(|| self.active_compaction.clone())
    }

    fn on_event(&mut self, event: &str, data: &Value, out: &mut dyn LineSink) {
        if data.get("session_id").and_then(Value::as_str) != Some(self.session_id.as_str()) {
            return;
        }
        match event {
            "turn.started" => {
                if !self.line.is_empty() {
                    self.flush_line(out);
                }
                // A new turn cannot inherit the previous question; the settle
                // event normally cleared it already (lagged streams can lose it).
                self.pending_clarify = None;
                self.compaction_warned = false;
                let turn_id = data
                    .get("turn_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if !turn_id.is_empty() {
                    self.active_turn = Some(turn_id);
                }
                if let Some(admission_id) = data.get("admission_id").and_then(Value::as_str) {
                    self.submissions.remove(admission_id);
                }
            }
            "text.delta" => {
                if let Some(text) = data.get("text").and_then(Value::as_str) {
                    self.line.push_str(text);
                    while let Some(position) = self.line.find('\n') {
                        let line = self.line[..position].to_string();
                        self.line.drain(..=position);
                        out.line(&line);
                        self.at_line_start = true;
                    }
                    if !self.line.is_empty() {
                        self.at_line_start = false;
                    }
                }
            }
            "clarify.requested" => {
                self.flush_line(out);
                let id = data
                    .get("clarify_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if id.is_empty() {
                    return;
                }
                let question = data
                    .get("question")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let choices = data
                    .get("choices")
                    .and_then(Value::as_array)
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(Value::as_str)
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let multi_select = data
                    .get("multi_select")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let index = data.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let total = data.get("total").and_then(Value::as_u64).unwrap_or(1) as usize;
                let pending = PendingPrompt {
                    id,
                    question,
                    choices,
                    multi_select,
                    index,
                    total,
                    awaiting_text: data
                        .get("awaiting_text")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                };
                render_clarify_prompt(&pending, out);
                self.pending_clarify = Some(pending);
            }
            "clarify.settled" => {
                self.flush_line(out);
                let id = data
                    .get("clarify_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if self
                    .pending_clarify
                    .as_ref()
                    .is_some_and(|pending| pending.id == id)
                {
                    self.pending_clarify = None;
                }
                let reason = data.get("reason").and_then(Value::as_str).unwrap_or("");
                if let Some(detail) = data.get("detail").and_then(Value::as_str) {
                    out.line(&format!("✅ 已回答：{detail}"));
                } else {
                    let status = match reason {
                        "skipped" => "已跳过",
                        "timed_out" => "提问已超时",
                        "cancelled" => "提问已取消",
                        "unavailable" => "没有人能回答这个提问",
                        other => other,
                    };
                    out.line(status);
                }
            }
            "tool.completed" => {
                self.flush_line(out);
                let name = data.get("name").and_then(Value::as_str).unwrap_or("tool");
                let status = data.get("status").and_then(Value::as_str).unwrap_or("?");
                let duration = data.get("duration_ms").and_then(Value::as_u64).unwrap_or(0);
                out.line(&format!("[tool] {name} {status} {duration}ms"));
            }
            "retrying" => {
                let reason = data.get("reason").and_then(Value::as_str).unwrap_or("?");
                let attempt = data.get("attempt").and_then(Value::as_u64).unwrap_or(0);
                let max = data
                    .get("max_attempts")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let delay = data.get("delay_ms").and_then(Value::as_u64).unwrap_or(0);
                out.line(&format!("[retry] {reason} {attempt}/{max} +{delay}ms"));
            }
            "compaction" => {
                self.flush_line(out);
                let status = data.get("status").and_then(Value::as_str).unwrap_or("?");
                let phase = data.get("phase").and_then(Value::as_str).unwrap_or("?");
                let before = data
                    .get("before_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let after = data
                    .get("after_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let attempt = data.get("attempt").and_then(Value::as_u64).unwrap_or(0);
                let error = data.get("error").and_then(Value::as_str);
                let (line, warn) = compaction_text(status, phase, before, after, attempt, error);
                if !warn || !self.compaction_warned {
                    out.line(&line);
                    if warn {
                        self.compaction_warned = true;
                    }
                }
                let terminal = matches!(
                    status,
                    "completed"
                        | "failed"
                        | "cancelled"
                        | "timeout"
                        | "noop"
                        | "limit"
                        | "floor"
                        | "cooldown"
                        | "blocked"
                );
                let turn_id = data.get("turn_id").and_then(Value::as_str).unwrap_or("");
                if terminal
                    && self
                        .active_compaction
                        .as_deref()
                        .is_some_and(|active| active == turn_id)
                {
                    self.active_compaction = None;
                    if self.active_turn.as_deref() == Some(turn_id) {
                        self.active_turn = None;
                    }
                }
            }
            "turn.completed" => {
                self.flush_line(out);
                let turn_id = data.get("turn_id").and_then(Value::as_str).unwrap_or("");
                if self.active_turn.as_deref() == Some(turn_id) {
                    self.active_turn = None;
                }
            }
            "turn.interrupted" => {
                self.flush_line(out);
                let reason = data.get("reason").and_then(Value::as_str).unwrap_or("?");
                out.line(&format!("[已中断] {reason}"));
                let turn_id = data.get("turn_id").and_then(Value::as_str).unwrap_or("");
                if self.active_turn.as_deref() == Some(turn_id) {
                    self.active_turn = None;
                }
            }
            "turn.failed" => {
                self.flush_line(out);
                let error = data
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("未知错误");
                out.line(&format!("[失败] {error}"));
                let turn_id = data.get("turn_id").and_then(Value::as_str).unwrap_or("");
                if self.active_turn.as_deref() == Some(turn_id) {
                    self.active_turn = None;
                }
            }
            "stream.lagged" => {
                let missed = data.get("missed").and_then(Value::as_u64).unwrap_or(0);
                out.line(&format!(
                    "[warn] 事件流落后，缺失 {missed} 条增量；最终结果以消息历史为准"
                ));
            }
            _ => {}
        }
    }
}

async fn submit_prompt(
    client: &mut IpcClient,
    driver: &mut CliDriver,
    text: &str,
    out: &mut dyn LineSink,
) -> Result<()> {
    let response = client
        .call(
            "prompt.submit",
            json!({
                "session_id": driver.session_id,
                "text": text,
                "origin": "cli",
                "submission_id": uuid::Uuid::new_v4().to_string(),
                "interactive": true,
            }),
        )
        .await?;
    driver.on_submit_response(&response, out);
    Ok(())
}

async fn stop_current(
    client: &mut IpcClient,
    driver: &mut CliDriver,
    out: &mut dyn LineSink,
) -> Result<()> {
    let response = client
        .call(
            "session.interrupt",
            json!({
                "session_id": driver.session_id,
                "turn_id": driver.stop_target(),
            }),
        )
        .await?;
    driver.on_stop_response(&response, out);
    Ok(())
}

async fn handle_input_line(
    client: &mut IpcClient,
    paths: &PishPaths,
    driver: &mut CliDriver,
    line: &str,
    out: &mut dyn LineSink,
) -> Result<bool> {
    if line.starts_with('/') {
        return handle_command_async(client, paths, driver, line, out).await;
    }
    if let Some(pending) = driver.pending_clarify.clone() {
        match crate::clarify_text::parse_text_answer(
            &pending.choices,
            pending.multi_select,
            pending.awaiting_text,
            line,
        ) {
            crate::clarify_text::TextAnswer::Answer(values) => {
                if respond_clarify(client, &driver.session_id, &pending.id, values, out).await {
                    driver.pending_clarify = None;
                } else {
                    // The question ended under us; the line is a new message,
                    // never silently dropped.
                    out.line(&format!(
                        "提问「{}」已结束；这条消息将作为新消息排队。",
                        pending.question
                    ));
                    driver.pending_clarify = None;
                }
                return Ok(false);
            }
            crate::clarify_text::TextAnswer::InvalidSelection => {
                out.line("没有这个选项；请回复序号或选项原文，或输入 skip 跳过。");
                render_clarify_prompt(&pending, out);
                return Ok(false);
            }
            crate::clarify_text::TextAnswer::Prose => {
                // Unrelated prose cannot answer a choice card. Cancel the
                // question (the model sees `cancelled`) and let the line become
                // the next prompt, so no input disappears.
                out.line(&format!(
                    "已取消提问「{}」；这条消息将作为新消息排队。",
                    pending.question
                ));
                cancel_clarify(client, &driver.session_id, &pending.id).await;
                driver.pending_clarify = None;
            }
        }
    }
    submit_prompt(client, driver, line, out).await?;
    Ok(false)
}

fn render_clarify_prompt(pending: &PendingPrompt, out: &mut dyn LineSink) {
    let hint = if pending.multi_select {
        "回复序号，多个用逗号分隔（例如 1,3）；输入 skip 跳过。"
    } else {
        "回复序号或选项原文；输入 skip 跳过。"
    };
    for line in crate::clarify_text::render_question(
        &pending.question,
        &pending.choices,
        pending.index,
        pending.total,
        hint,
    )
    .lines()
    {
        out.line(line);
    }
    out.line("其他内容会取消提问并按新消息排队。");
}

/// Reconnect: the question lives in the daemon session, not in the event
/// stream, so a socket drop does not strand a blocked turn.
async fn restore_pending_clarify(
    client: &mut IpcClient,
    driver: &mut CliDriver,
    out: &mut dyn LineSink,
) -> Result<bool> {
    let response = client
        .call(
            "session.pending_clarify",
            json!({"session_id": driver.session_id}),
        )
        .await?;
    let Some(pending) = response.get("pending").filter(|value| !value.is_null()) else {
        // The question ended while this client was away; keep no stale state.
        driver.pending_clarify = None;
        return Ok(false);
    };
    let text = |key: &str| {
        pending
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let id = text("id");
    if id.is_empty() {
        return Ok(false);
    }
    let prompt = PendingPrompt {
        id,
        question: text("question"),
        choices: pending
            .get("choices")
            .and_then(Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        multi_select: pending
            .get("multi_select")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        index: pending.get("index").and_then(Value::as_u64).unwrap_or(0) as usize,
        total: pending.get("total").and_then(Value::as_u64).unwrap_or(1) as usize,
        awaiting_text: pending
            .get("awaiting_text")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };
    render_clarify_prompt(&prompt, out);
    driver.pending_clarify = Some(prompt);
    Ok(true)
}

/// Reconnect to a live turn's event stream. Without this the CLI shows the
/// recap but no output from the turn it is still attached to.
async fn attach_current_turn(
    client: &mut IpcClient,
    driver: &mut CliDriver,
    _out: &mut dyn LineSink,
) -> Result<()> {
    let response = client
        .call(
            "session.attach_turn",
            json!({"session_id": driver.session_id, "interactive": true}),
        )
        .await?;
    if let Some(turn_id) = response.get("turn_id").and_then(Value::as_str) {
        driver.active_turn = Some(turn_id.to_string());
    }
    Ok(())
}

/// Drop the current session's waiting question before switching away. The
/// turn would otherwise block until its clarify timeout, holding the queue.
async fn abandon_clarify(client: &mut IpcClient, driver: &mut CliDriver) {
    let Some(pending) = driver.pending_clarify.take() else {
        return;
    };
    cancel_clarify(client, &driver.session_id, &pending.id).await;
}

/// End the question without an answer; the waiter resumes as `cancelled`
/// rather than reporting a skip the user never chose.
async fn cancel_clarify(client: &mut IpcClient, session_id: &str, clarify_id: &str) {
    if let Err(err) = client
        .call(
            "session.clarify_respond",
            json!({
                "session_id": session_id,
                "clarify_id": clarify_id,
                "cancel": true,
            }),
        )
        .await
    {
        log::debug!("取消提问失败: {err:#}");
    }
}

/// False when the question had already ended (timeout, another surface, a
/// daemon restart); the caller then routes the line as a new message.
async fn respond_clarify(
    client: &mut IpcClient,
    session_id: &str,
    clarify_id: &str,
    values: Vec<String>,
    out: &mut dyn LineSink,
) -> bool {
    match client
        .call(
            "session.clarify_respond",
            json!({
                "session_id": session_id,
                "clarify_id": clarify_id,
                "values": values,
            }),
        )
        .await
    {
        Ok(_) => true,
        Err(err) => {
            out.line(&format!("回答失败: {err:#}"));
            false
        }
    }
}

async fn repl(
    paths: &PishPaths,
    continue_session: bool,
    session: Option<&str>,
    model: Option<&str>,
) -> Result<()> {
    let mut client = IpcClient::connect(paths)
        .await
        .context("pish daemon 未运行，请先运行 `pish daemon`")?;
    let init = init_session(&mut client, continue_session, session, model, "user").await?;
    let mut driver = CliDriver::new(init.id);

    let mut editor = rustyline::DefaultEditor::new()?;
    let history_path = paths.home.join("history.txt");
    let _ = editor.load_history(&history_path);
    let mut printer = match editor.create_external_printer() {
        Ok(printer) => Printer::External(Box::new(printer)),
        Err(err) => {
            log::debug!("external printer unavailable: {err}");
            Printer::Stdout
        }
    };
    let (input_tx, mut input_rx) = tokio::sync::mpsc::unbounded_channel::<InputEvent>();
    std::thread::spawn(move || input_thread(editor, history_path, input_tx));

    // A session resumed from the daemon's own state may be blocked on a
    // question asked before this terminal started.
    let _ = attach_current_turn(&mut client, &mut driver, &mut printer).await;
    let _ = restore_pending_clarify(&mut client, &mut driver, &mut printer).await;

    println!("pish · 输入 /help 查看命令");
    enum Wake {
        Input(Option<InputEvent>),
        Event(Result<WireMsg>),
        Stop,
    }
    loop {
        let wake = tokio::select! {
            input = input_rx.recv() => Wake::Input(input),
            event = client.next_event() => Wake::Event(event),
            _ = tokio::signal::ctrl_c() => Wake::Stop,
        };
        match wake {
            Wake::Input(Some(InputEvent::Line(line))) => {
                if handle_input_line(&mut client, paths, &mut driver, &line, &mut printer).await? {
                    break;
                }
            }
            Wake::Input(Some(InputEvent::Eof)) | Wake::Input(None) => break,
            Wake::Event(Ok(WireMsg::Event { event, data })) => {
                driver.on_event(&event, &data, &mut printer);
            }
            Wake::Event(Ok(other)) => {
                log::debug!("ignoring non-event message: {other:?}");
            }
            Wake::Event(Err(err)) => {
                eprintln!("错误: {err:#}");
                eprintln!("正在等待 daemon 恢复…");
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
                let mut last_error: Option<anyhow::Error> = None;
                let mut reconnected: Option<IpcClient> = None;
                loop {
                    if std::time::Instant::now() >= deadline {
                        break;
                    }
                    match IpcClient::connect(paths).await {
                        Ok(fresh) => {
                            reconnected = Some(fresh);
                            break;
                        }
                        Err(err) => {
                            last_error = Some(err);
                            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                        }
                    }
                }
                match reconnected {
                    Some(fresh) => {
                        client = fresh;
                        eprintln!("已重新连接 daemon；上一轮可能已经完成：");
                        match resume_recap_lines(&mut client, &driver.session_id).await {
                            Ok(lines) => {
                                for line in lines {
                                    printer.line(&line);
                                }
                            }
                            Err(err) => eprintln!("读取历史失败: {err:#}"),
                        }
                        // Attach first: a question settling between the two
                        // calls must still reach this client.
                        if let Err(err) =
                            attach_current_turn(&mut client, &mut driver, &mut printer).await
                        {
                            eprintln!("重挂回合事件失败: {err:#}");
                        }
                        if let Err(err) =
                            restore_pending_clarify(&mut client, &mut driver, &mut printer).await
                        {
                            eprintln!("读取待回答问题失败: {err:#}");
                        }
                    }
                    None => {
                        match last_error {
                            Some(err) => eprintln!("重连失败: {err:#}；查看 `pish logs`"),
                            None => eprintln!("重连失败: 超时；查看 `pish logs`"),
                        }
                        break;
                    }
                }
            }
            Wake::Stop => {
                if let Err(err) = stop_current(&mut client, &mut driver, &mut printer).await {
                    eprintln!("错误: {err:#}");
                }
            }
        }
    }
    Ok(())
}

struct SessionInit {
    id: String,
    /// Active message sequence at the moment the session was created or
    /// resumed; the headless client uses it as the replay baseline.
    last_seq: i64,
}

fn session_init(result: &Value) -> Result<SessionInit> {
    let session = result.get("session").context("daemon 返回缺少 session")?;
    let id = session
        .get("id")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .context("daemon 返回缺少 session.id")?;
    let last_seq = session.get("last_seq").and_then(Value::as_i64).unwrap_or(0);
    Ok(SessionInit { id, last_seq })
}

async fn init_session(
    client: &mut IpcClient,
    continue_session: bool,
    session: Option<&str>,
    model: Option<&str>,
    kind: &str,
) -> Result<SessionInit> {
    let (init, resumed) = if let Some(id) = session {
        (resume_session(client, id).await?, true)
    } else if continue_session {
        let result = client.call("session.list", json!({})).await?;
        let id = result
            .get("sessions")
            .and_then(Value::as_array)
            .and_then(|rows| rows.first())
            .and_then(|row| row.get("id"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        match id {
            Some(id) => (resume_session(client, &id).await?, true),
            None => (create_session(client, kind).await?, false),
        }
    } else {
        (create_session(client, kind).await?, false)
    };

    if let Some(model) = model {
        client
            .call(
                "session.set_model",
                json!({"session_id": init.id, "model": model}),
            )
            .await?;
    }

    for line in interrupted_notice(client, &init.id).await {
        println!("{line}");
    }
    if resumed {
        match resume_recap_lines(client, &init.id).await {
            Ok(lines) => {
                for line in lines {
                    println!("{line}");
                }
            }
            Err(err) => eprintln!("读取历史失败: {err:#}"),
        }
    }
    Ok(init)
}

async fn interrupted_notice(client: &mut IpcClient, session_id: &str) -> Vec<String> {
    let Ok(result) = client
        .call("session.usage", json!({"session_id": session_id}))
        .await
    else {
        return Vec::new();
    };
    let Some(when) = result
        .get("session")
        .and_then(|session| session.get("interrupted_at"))
        .and_then(Value::as_str)
    else {
        return Vec::new();
    };
    let paused = result
        .get("session")
        .and_then(|session| session.get("queue_paused"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut lines = vec![format!(
        "提示: 上一个回合在 {when} 因 daemon 中断结束；未完成部分可能不完整，未完成的工具调用会标记为结果未知。"
    )];
    if paused {
        lines.push("该会话的队列已暂停；确认现场后运行 /discard 恢复排队回合。".to_string());
    }
    let _ = client
        .call("session.ack_interrupted", json!({"session_id": session_id}))
        .await;
    lines
}

async fn create_session(client: &mut IpcClient, kind: &str) -> Result<SessionInit> {
    let result = client.call("session.create", json!({"kind": kind})).await?;
    session_init(&result)
}

async fn resume_session(client: &mut IpcClient, id: &str) -> Result<SessionInit> {
    let result = client
        .call("session.resume", json!({"session_id": id}))
        .await?;
    session_init(&result)
}

const RESUME_EXCHANGES: usize = 10;
const RESUME_USER_CHARS: usize = 300;
const RESUME_ASSISTANT_CHARS: usize = 200;
const RESUME_ASSISTANT_LINES: usize = 3;
const HISTORY_PREVIEW_CHARS: usize = 400;

struct MessagePage {
    messages: Vec<Value>,
    total: usize,
    filtered_total: usize,
}

async fn fetch_messages(
    client: &mut IpcClient,
    session_id: &str,
    limit: usize,
    before_seq: Option<i64>,
) -> Result<MessagePage> {
    let limit = limit.clamp(1, 100);
    let mut params = json!({"session_id": session_id, "limit": limit});
    if let Some(before_seq) = before_seq {
        params["before_seq"] = json!(before_seq);
    }
    let result = client.call("session.messages", params).await?;
    let messages = result
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .context("daemon 返回缺少 messages")?;
    let total = result
        .get("total")
        .and_then(Value::as_u64)
        .unwrap_or(messages.len() as u64) as usize;
    let filtered_total = result
        .get("filtered_total")
        .and_then(Value::as_u64)
        .unwrap_or(total as u64) as usize;
    Ok(MessagePage {
        messages,
        total,
        filtered_total,
    })
}

fn clean_text(text: &str) -> String {
    strip_ansi_escapes::strip_str(text)
        .chars()
        .filter(|ch| *ch == '\n' || *ch == '\t' || !ch.is_control())
        .collect()
}

fn clip_text(text: &str, max: usize) -> String {
    let text = clean_text(text);
    if text.chars().count() > max {
        format!("{}...", text.chars().take(max).collect::<String>())
    } else {
        text
    }
}

fn tool_calls_summary(calls: Option<&str>) -> Option<String> {
    let calls: Value = serde_json::from_str(calls?).ok()?;
    let calls = calls.as_array()?;
    if calls.is_empty() {
        return None;
    }
    let mut names: Vec<String> = Vec::new();
    for call in calls {
        let name = call
            .get("function")
            .and_then(|function| function.get("name"))
            .and_then(Value::as_str)
            .or_else(|| call.get("name").and_then(Value::as_str));
        if let Some(name) = name
            && !names.iter().any(|seen| seen == name)
        {
            names.push(clean_text(name));
        }
    }
    let suffix = if calls.len() > 4 { ", ..." } else { "" };
    if names.is_empty() {
        Some(format!("[{} 个工具调用]", calls.len()))
    } else {
        Some(format!(
            "[{} 个工具调用: {}{}]",
            calls.len(),
            names.iter().take(4).cloned().collect::<Vec<_>>().join(", "),
            suffix
        ))
    }
}

fn assistant_preview(content: &str, calls: Option<&str>) -> String {
    let content = clean_text(content);
    let summary = tool_calls_summary(calls);
    let mut parts = Vec::new();
    if !content.trim().is_empty() {
        let lines = content
            .lines()
            .take(RESUME_ASSISTANT_LINES)
            .collect::<Vec<_>>();
        let mut preview = lines.join("\n");
        if content.lines().count() > RESUME_ASSISTANT_LINES {
            preview.push_str(" ...");
        }
        parts.push(clip_text(&preview, RESUME_ASSISTANT_CHARS));
    }
    if let Some(summary) = summary {
        parts.push(summary);
    }
    parts.join(" ")
}

async fn resume_recap_lines(client: &mut IpcClient, session_id: &str) -> Result<Vec<String>> {
    let page = fetch_messages(client, session_id, 100, None).await?;
    let mut entries: Vec<(&'static str, String)> = Vec::new();
    let mut last_assistant: Option<(usize, String)> = None;

    for message in &page.messages {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        let content = message.get("content").and_then(Value::as_str).unwrap_or("");
        let calls = message.get("tool_calls").and_then(Value::as_str);
        match role {
            "user" => {
                let text = clip_text(content, RESUME_USER_CHARS);
                if !text.trim().is_empty() {
                    entries.push(("用户", text));
                }
            }
            "assistant" => {
                let preview = assistant_preview(content, calls);
                if preview.trim().is_empty() {
                    continue;
                }
                let summary = tool_calls_summary(calls);
                let full = clean_text(content);
                let full = match summary {
                    Some(summary) if full.trim().is_empty() => summary,
                    Some(summary) => format!("{}\n{}", full.trim_end(), summary),
                    None => full,
                };
                entries.push(("助手", preview));
                last_assistant = Some((entries.len() - 1, full));
            }
            _ => {}
        }
    }

    if entries.is_empty() {
        return Ok(vec!["（没有可显示的会话历史）".to_string()]);
    }

    let skipped = entries
        .len()
        .saturating_sub(RESUME_EXCHANGES.saturating_mul(2));
    let mut lines = vec!["\n--- 上次会话 ---".to_string()];
    if skipped > 0 {
        lines.push(format!("（更早的 {skipped} 条未显示）"));
    }
    let last_idx = last_assistant.as_ref().map(|(index, _)| *index);
    let last_full = last_assistant.map(|(_, full)| full);
    for (visible, (role, text)) in entries.iter().skip(skipped).enumerate() {
        let actual = skipped + visible;
        let text = if last_idx == Some(actual) {
            last_full.as_deref().unwrap_or(text)
        } else {
            text
        };
        lines.push(format!("[{role}] {text}"));
    }
    if page.total > page.messages.len() {
        lines.push(format!("（仅加载了最近 {} 条消息）", page.messages.len()));
    }
    Ok(lines)
}

async fn history_lines(
    client: &mut IpcClient,
    session_id: &str,
    limit: usize,
    before_seq: Option<i64>,
) -> Result<Vec<String>> {
    let page = fetch_messages(client, session_id, limit, before_seq).await?;
    if page.messages.is_empty() {
        return Ok(vec!["（没有可显示的会话历史）".to_string()]);
    }
    let mut lines = vec!["\n--- 会话历史 ---".to_string()];
    let mut hidden_tools = 0usize;
    for message in &page.messages {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        let content = message.get("content").and_then(Value::as_str).unwrap_or("");
        let calls = message.get("tool_calls").and_then(Value::as_str);
        match role {
            "tool" => hidden_tools += 1,
            "user" => lines.push(format!(
                "[用户] {}",
                clip_text(content, HISTORY_PREVIEW_CHARS)
            )),
            "assistant" => {
                let mut text = clip_text(content, HISTORY_PREVIEW_CHARS);
                if let Some(summary) = tool_calls_summary(calls) {
                    if text.is_empty() {
                        text = summary;
                    } else {
                        text.push('\n');
                        text.push_str(&summary);
                    }
                }
                if !text.trim().is_empty() {
                    lines.push(format!("[助手] {text}"));
                }
            }
            _ => {}
        }
    }
    if hidden_tools > 0 {
        lines.push(format!("\n（隐藏了 {hidden_tools} 条工具结果）"));
    }
    if page.filtered_total > page.messages.len() {
        if let Some(oldest_seq) = page
            .messages
            .first()
            .and_then(|message| message.get("seq"))
            .and_then(Value::as_i64)
        {
            lines.push(format!(
                "（更早消息: /history {} --before {oldest_seq}）",
                page.messages.len()
            ));
        }
    } else if page.total > page.messages.len() {
        lines.push(format!(
            "（仅显示最近 {} 条，共 {} 条；可用 /history <N> 或 --limit 调整）",
            page.messages.len(),
            page.total
        ));
    }
    Ok(lines)
}

/// One rendered compaction line, and whether it is a warning that must appear
/// only once per automatic turn (a manual `/compact` always reports its own
/// outcome).
fn compaction_text(
    status: &str,
    phase: &str,
    before: u64,
    after: u64,
    attempt: u64,
    error: Option<&str>,
) -> (String, bool) {
    let manual = phase == "manual";
    let line = match status {
        "started" => format!(
            "[compact] 正在压缩上下文…（约 {} tokens）",
            crate::report::thousands(before)
        ),
        "completed" => format!(
            "[compact] 已压缩 {} → {} tokens，继续处理",
            crate::report::thousands(before),
            crate::report::thousands(after)
        ),
        "pruned" => format!(
            "[compact] 已裁剪工具输出 {} → {} tokens",
            crate::report::thousands(before),
            crate::report::thousands(after)
        ),
        "timeout" => "[compact] 压缩超时，本轮不压缩".to_string(),
        "cancelled" => "[compact] 压缩已取消".to_string(),
        "failed" => format!(
            "[compact] 压缩失败：{}；继续处理",
            error.unwrap_or("未知错误")
        ),
        // The event carries the ineffective verdict count: the first one has
        // not installed the cooldown yet.
        "ineffective" if attempt >= 2 => "[compact] 上次压缩未减量，已进入冷却".to_string(),
        "ineffective" => "[compact] 上次压缩未减量".to_string(),
        "floor" => "[compact] 系统提示与工具定义本身已超过阈值，压缩无法解决".to_string(),
        "noop" if manual => "[compact] 没有可压缩的内容".to_string(),
        "limit" if manual => "[compact] 已达到压缩次数上限，本次未压缩".to_string(),
        "cooldown" if manual => "[compact] 压缩冷却中，请稍后再试".to_string(),
        "blocked" | "limit" | "cooldown" | "noop" => {
            "[compact] 上下文超过压缩阈值但无法继续压缩；可用 /usage 查看、/new 开新会话"
                .to_string()
        }
        other => format!("[compact] {phase} {other}"),
    };
    let warn = !manual && matches!(status, "blocked" | "limit" | "floor" | "cooldown" | "noop");
    (line, warn)
}

async fn submit_and_stream(client: &mut IpcClient, session_id: &str, text: &str) -> Result<()> {
    let response = client
        .call(
            "prompt.submit",
            json!({"session_id": session_id, "text": text}),
        )
        .await?;
    if !response
        .get("accepted")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        bail!("daemon 未接受请求");
    }
    let paused = response
        .get("paused")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let queued = response
        .get("queued")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let position = response
        .get("position")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if paused {
        eprintln!("上一回合结果未知，先运行 /discard 再继续。");
        return Ok(());
    }
    if queued {
        eprintln!("已排队（第 {position} 位）");
    }

    let mut stdout = io::stdout();
    // A one-shot prompt can still compress over several rounds.
    let mut compaction_warned = false;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                let _ = client
                    .call("session.interrupt", json!({"session_id": session_id}))
                    .await;
                eprintln!("\n[已请求中断]");
            }
            event = client.next_event() => {
                let WireMsg::Event { event, data } = event? else {
                    continue;
                };
                match event.as_str() {
                    "text.delta" => {
                        if let Some(text) = data.get("text").and_then(Value::as_str) {
                            print!("{text}");
                            stdout.flush().ok();
                        }
                    }
                    "tool.completed" => {
                        let name = data.get("name").and_then(Value::as_str).unwrap_or("tool");
                        let status = data.get("status").and_then(Value::as_str).unwrap_or("?");
                        let duration = data
                            .get("duration_ms")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        eprintln!("[tool] {name} {status} {duration}ms");
                    }
                    "retrying" => {
                        let reason = data.get("reason").and_then(Value::as_str).unwrap_or("?");
                        let attempt = data.get("attempt").and_then(Value::as_u64).unwrap_or(0);
                        let max = data
                            .get("max_attempts")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let delay = data.get("delay_ms").and_then(Value::as_u64).unwrap_or(0);
                        eprintln!("[retry] {reason} {attempt}/{max} +{delay}ms");
                    }
                    "compaction" => {
                        let status = data.get("status").and_then(Value::as_str).unwrap_or("?");
                        let phase = data.get("phase").and_then(Value::as_str).unwrap_or("?");
                        let before = data
                            .get("before_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let after = data
                            .get("after_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let attempt = data.get("attempt").and_then(Value::as_u64).unwrap_or(0);
                        let error = data.get("error").and_then(Value::as_str);
                        let (line, warn) =
                            compaction_text(status, phase, before, after, attempt, error);
                        if !warn || !compaction_warned {
                            eprintln!("{line}");
                            compaction_warned |= warn;
                        }
                    }
                    "turn.completed" => {
                        println!();
                        break;
                    }
                    "turn.interrupted" => {
                        let reason = data.get("reason").and_then(Value::as_str).unwrap_or("?");
                        eprintln!("\n[已中断] {reason}");
                        break;
                    }
                    "turn.failed" => {
                        let error = data
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("未知错误");
                        eprintln!("\n[失败] {error}");
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

async fn handle_command_async(
    client: &mut IpcClient,
    paths: &PishPaths,
    driver: &mut CliDriver,
    line: &str,
    out: &mut dyn LineSink,
) -> Result<bool> {
    macro_rules! say {
        ($($arg:tt)*) => {
            out.line(&format!($($arg)*))
        };
    }
    let mut parts = line.splitn(2, ' ');
    let command = parts.next().unwrap_or("");
    let arg = parts.next().unwrap_or("").trim();

    match command {
        "/quit" | "/exit" => return Ok(true),
        "/help" => {
            out.line(
                "\
/new              新建会话
/resume [id|序号] 列出或恢复会话
/delete [id|序号] 删除当前或指定会话
/history [N] [--before <seq>] 查看当前会话历史（可向前翻页）
/search <query>   搜索历史消息
/read <id> [N]    读取某条消息前后的上下文（N 为前后条数，默认 5，最大 20）
/usage            查看当前会话用量、缓存命中与上下文
/model <name>     切换当前会话模型
/refresh          按当前 AGENTS/SOUL/技能/记忆重建系统提示（下一次回合生效）
/reasoning [level] 查看或设置思考等级（auto/none/minimal/low/medium/high/xhigh/max；auto = 不发送该字段，用提供商默认）
/title <text>     设置会话标题
/stop             中断当前回合并停止本会话后台进程
/steer <text>     不中断当前回合，把纠正插入下一次模型请求
/restart [force]  重启 daemon（忙时拒绝；force 强制）
/status           显示 daemon 与会话状态
/memory           查看记忆；/memory add <text> 或 /memory user <text> 写入
/compact          异步压缩当前会话
/queue            查看队列
/queue cancel <n> 取消第 n 条排队消息
/queue clear      清空排队消息
/discard          丢弃未知回合并恢复队列
/skill [name]     列出技能，或加载指定技能
/learn [request]  从代码/文档/对话中提炼技能
/cron [list|add|rm] 管理定时任务；add 用法 /cron add <schedule> | <prompt>（完整管理用 pish cron）
/help             显示帮助
/quit             退出",
            );
        }
        "/new" => {
            abandon_clarify(client, driver).await;
            match create_session(client, "user").await {
                Ok(init) => {
                    driver.session_id = init.id.clone();
                    driver.active_turn = None;
                    driver.active_compaction = None;
                    driver.submissions.clear();
                    driver.pending_clarify = None;
                    say!("新会话: {}", init.id);
                }
                Err(err) => say!("错误: {err:#}"),
            }
        }
        "/resume" => {
            if arg.is_empty() {
                match client.call("session.list", json!({})).await {
                    Ok(result) => match format_sessions(&result) {
                        Ok(lines) => {
                            for line in lines {
                                out.line(&line);
                            }
                            out.line("使用 /resume <id|序号> 恢复。");
                        }
                        Err(err) => say!("错误: {err:#}"),
                    },
                    Err(err) => say!("错误: {err:#}"),
                }
            } else {
                // Leaving this session must not strand its blocked turn on a
                // question the user can no longer see.
                abandon_clarify(client, driver).await;
                match resolve_session_arg(client, arg).await {
                    Ok(id) => match resume_session(client, &id).await {
                        Ok(init) => {
                            driver.session_id = init.id.clone();
                            driver.active_turn = None;
                            driver.active_compaction = None;
                            driver.submissions.clear();
                            driver.pending_clarify = None;
                            say!("已恢复会话: {}", init.id);
                            for line in interrupted_notice(client, &init.id).await {
                                out.line(&line);
                            }
                            match resume_recap_lines(client, &init.id).await {
                                Ok(lines) => {
                                    for line in lines {
                                        out.line(&line);
                                    }
                                }
                                Err(err) => say!("读取历史失败: {err:#}"),
                            }
                            // The resumed session may be sitting on a question.
                            if let Err(err) = attach_current_turn(client, driver, out).await {
                                log::debug!("重挂回合事件失败: {err:#}");
                            }
                            if let Err(err) = restore_pending_clarify(client, driver, out).await {
                                log::debug!("读取待回答问题失败: {err:#}");
                            }
                        }
                        Err(err) => say!("错误: {err:#}"),
                    },
                    Err(err) => say!("错误: {err:#}"),
                }
            }
        }
        "/delete" => {
            let target = if arg.is_empty() {
                if driver.session_id.is_empty() {
                    say!("当前没有会话。");
                    return Ok(false);
                }
                driver.session_id.clone()
            } else {
                match resolve_session_arg(client, arg).await {
                    Ok(id) => id,
                    Err(err) => {
                        say!("错误: {err:#}");
                        return Ok(false);
                    }
                }
            };
            match client
                .call("session.delete", json!({"session_id": target}))
                .await
            {
                Ok(_) => {
                    say!("已删除会话: {target}");
                    if target == driver.session_id {
                        match create_session(client, "user").await {
                            Ok(init) => {
                                driver.session_id = init.id.clone();
                                driver.active_turn = None;
                                driver.active_compaction = None;
                                driver.submissions.clear();
                                driver.pending_clarify = None;
                                say!("已新建会话: {}", init.id);
                            }
                            Err(err) => {
                                driver.session_id.clear();
                                say!("会话已删除，但新建会话失败: {err:#}");
                            }
                        }
                    }
                }
                Err(err) => say!("错误: {err:#}"),
            }
        }
        "/history" => {
            let (limit, before_seq) = match parse_history_args(arg) {
                Ok(parsed) => parsed,
                Err(message) => {
                    say!("{message}");
                    return Ok(false);
                }
            };
            match history_lines(client, &driver.session_id, limit, before_seq).await {
                Ok(lines) => {
                    for line in lines {
                        out.line(&line);
                    }
                }
                Err(err) => say!("错误: {err:#}"),
            }
        }
        "/read" => {
            let mut tokens = arg.split_whitespace();
            let Some(message_id) = tokens.next() else {
                say!("用法: /read <message_id> [window]");
                return Ok(false);
            };
            let window = match tokens.next() {
                None => 5,
                Some(value) => match value.parse::<usize>() {
                    Ok(value) if (1..=20).contains(&value) => value,
                    _ => {
                        say!("用法: /read <message_id> [window]（window 为 1–20）");
                        return Ok(false);
                    }
                },
            };
            match client
                .call(
                    "session.read_around",
                    json!({"message_id": message_id, "window": window}),
                )
                .await
            {
                Ok(result) => match read_around_lines(&result) {
                    Ok(lines) => {
                        for line in lines {
                            out.line(&line);
                        }
                    }
                    Err(err) => say!("错误: {err:#}"),
                },
                Err(err) => say!("错误: {err:#}"),
            }
        }
        "/search" => {
            if arg.is_empty() {
                say!("用法: /search <query>");
            } else {
                match client
                    .call("session.search", json!({"query": arg, "limit": 20}))
                    .await
                {
                    Ok(result) => match search_result_lines(&result) {
                        Ok(lines) => {
                            for line in lines {
                                out.line(&line);
                            }
                        }
                        Err(err) => say!("错误: {err:#}"),
                    },
                    Err(err) => say!("错误: {err:#}"),
                }
            }
        }
        "/usage" => {
            if driver.session_id.is_empty() {
                say!("当前没有会话。");
                return Ok(false);
            }
            match client
                .call("session.usage", json!({"session_id": driver.session_id}))
                .await
            {
                Ok(result) => {
                    match serde_json::from_value::<crate::report::SessionReport>(result) {
                        Ok(report) => out.line(&crate::report::usage_text(&report)),
                        Err(err) => say!("错误: {err:#}"),
                    }
                }
                Err(err) => say!("错误: {err:#}"),
            }
        }
        "/model" => {
            if arg.is_empty() {
                say!("用法: /model <name>");
            } else {
                match client
                    .call(
                        "session.set_model",
                        json!({"session_id": driver.session_id, "model": arg}),
                    )
                    .await
                {
                    Ok(_) => say!("模型已切换为 {arg}（仅当前会话）"),
                    Err(err) => say!("错误: {err:#}"),
                }
            }
        }
        "/reasoning" => {
            if driver.session_id.is_empty() {
                say!("当前没有会话；先发一条消息或 /new。");
                return Ok(false);
            }
            if arg.is_empty() {
                let global = Config::load_raw(paths)
                    .ok()
                    .and_then(|config| config.reasoning_effort);
                let session_level = client
                    .call("session.usage", json!({"session_id": driver.session_id}))
                    .await
                    .ok()
                    .and_then(|result| {
                        result
                            .get("session")
                            .and_then(|session| session.get("reasoning_effort"))
                            .and_then(Value::as_str)
                            .map(ToString::to_string)
                    });
                let session_line = session_level.as_deref().unwrap_or("auto (inherit)");
                let global_line = global
                    .map(|level| level.as_str().to_string())
                    .unwrap_or_else(|| "auto (provider default)".to_string());
                say!("session: {session_line}\nglobal: {global_line}");
            } else {
                match client
                    .call(
                        "session.set_reasoning",
                        json!({"session_id": driver.session_id, "level": arg}),
                    )
                    .await
                {
                    Ok(_) => {
                        let normalized = arg.trim().to_ascii_lowercase();
                        if normalized.is_empty() || normalized == "auto" || normalized == "reset" {
                            say!("思考等级已恢复为继承全局");
                        } else {
                            say!("思考等级已设置为 {normalized}（仅当前会话）");
                        }
                    }
                    Err(err) => say!("错误: {err:#}"),
                }
            }
        }
        "/title" => {
            if arg.is_empty() {
                say!("用法: /title <text>");
            } else {
                match client
                    .call(
                        "session.set_title",
                        json!({"session_id": driver.session_id, "title": arg}),
                    )
                    .await
                {
                    Ok(_) => say!("标题已更新"),
                    Err(err) => say!("错误: {err:#}"),
                }
            }
        }
        "/stop" => {
            if let Err(err) = stop_current(client, driver, out).await {
                say!("错误: {err:#}");
            }
        }
        "/restart" => {
            let force = match arg {
                "" => false,
                "force" => true,
                _ => {
                    say!("用法: /restart [force]");
                    return Ok(false);
                }
            };
            match client
                .call("runtime.restart", json!({"force": force}))
                .await
            {
                Ok(result) => {
                    let message = result
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("正在重启 daemon…");
                    say!("{message}");
                }
                Err(err) => say!("错误: {err:#}"),
            }
        }
        "/status" => {
            let runtime = match client.call("runtime.describe", json!({})).await {
                Ok(value) => match serde_json::from_value::<crate::report::RuntimeReport>(value) {
                    Ok(report) => report,
                    Err(err) => {
                        say!("错误: {err:#}");
                        return Ok(false);
                    }
                },
                Err(err) => {
                    say!("错误: {err:#}");
                    return Ok(false);
                }
            };
            let session = if driver.session_id.is_empty() {
                None
            } else {
                client
                    .call("session.usage", json!({"session_id": driver.session_id}))
                    .await
                    .ok()
                    .and_then(|value| {
                        serde_json::from_value::<crate::report::SessionReport>(value).ok()
                    })
            };
            out.line(&crate::report::status_text(&runtime, session.as_ref()));
        }
        "/memory" => {
            if arg.is_empty() {
                match client.call("memory.get", json!({})).await {
                    Ok(result) => {
                        let memory = result.get("memory").and_then(Value::as_str).unwrap_or("");
                        let user = result.get("user").and_then(Value::as_str).unwrap_or("");
                        out.line(&format!(
                            "== MEMORY ==\n{}\n== USER ==\n{}",
                            memory.trim(),
                            user.trim()
                        ));
                    }
                    Err(err) => say!("错误: {err:#}"),
                }
            } else {
                let (target, content) = match crate::memory::parse_command_argument(arg) {
                    Ok((target, content)) => (target.as_str(), content),
                    Err(_) => {
                        say!("用法: /memory | /memory add <text> | /memory user <text>");
                        return Ok(false);
                    }
                };
                match client
                    .call(
                        "memory.append",
                        json!({"target": target, "content": content}),
                    )
                    .await
                {
                    Ok(_) => say!("已写入 {target} 记忆（新会话生效）"),
                    Err(err) => say!("错误: {err:#}"),
                }
            }
        }
        "/discard" => {
            match client
                .call(
                    "session.resolve_unknown",
                    json!({"session_id": driver.session_id}),
                )
                .await
            {
                Ok(result) => {
                    let resolved = result.get("resolved").and_then(Value::as_u64).unwrap_or(0);
                    say!("已丢弃 {resolved} 个未知回合");
                }
                Err(err) => say!("错误: {err:#}"),
            }
        }
        "/queue" => {
            let mut parts = arg.splitn(2, ' ');
            let action = parts.next().unwrap_or("");
            let rest = parts.next().unwrap_or("").trim();
            match action {
                "" | "list" => {
                    match client
                        .call("session.queue", json!({"session_id": driver.session_id}))
                        .await
                    {
                        Ok(result) => {
                            let items = result
                                .get("items")
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default();
                            for line in format_queue_items(&items) {
                                out.line(&line);
                            }
                        }
                        Err(err) => say!("错误: {err:#}"),
                    }
                }
                "cancel" => {
                    let Ok(position) = rest.parse::<usize>() else {
                        say!("用法: /queue cancel <n>");
                        return Ok(false);
                    };
                    let queue = client
                        .call("session.queue", json!({"session_id": driver.session_id}))
                        .await?;
                    let admission_id = queue
                        .get("items")
                        .and_then(Value::as_array)
                        .and_then(|items| items.get(position.saturating_sub(1)))
                        .and_then(|item| item.get("admission_id"))
                        .and_then(Value::as_str)
                        .map(ToString::to_string);
                    let Some(admission_id) = admission_id else {
                        say!("没有第 {position} 条排队消息。");
                        return Ok(false);
                    };
                    match client
                        .call(
                            "session.queue_cancel",
                            json!({
                                "session_id": driver.session_id,
                                "admission_id": admission_id,
                            }),
                        )
                        .await
                    {
                        Ok(result) if result.get("cancelled") == Some(&Value::Bool(true)) => {
                            driver.submissions.remove(&admission_id);
                            say!("已取消第 {position} 条排队消息。");
                        }
                        Ok(result) => {
                            let reason = result
                                .get("reason")
                                .and_then(Value::as_str)
                                .unwrap_or("unknown");
                            say!("未能取消（{reason}）。");
                        }
                        Err(err) => say!("错误: {err:#}"),
                    }
                }
                "clear" => {
                    match client
                        .call(
                            "session.queue_clear",
                            json!({"session_id": driver.session_id}),
                        )
                        .await
                    {
                        Ok(result) => {
                            let cancelled =
                                result.get("cancelled").and_then(Value::as_u64).unwrap_or(0);
                            say!("已清空队列（取消 {cancelled} 条）。");
                        }
                        Err(err) => say!("错误: {err:#}"),
                    }
                }
                _ => say!("用法: /queue [list] | /queue cancel <n> | /queue clear"),
            }
        }
        "/refresh" => match client
            .call(
                "session.refresh_prompt",
                json!({"session_id": driver.session_id}),
            )
            .await
        {
            Ok(_) => say!("系统提示已刷新（下一次回合生效）"),
            Err(err) => say!("错误: {err:#}"),
        },
        "/steer" => {
            if arg.is_empty() {
                say!("用法: /steer <correction>");
            } else {
                match client
                    .call(
                        "session.steer",
                        json!({"session_id": driver.session_id, "text": arg}),
                    )
                    .await
                {
                    Ok(_) => say!("已排队，将在下一次模型请求前生效"),
                    Err(err) => say!("错误: {err:#}"),
                }
            }
        }
        "/compact" => {
            match client
                .call("session.compact", json!({"session_id": driver.session_id}))
                .await
            {
                Ok(result) => {
                    if let Some(turn_id) = result.get("turn_id").and_then(Value::as_str) {
                        driver.active_compaction = Some(turn_id.to_string());
                        say!("压缩已开始（{turn_id}）");
                    } else {
                        say!("没有可压缩的内容");
                    }
                }
                Err(err) => say!("错误: {err:#}"),
            }
        }
        "/skill" => {
            if arg.is_empty() {
                let names = crate::tools::skills::skill_names(paths);
                if names.is_empty() {
                    say!("没有技能。把 SKILL.md 放到 {}", paths.skills.display());
                } else {
                    out.line(&names.join("\n"));
                }
            } else {
                let mut parts = arg.splitn(2, ' ');
                let name = parts.next().unwrap_or("");
                let request = parts.next().unwrap_or("").trim();
                match crate::tools::skills::read_skill(paths, name, None) {
                    Ok(content) => {
                        let prompt = if request.is_empty() {
                            format!("[Skill: {name}]\n\n{content}")
                        } else {
                            format!("[Skill: {name}]\n\n{content}\n\n用户请求: {request}")
                        };
                        if let Err(err) = submit_prompt(client, driver, &prompt, out).await {
                            say!("错误: {err:#}");
                        }
                    }
                    Err(err) => say!("错误: {err:#}"),
                }
            }
        }
        "/learn" => {
            let prompt = crate::learn::build_prompt(arg);
            if let Err(err) = submit_prompt(client, driver, &prompt, out).await {
                say!("错误: {err:#}");
            }
        }
        "/cron" => {
            let mut parts = arg.splitn(2, ' ');
            let sub = parts.next().unwrap_or("");
            let rest = parts.next().unwrap_or("").trim();
            match sub {
                "" | "list" => match cron_jobs(paths)
                    .and_then(|(jobs, _)| crate::cron::jobs::summary(&jobs, false))
                {
                    Ok(text) => out.line(&text),
                    Err(err) => say!("错误: {err:#}"),
                },
                "add" | "create" => match crate::cron::jobs::parse_slash_add(rest) {
                    Ok((schedule, prompt)) => {
                        let result = cron_jobs(paths).and_then(|(jobs, config)| {
                            crate::cron::jobs::create_job(
                                &jobs,
                                config.telegram.enabled(),
                                crate::cron::jobs::NewJob {
                                    schedule,
                                    prompt: Some(prompt),
                                    ..crate::cron::jobs::NewJob::default()
                                },
                            )
                        });
                        match result {
                            Ok(job) => say!(
                                "已创建 cron 任务 {}（{}），下次运行: {}",
                                job.id,
                                job.name,
                                job.next_run_at.as_deref().unwrap_or("-")
                            ),
                            Err(err) => say!("错误: {err:#}"),
                        }
                    }
                    Err(err) => say!("错误: {err:#}"),
                },
                "rm" | "remove" => {
                    if rest.is_empty() {
                        say!("用法: /cron rm <job>");
                    } else {
                        match cron_jobs(paths)
                            .and_then(|(jobs, _)| crate::cron::jobs::remove_job(&jobs, rest))
                        {
                            Ok(job) => say!("已删除 cron 任务 {}（{}）", job.id, job.name),
                            Err(err) => say!("错误: {err:#}"),
                        }
                    }
                }
                _ => say!("用法: /cron [list|add|rm]；完整管理请用 `pish cron --help`"),
            }
        }
        _ => say!("未知命令: {command}（/help 查看可用命令）"),
    }

    Ok(false)
}

async fn resolve_session_arg(client: &mut IpcClient, arg: &str) -> Result<String> {
    if let Ok(index) = arg.parse::<usize>() {
        let result = client.call("session.list", json!({})).await?;
        let id = result
            .get("sessions")
            .and_then(Value::as_array)
            .and_then(|rows| rows.get(index.saturating_sub(1)))
            .and_then(|row| row.get("id"))
            .and_then(Value::as_str)
            .with_context(|| format!("序号超出范围: {arg}"))?;
        Ok(id.to_string())
    } else {
        Ok(arg.to_string())
    }
}

fn format_sessions(result: &Value) -> Result<Vec<String>> {
    let sessions = result
        .get("sessions")
        .and_then(Value::as_array)
        .context("daemon 返回缺少 sessions")?;
    if sessions.is_empty() {
        return Ok(vec!["没有会话。".to_string()]);
    }
    let mut lines = Vec::with_capacity(sessions.len());
    for (index, session) in sessions.iter().enumerate() {
        let id = session.get("id").and_then(Value::as_str).unwrap_or("?");
        let title = session.get("title").and_then(Value::as_str).unwrap_or("");
        let updated = session
            .get("updated_at")
            .and_then(Value::as_str)
            .unwrap_or("");
        let title = if title.is_empty() {
            "(未命名)"
        } else {
            title
        };
        let kind = session.get("kind").and_then(Value::as_str).unwrap_or("");
        let kind = match kind {
            "cron" => " [cron]",
            "ephemeral" => " [ephemeral]",
            _ => "",
        };
        lines.push(format!("{:>2}. {title}{kind}  {id}  {updated}", index + 1));
    }
    Ok(lines)
}

fn format_queue_items(items: &[Value]) -> Vec<String> {
    if items.is_empty() {
        return vec!["队列为空。".to_string()];
    }
    let mut lines = vec![format!("队列（{}）:", items.len())];
    for item in items {
        let position = item.get("position").and_then(Value::as_u64).unwrap_or(0);
        let kind = item.get("kind").and_then(Value::as_str).unwrap_or("?");
        let preview = item
            .get("text_preview")
            .and_then(Value::as_str)
            .unwrap_or("");
        lines.push(format!("{position}. [{kind}] {preview}"));
    }
    lines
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
            Ok(value) => limit = value,
            Err(_) => return Err(usage.to_string()),
        }
    }
    Ok((limit, before_seq))
}

fn read_around_lines(result: &Value) -> Result<Vec<String>> {
    let messages = result
        .get("messages")
        .and_then(Value::as_array)
        .context("daemon 返回缺少 messages")?;
    let anchor = result
        .get("anchor_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let session_id = result
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut lines = vec![format!("\n--- 消息上下文 {anchor}（会话 {session_id}）---")];
    for message in messages {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        let content = message.get("content").and_then(Value::as_str).unwrap_or("");
        let marker = if message.get("id").and_then(Value::as_str) == Some(anchor) {
            " ←"
        } else {
            ""
        };
        lines.push(format!("[{role}] {}{marker}", clip_text(content, 4000)));
    }
    Ok(lines)
}

fn search_result_lines(result: &Value) -> Result<Vec<String>> {
    let rows = result
        .get("results")
        .and_then(Value::as_array)
        .context("daemon 返回缺少 results")?;
    if rows.is_empty() {
        return Ok(vec!["没有匹配结果。".to_string()]);
    }
    let mut groups: Vec<(String, String, Vec<String>)> = Vec::new();
    for row in rows {
        let session_id = row.get("session_id").and_then(Value::as_str).unwrap_or("");
        let title = row.get("title").and_then(Value::as_str).unwrap_or("");
        let snippet = row.get("snippet").and_then(Value::as_str).unwrap_or("");
        let message_id = row.get("message_id").and_then(Value::as_str).unwrap_or("");
        let role = row.get("role").and_then(Value::as_str).unwrap_or("");
        let seq = row.get("seq").and_then(Value::as_i64).unwrap_or(0);
        let line = format!("  #{seq} {message_id} [{role}] {snippet}");
        match groups.iter_mut().find(|group| group.0 == session_id) {
            Some(group) => group.2.push(line),
            None => groups.push((session_id.to_string(), title.to_string(), vec![line])),
        }
    }
    let mut lines = Vec::new();
    for (session_id, title, rows) in groups {
        lines.push(format!("\n{title}  {session_id}"));
        for line in rows.iter().take(3) {
            lines.push(line.clone());
        }
    }
    lines.push(
        "\n使用 /read <message_id> [window] 查看命中上下文；/resume <id> 恢复会话。".to_string(),
    );
    Ok(lines)
}

fn ensure_default_skill(paths: &PishPaths) -> Result<bool> {
    let path = paths.skills.join("pish-guide").join("SKILL.md");
    if path.exists() {
        return Ok(false);
    }
    crate::paths::write_private(&path, crate::defaults::SKILL.as_bytes())?;
    Ok(true)
}

fn ensure_workspace_agents(workspace: &Path) -> Result<bool> {
    let path = workspace.join("AGENTS.md");
    if path.exists() {
        return Ok(false);
    }
    std::fs::write(&path, crate::defaults::AGENTS)
        .with_context(|| format!("写入默认 AGENTS.md 失败: {}", path.display()))?;
    Ok(true)
}

fn ask(label: &str, default: &str) -> String {
    print!("{label} [{default}]: ");
    io::stdout().flush().ok();
    let mut line = String::new();
    let _ = io::stdin().read_line(&mut line);
    let value = line.trim();
    if value.is_empty() {
        default.to_string()
    } else {
        value.to_string()
    }
}

fn ask_required_with_default(label: &str, default: &str) -> String {
    loop {
        let value = ask(label, default);
        if !value.trim().is_empty() {
            return value;
        }
        eprintln!("不能为空，请重新输入。");
    }
}

fn ask_secret(label: &str, existing: Option<&str>) -> String {
    let has_existing = existing.is_some_and(|value| !value.trim().is_empty());
    if has_existing {
        print!("{label} [已配置，回车保留，输入 - 清除]: ");
    } else {
        print!("{label}: ");
    }
    io::stdout().flush().ok();
    let mut line = String::new();
    let _ = io::stdin().read_line(&mut line);
    let value = line.trim();
    if value.is_empty() {
        existing.unwrap_or("").to_string()
    } else if value == "-" {
        String::new()
    } else {
        value.to_string()
    }
}

fn choose_model(rt: &Runtime, api_base: &str, api_key: &str, current: &str) -> Result<String> {
    let models = match fetch_models(rt, api_base, api_key) {
        Ok(models) => models,
        Err(err) => {
            eprintln!("无法从 /models 获取模型列表: {err:#}");
            Vec::new()
        }
    };
    if models.is_empty() || !io::stdin().is_terminal() {
        return Ok(ask_required_with_default(
            "模型名（例如 deepseek-chat）",
            current,
        ));
    }

    println!("从 /models 获取到 {} 个模型。", models.len());
    let items = models
        .iter()
        .map(String::as_str)
        .chain(std::iter::once("手动输入"))
        .collect::<Vec<_>>();
    let default_index = if current.is_empty() {
        0
    } else {
        models
            .iter()
            .position(|model| model.as_str() == current)
            .unwrap_or(models.len())
    };
    let selection = match Select::new()
        .with_prompt("选择模型（上下键移动，回车确认）")
        .items(&items)
        .default(default_index)
        .max_length(20)
        .interact()
    {
        Ok(selection) => selection,
        Err(err) => {
            eprintln!("模型选择失败: {err}");
            return Ok(ask_required_with_default(
                "模型名（例如 deepseek-chat）",
                current,
            ));
        }
    };
    if selection < models.len() {
        Ok(models[selection].clone())
    } else {
        Ok(ask_required_with_default(
            "模型名（例如 deepseek-chat）",
            current,
        ))
    }
}

fn fetch_models(rt: &Runtime, api_base: &str, api_key: &str) -> Result<Vec<String>> {
    let url = format!("{}/models", api_base.trim_end_matches('/'));
    let body = rt.block_on(async {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()?;
        let response = client.get(&url).bearer_auth(api_key).send().await?;
        let status = response.status();
        if !status.is_success() {
            bail!("HTTP {status}");
        }
        Ok::<String, anyhow::Error>(response.text().await?)
    })?;
    parse_models(&body)
}

fn parse_models(body: &str) -> Result<Vec<String>> {
    let value: serde_json::Value = serde_json::from_str(body).context("解析 /models 响应失败")?;
    let mut models = value
        .get("data")
        .and_then(|data| data.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item.get("id")
                        .and_then(|id| id.as_str())
                        .or_else(|| item.as_str())
                        .map(str::to_string)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    models.retain(|model| !model.trim().is_empty());
    models.sort();
    models.dedup();
    if models.is_empty() {
        bail!("/models 返回空列表");
    }
    Ok(models)
}

#[cfg(test)]
mod tests {
    use super::*;

    impl LineSink for Vec<String> {
        fn line(&mut self, text: &str) {
            self.push(text.to_string());
        }
    }

    #[test]
    fn model_list_parses_sorts_and_dedups() {
        let models =
            parse_models(r#"{"data":[{"id":"beta"},{"id":"alpha"},{"id":"alpha"},"gamma"]}"#)
                .unwrap();
        assert_eq!(models, ["alpha", "beta", "gamma"]);
        assert!(parse_models(r#"{"data":[]}"#).is_err());
    }

    #[test]
    fn cli_driver_ignores_other_session_events() {
        let mut driver = CliDriver::new("s1".to_string());
        let mut out: Vec<String> = Vec::new();
        driver.on_event(
            "text.delta",
            &json!({"session_id": "s2", "turn_id": "t", "text": "leak"}),
            &mut out,
        );
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn cli_driver_stale_completed_does_not_clear_new_turn() {
        let mut driver = CliDriver::new("s1".to_string());
        driver.active_turn = Some("B".to_string());
        let mut out: Vec<String> = Vec::new();
        driver.on_event(
            "turn.completed",
            &json!({"session_id": "s1", "turn_id": "A"}),
            &mut out,
        );
        assert_eq!(driver.active_turn.as_deref(), Some("B"));
    }

    #[test]
    fn cli_driver_queued_submission_starts_and_streams() {
        let mut driver = CliDriver::new("s1".to_string());
        let mut out: Vec<String> = Vec::new();
        driver.on_submit_response(
            &json!({
                "accepted": true,
                "queued": true,
                "started": false,
                "paused": false,
                "attached": true,
                "admission_id": "a1",
                "position": 1,
                "status": "queued"
            }),
            &mut out,
        );
        assert_eq!(out, vec!["已排队（第 1 位）".to_string()]);
        driver.on_event(
            "turn.started",
            &json!({"session_id": "s1", "turn_id": "t1", "admission_id": "a1"}),
            &mut out,
        );
        driver.on_event(
            "text.delta",
            &json!({"session_id": "s1", "turn_id": "t1", "text": "hello\nworld"}),
            &mut out,
        );
        driver.on_event(
            "turn.completed",
            &json!({"session_id": "s1", "turn_id": "t1"}),
            &mut out,
        );
        assert!(out.iter().any(|line| line == "hello"), "{out:?}");
        assert!(out.iter().any(|line| line == "world"), "{out:?}");
        assert!(driver.active_turn.is_none());
        assert!(driver.submissions.is_empty());
    }

    #[test]
    fn cli_driver_manual_compact_tracks_turn_id_and_terminal_status() {
        let mut driver = CliDriver::new("s1".to_string());
        driver.active_compaction = Some("compact-1".to_string());
        let mut out: Vec<String> = Vec::new();
        driver.on_event(
            "compaction",
            &json!({
                "session_id": "s1",
                "turn_id": "compact-1",
                "phase": "manual",
                "status": "started",
                "before_tokens": 128000
            }),
            &mut out,
        );
        assert!(driver.active_compaction.is_some());
        assert!(
            out.iter()
                .any(|line| line.contains("正在压缩上下文") && line.contains("128,000")),
            "{out:?}"
        );
        driver.on_event(
            "compaction",
            &json!({
                "session_id": "s1",
                "turn_id": "compact-1",
                "phase": "manual",
                "status": "completed",
                "before_tokens": 128000,
                "after_tokens": 34000
            }),
            &mut out,
        );
        assert!(driver.active_compaction.is_none());
        assert!(
            out.iter()
                .any(|line| line.contains("已压缩 128,000 → 34,000 tokens")),
            "{out:?}"
        );
    }

    #[test]
    fn cli_driver_blocked_compaction_warns_once_per_turn() {
        let mut driver = CliDriver::new("s1".to_string());
        let mut out: Vec<String> = Vec::new();
        driver.on_event(
            "turn.started",
            &json!({"session_id": "s1", "turn_id": "t1"}),
            &mut out,
        );
        for status in ["cooldown", "blocked"] {
            driver.on_event(
                "compaction",
                &json!({
                    "session_id": "s1",
                    "turn_id": "t1",
                    "phase": "pre_api",
                    "status": status
                }),
                &mut out,
            );
        }
        let warnings = |out: &[String]| {
            out.iter()
                .filter(|line| line.contains("无法继续压缩"))
                .count()
        };
        assert_eq!(warnings(&out), 1, "{out:?}");

        // The suppression is per turn, not per process.
        driver.on_event(
            "turn.completed",
            &json!({"session_id": "s1", "turn_id": "t1"}),
            &mut out,
        );
        driver.on_event(
            "turn.started",
            &json!({"session_id": "s1", "turn_id": "t2"}),
            &mut out,
        );
        driver.on_event(
            "compaction",
            &json!({
                "session_id": "s1",
                "turn_id": "t2",
                "phase": "pre_api",
                "status": "blocked"
            }),
            &mut out,
        );
        assert_eq!(warnings(&out), 2, "{out:?}");

        // A manual /compact has its own event stream and no turn.started, so it
        // must still report the real outcome after an automatic warning.
        driver.on_event(
            "compaction",
            &json!({
                "session_id": "s1",
                "turn_id": "compact-1",
                "phase": "manual",
                "status": "noop"
            }),
            &mut out,
        );
        assert!(
            out.iter().any(|line| line.contains("没有可压缩的内容")),
            "{out:?}"
        );
    }

    #[test]
    fn cli_driver_ineffective_names_the_cooldown_only_on_the_second_verdict() {
        let mut driver = CliDriver::new("s1".to_string());
        let mut out: Vec<String> = Vec::new();
        for attempt in [1, 2] {
            driver.on_event(
                "compaction",
                &json!({
                    "session_id": "s1",
                    "turn_id": "t1",
                    "phase": "verdict",
                    "status": "ineffective",
                    "attempt": attempt
                }),
                &mut out,
            );
        }
        assert_eq!(out.len(), 2, "{out:?}");
        assert!(!out[0].contains("冷却"), "{out:?}");
        assert!(out[1].contains("已进入冷却"), "{out:?}");
    }

    #[test]
    fn cli_driver_stop_uses_active_turn_and_reports_stale() {
        let mut driver = CliDriver::new("s1".to_string());
        driver.active_turn = Some("turn-a".to_string());
        let mut out: Vec<String> = Vec::new();
        driver.on_stop_response(
            &json!({
                "interrupt": {"status": "stale", "current_turn_id": "turn-b"},
                "background_killed": 0
            }),
            &mut out,
        );
        assert!(out[0].contains("该回合已结束"), "{out:?}");
        assert_eq!(driver.active_turn.as_deref(), Some("turn-b"));

        driver.on_stop_response(
            &json!({
                "interrupt": {"status": "interrupted", "turn_id": "turn-b"},
                "background_killed": 2
            }),
            &mut out,
        );
        assert!(out.iter().any(|line| line.contains("已停止 2 个后台进程")));
        assert!(driver.active_turn.is_none());
    }

    #[test]
    fn cli_driver_queue_list_cancel_clear_format() {
        let empty = format_queue_items(&[]);
        assert_eq!(empty, vec!["队列为空。".to_string()]);
        let items = vec![
            json!({"position": 1, "kind": "notice", "text_preview": "done"}),
            json!({"position": 2, "kind": "user", "text_preview": "hello"}),
        ];
        let lines = format_queue_items(&items);
        assert_eq!(lines[0], "队列（2）:");
        assert_eq!(lines[1], "1. [notice] done");
        assert_eq!(lines[2], "2. [user] hello");
    }

    #[test]
    fn tool_calls_summary_handles_pish_shape() {
        let calls = r#"[{"id":"1","name":"read_file","arguments":"{}"},{"id":"2","name":"read_file","arguments":"{}"},{"id":"3","name":"terminal","arguments":"{}"}]"#;
        let summary = tool_calls_summary(Some(calls)).unwrap();
        assert!(summary.contains("3 个工具调用"), "{summary}");
        assert!(summary.contains("read_file"), "{summary}");
        assert!(summary.contains("terminal"), "{summary}");
    }

    #[test]
    fn assistant_preview_caps_lines_and_chars() {
        let content = "first\nsecond\nthird\nfourth\nfifth";
        let preview = assistant_preview(content, None);
        assert!(preview.starts_with("first\nsecond\nthird"), "{preview:?}");
        assert!(preview.ends_with("..."), "{preview:?}");
        assert!(preview.lines().count() <= 3, "{preview:?}");
    }

    #[test]
    fn history_args_parse_limit_and_before() {
        assert_eq!(parse_history_args("").unwrap(), (100, None));
        assert_eq!(parse_history_args("20").unwrap(), (20, None));
        assert_eq!(parse_history_args("--before 42").unwrap(), (100, Some(42)));
        assert_eq!(
            parse_history_args("20 --before 42").unwrap(),
            (20, Some(42))
        );
        assert!(parse_history_args("--before").is_err());
        assert!(parse_history_args("--before 0").is_err());
        assert!(parse_history_args("abc").is_err());
    }

    #[test]
    fn cli_driver_renders_and_clears_a_clarify_question() {
        let mut driver = CliDriver::new("s1".to_string());
        let mut out: Vec<String> = Vec::new();
        driver.on_event(
            "clarify.requested",
            &json!({
                "session_id": "s1",
                "clarify_id": "q1",
                "question": "部署到哪？",
                "choices": ["测试", "生产"],
                "multi_select": false,
                "index": 0,
                "total": 2
            }),
            &mut out,
        );
        assert!(
            out.iter()
                .any(|line| line.contains("1. 测试 (Recommended)")),
            "{out:?}"
        );
        assert!(
            out.iter().any(|line| line.contains("问题 1 / 2")),
            "{out:?}"
        );
        assert!(driver.pending_clarify.is_some());

        driver.on_event(
            "clarify.settled",
            &json!({
                "session_id": "s1",
                "clarify_id": "q1",
                "reason": "answered",
                "detail": "测试"
            }),
            &mut out,
        );
        assert!(driver.pending_clarify.is_none());
        assert!(
            out.iter().any(|line| line.contains("已回答：测试")),
            "{out:?}"
        );
    }

    #[test]
    fn clip_text_counts_chars_not_bytes() {
        let text = "中".repeat(10);
        let clipped = clip_text(&text, 3);
        assert!(clipped.starts_with("中中中"), "{clipped}");
        assert!(clipped.ends_with("..."), "{clipped}");
    }
}
