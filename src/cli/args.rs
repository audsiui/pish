use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(name = "pish", version, about = "pish - 个人 AI agent")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// 在前台运行守护进程
    Daemon,
    /// 交互式写入配置
    Setup,
    /// 显示 daemon、服务和更新状态
    Status {
        /// 以 JSON 输出（供脚本使用）
        #[arg(long)]
        json: bool,
    },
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
    #[command(name = "__handoff-helper", hide = true)]
    HandoffHelper {
        #[arg(long)]
        pid: u32,
    },
}

#[derive(Subcommand, Debug)]
pub enum ConfigCmd {
    Get {
        key: String,
    },
    Set {
        key: String,
        value: String,
    },
    /// 把 config.json 补全为当前版本的全部配置项（保留已设置的值）
    Complete,
}
