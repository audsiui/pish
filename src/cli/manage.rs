use super::*;

use super::args::ConfigCmd;
use super::args::SessionsCmd;
use super::session_view::history_lines;
use super::stream::format_sessions;
pub(crate) fn config_cmd(paths: &PishPaths, cmd: ConfigCmd) -> Result<()> {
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

pub(crate) fn sessions_cmd(paths: &PishPaths, rt: &Runtime, cmd: SessionsCmd) -> Result<()> {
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
