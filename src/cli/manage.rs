use super::*;

use super::args::ConfigCmd;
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
            config.set_with_paths(paths, &key, &value)?;
            config.save(paths)?;
            println!("已更新 {key}");
        }
        ConfigCmd::Complete => {
            let config = Config::load_raw(paths)?;
            config.save(paths)?;
            println!("已补全配置文件: {}", paths.config.display());
        }
    }
    Ok(())
}
