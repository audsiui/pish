use super::*;

pub(crate) fn status(paths: &PishPaths, rt: &Runtime, json: bool) -> Result<()> {
    let service = crate::service::status(paths);
    match rt.block_on(IpcClient::connect(paths)) {
        Ok(mut client) => {
            let mut info = rt.block_on(client.call("runtime.describe", json!({})))?;
            if json {
                info["service"] = serde_json::to_value(&service)?;
                println!("{}", serde_json::to_string_pretty(&info)?);
            } else {
                let report: crate::report::RuntimeReport =
                    serde_json::from_value(info).context("解析 daemon 状态失败")?;
                print_status_human(&report, &service);
            }
            Ok(())
        }
        Err(err) => {
            if json {
                let payload = json!({
                    "daemon": {"running": false, "error": format!("{err:#}")},
                    "service": serde_json::to_value(&service)?,
                });
                println!("{}", serde_json::to_string_pretty(&payload)?);
            } else {
                // `IpcClient::connect` only puts this context on the socket
                // connect; auth and token failures keep their own context.
                if err.to_string().contains("连接 pish daemon 失败") {
                    println!("pish daemon 未运行。");
                } else {
                    println!("pish daemon 连接失败。");
                }
                println!("原因: {err:#}");
                print_service(&service);
            }
            Ok(())
        }
    }
}

fn print_status_human(
    report: &crate::report::RuntimeReport,
    service: &crate::service::ServiceStatus,
) {
    println!("pish {}", report.version);
    println!("home: {}", report.home.display());
    println!("workspace: {}", report.workspace.display());
    println!("daemon: 运行中 (pid {})", report.pid);
    println!(
        "model: {} (reasoning: {})",
        report.model,
        report.reasoning_effort.as_deref().unwrap_or("auto")
    );
    print_telegram(report);
    println!(
        "sessions: {}   usage: {} tokens (${:.4})",
        report.sessions.max(0),
        crate::report::thousands(report.usage.total_tokens.max(0) as u64),
        report.usage.estimated_cost_usd
    );
    print_update(&report.update);
    print_service(service);
}

fn print_telegram(report: &crate::report::RuntimeReport) {
    if !report.telegram {
        println!("telegram: 未启用");
        return;
    }
    let state = match report.telegram_health.state.as_str() {
        "starting" => "启动中",
        "running" => "运行中",
        "stopped" => "已停止",
        "error" => "异常",
        other => other,
    };
    let user = report
        .telegram_allowed_user
        .map(|id| format!("，用户 {id}"))
        .unwrap_or_default();
    match report.telegram_health.error.as_deref() {
        Some(error) => println!("telegram: {state}（{error}）{user}"),
        None => println!("telegram: {state}{user}"),
    }
}

fn print_update(update: &crate::update::UpdateInfo) {
    if update.available {
        match update.latest_version.as_deref() {
            Some(latest) => {
                println!("update: 可更新到 {latest}");
                if let Some(url) = update.release_url.as_deref() {
                    println!("        {url}");
                }
            }
            None => println!("update: 有新版本"),
        }
    } else if let Some(error) = update.error.as_deref() {
        println!("update: 检查失败: {error}");
    } else if update.current_version.trim().is_empty() {
        println!("update: 已是最新");
    } else {
        println!("update: 已是最新（{}）", update.current_version);
    }
}

fn print_service(service: &crate::service::ServiceStatus) {
    if service.installed {
        println!("service: 已安装（{}）", service.path.display());
    } else {
        println!("service: 未安装");
    }
}

pub(crate) fn start(paths: &PishPaths, rt: &Runtime) -> Result<()> {
    let was_running = crate::service::is_running(paths, rt);
    log::info!(
        "CLI 启动 daemon: 主目录={} 原本运行={was_running}",
        paths.home.display()
    );
    crate::service::start(paths, rt)?;
    if was_running {
        println!("pish daemon 已在运行。");
    } else {
        println!("pish daemon 已启动。");
    }
    Ok(())
}

pub(crate) fn stop(paths: &PishPaths, rt: &Runtime) -> Result<()> {
    log::info!("CLI 停止 daemon: 主目录={}", paths.home.display());
    crate::service::stop(paths, rt)?;
    println!("已停止 pish daemon。");
    Ok(())
}

pub(crate) fn restart(paths: &PishPaths, rt: &Runtime) -> Result<()> {
    log::info!("CLI 重启 daemon: 主目录={}", paths.home.display());
    crate::service::restart(paths, rt)?;
    println!("pish daemon 已重启。");
    Ok(())
}

pub(crate) fn update(paths: &PishPaths, rt: &Runtime, check_only: bool, force: bool) -> Result<()> {
    let added = Config::complete(paths)?;
    if !added.is_empty() {
        println!("已自动补全配置项: {}", added.join(", "));
    }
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

    crate::update::ensure_managed_install(force).context("拒绝从开发构建更新")?;
    log::info!("CLI 更新: 仓库={repo} 仅检查={check_only} 强制={force}");
    let was_running = crate::service::is_running(paths, rt);
    if was_running && !force {
        let busy = busy_sessions(paths, rt).context("查询忙碌会话失败")?;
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
                log::info!("CLI 更新已完成: 版本={version}");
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

pub(crate) fn busy_sessions(paths: &PishPaths, rt: &Runtime) -> Result<Vec<String>> {
    rt.block_on(async {
        let mut client = IpcClient::connect(paths)
            .await
            .context("连接 daemon 失败")?;
        let info = client
            .call("runtime.busy", json!({}))
            .await
            .context("查询 daemon 忙碌会话失败")?;
        Ok(info["sessions"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default())
    })
}
