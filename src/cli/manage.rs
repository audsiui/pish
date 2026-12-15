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
            let added = Config::complete(paths)?;
            if added.is_empty() {
                println!(
                    "配置文件已包含当前版本全部配置项: {}",
                    paths.config.display()
                );
            } else {
                println!(
                    "已补全 {} 项配置（保留已有值）: {}",
                    added.len(),
                    added.join(", ")
                );
                println!("配置文件: {}", paths.config.display());
            }
        }
    }
    Ok(())
}
