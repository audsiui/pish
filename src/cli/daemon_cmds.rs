use super::*;

use super::session_view::fetch_messages;
use super::session_view::init_session;
use super::stream::submit_and_stream;
pub(crate) fn status(paths: &PishPaths, rt: &Runtime) -> Result<()> {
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

pub(crate) fn start(paths: &PishPaths, rt: &Runtime) -> Result<()> {
    let was_running = crate::service::is_running(paths, rt);
    crate::service::start(paths, rt)?;
    if was_running {
        println!("pish daemon 已在运行。");
    } else {
        println!("pish daemon 已启动。");
    }
    Ok(())
}

pub(crate) fn stop(paths: &PishPaths, rt: &Runtime) -> Result<()> {
    crate::service::stop(paths, rt)?;
    println!("已停止 pish daemon。");
    Ok(())
}

pub(crate) fn restart(paths: &PishPaths, rt: &Runtime) -> Result<()> {
    crate::service::restart(paths, rt)?;
    println!("pish daemon 已重启。");
    Ok(())
}

pub(crate) fn update(paths: &PishPaths, rt: &Runtime, check_only: bool, force: bool) -> Result<()> {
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

pub(crate) fn busy_sessions(paths: &PishPaths, rt: &Runtime) -> Vec<String> {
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

pub(crate) fn daemon_call(
    paths: &PishPaths,
    rt: &Runtime,
    method: &str,
    params: Value,
) -> Result<Value> {
    let mut client = rt
        .block_on(IpcClient::connect(paths))
        .context("daemon 未运行，无法执行该操作")?;
    rt.block_on(client.call(method, params))
}

pub(crate) async fn headless(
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
