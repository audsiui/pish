use clap::{Parser, Subcommand};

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
