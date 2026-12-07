use anyhow::{Result, bail};
use tokio::runtime::Runtime;

use crate::config::Config;
use crate::paths::PishPaths;
use crate::service;

pub fn run(paths: &PishPaths, rt: &Runtime) -> Result<()> {
    let mut errors = 0usize;
    let mut warnings = 0usize;

    println!("pish doctor");
    println!("home: {}", paths.home.display());
    if let Ok(exe) = std::env::current_exe() {
        println!("exe: {}", exe.display());
    }
    println!();

    if paths.config.exists() {
        ok(format!("配置文件存在: {}", paths.config.display()));
    } else {
        fail(
            &mut errors,
            format!("配置文件不存在: {}", paths.config.display()),
        );
    }

    match Config::load(paths) {
        Ok(config) => {
            ok("配置完整");
            println!("  api_base: {}", config.api_base);
            println!("  model: {}", config.model);
            if config.workspace.is_dir() {
                ok(format!("workspace 存在: {}", config.workspace.display()));
            } else {
                fail(
                    &mut errors,
                    format!("workspace 不存在: {}", config.workspace.display()),
                );
            }
            if config.telegram.bot_token.trim().is_empty() {
                warn(&mut warnings, "Telegram 未启用");
            } else if config.telegram.allowed_user_id.is_none() {
                warn(
                    &mut warnings,
                    "Telegram token 已设置，但缺少 telegram.allowed_user_id；在 Telegram 私聊发送 /id 获取",
                );
            } else {
                ok("Telegram 配置完整");
            }
            if config.update_repo.is_some() {
                ok("update_repo 已配置");
            } else {
                warn(
                    &mut warnings,
                    "update_repo 未配置；pish update 和自动更新检查不可用",
                );
            }
        }
        Err(err) => {
            fail(&mut errors, format!("配置加载失败: {err:#}"));
        }
    }

    let status = service::status(paths);
    if !status.installed {
        fail(
            &mut errors,
            "自动启动未配置；用 root 运行 pish setup（Linux 安装系统级 systemd 服务）",
        );
    } else if !status.path.exists() {
        fail(
            &mut errors,
            format!("自动启动文件不存在: {}", status.path.display()),
        );
    } else {
        ok(format!("自动启动已配置: {}", status.path.display()));
        #[cfg(target_os = "linux")]
        {
            if systemd_enabled() {
                ok("systemd 服务已启用");
            } else {
                fail(&mut errors, "systemd 服务未启用");
            }
        }
    }

    if service::is_running(paths, rt) {
        ok("daemon 正在运行");
    } else {
        warn(&mut warnings, "daemon 未运行；运行 pish start");
    }

    println!();
    if errors > 0 {
        bail!("doctor 发现 {errors} 个问题（{warnings} 个警告）");
    }
    println!("doctor 检查完成：0 个问题，{warnings} 个警告");
    Ok(())
}

fn ok(message: impl AsRef<str>) {
    println!("[ok] {}", message.as_ref());
}

fn warn(warnings: &mut usize, message: impl AsRef<str>) {
    *warnings += 1;
    println!("[!] {}", message.as_ref());
}

fn fail(errors: &mut usize, message: impl AsRef<str>) {
    *errors += 1;
    println!("[x] {}", message.as_ref());
}

#[cfg(target_os = "linux")]
fn systemd_enabled() -> bool {
    std::process::Command::new("systemctl")
        .args(["is-enabled", "pish.service"])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}
