mod args;
mod daemon_cmds;
mod logs;
mod manage;
mod setup;

use daemon_cmds::restart;
use daemon_cmds::start;
use daemon_cmds::status;
use daemon_cmds::stop;
use daemon_cmds::update;
use logs::logs;
use manage::config_cmd;
use setup::setup;
#[cfg(test)]
mod tests;

use anyhow::{Context, Result, bail};
use clap::CommandFactory;
use serde_json::json;
use std::io::{self, IsTerminal, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use tokio::runtime::Runtime;

use dialoguer::Select;

use crate::config::{Config, expand_tilde};
use crate::ipc::IpcClient;
use crate::paths::PishPaths;
use crate::reasoning::ReasoningLevel;

pub(crate) use args::*;

pub fn run(cli: Cli, paths: PishPaths, rt: &Runtime) -> Result<()> {
    match cli.command {
        Some(Command::Setup) => setup(&paths, rt),
        Some(Command::Daemon) => {
            let config = Config::load(&paths)?;
            rt.block_on(crate::daemon::run(paths, config))
        }
        Some(Command::Status { json }) => status(&paths, rt, json),
        Some(Command::Logs { follow }) => logs(&paths, follow),
        Some(Command::Start) => start(&paths, rt),
        Some(Command::Stop) => stop(&paths, rt),
        Some(Command::Restart) => restart(&paths, rt),
        Some(Command::Doctor) => crate::doctor::run(&paths, rt),
        Some(Command::HandoffHelper { pid }) => crate::handoff::run_helper(&paths, rt, pid),
        Some(Command::Update { check, force }) => update(&paths, rt, check, force),
        Some(Command::Config { cmd }) => config_cmd(&paths, cmd),
        None => {
            let mut command = Cli::command();
            command.print_help().context("打印帮助失败")?;
            println!();
            Ok(())
        }
    }
}
