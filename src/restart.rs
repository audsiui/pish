use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;

use crate::config::Config;
use crate::paths::{self, PishPaths};
use crate::service;

const RESTART_NOTIFY_FILE: &str = "restart-notify.json";
const PARENT_EXIT_TIMEOUT: Duration = Duration::from_secs(60);
const START_ATTEMPTS: usize = 3;
const STABILITY_WINDOW: Duration = Duration::from_secs(5);
const TELEGRAM_HEALTH_TIMEOUT: Duration = Duration::from_secs(5);
const TELEGRAM_SEND_TIMEOUT: Duration = Duration::from_secs(10);
const TELEGRAM_SEND_ATTEMPTS: usize = 3;

#[derive(Debug, Serialize, Deserialize)]
struct RestartNotify {
    chat_id: i64,
    /// 新配置的 token；为空表示新配置未启用 Telegram。
    bot_token: String,
    /// 旧配置 token，仅当与新 token 不同且非空时存在。
    #[serde(default)]
    fallback_bot_token: Option<String>,
    /// 新配置是否启用 Telegram（token 非空且 allowed_user_id 存在）。
    expect_telegram: bool,
    /// 新配置的 allowed_user_id 是否仍包含当前 chat。
    chat_allowed: bool,
}

#[derive(Debug)]
pub(crate) struct RestartRequest {
    notify: Option<RestartNotify>,
}

/// 停机前预检新配置。返回 `Err` 时调用方必须继续运行旧 daemon。
pub(crate) fn prepare(
    paths: &PishPaths,
    current: &Config,
    chat_id: Option<i64>,
    force: bool,
) -> Result<RestartRequest> {
    let next = Config::load(paths)?;
    let Some(chat) = chat_id else {
        return Ok(RestartRequest { notify: None });
    };
    let chat_u64 = u64::try_from(chat).context("chat_id 必须为正数")?;
    let expect_telegram = next.telegram.enabled();
    let chat_allowed = next.telegram.allowed_user_id == Some(chat_u64);
    if !force {
        if !expect_telegram {
            bail!(
                "新配置未启用 Telegram（bot_token 为空或 allowed_user_id 为空）；重启后当前聊天会失联。如确定，用 /restart force"
            );
        }
        if next.telegram.bot_token.trim() != current.telegram.bot_token.trim() {
            bail!(
                "新配置更换了 Telegram bot_token；重启后当前聊天会失联。如确定，用 /restart force"
            );
        }
        if !chat_allowed {
            bail!(
                "新配置的 telegram.allowed_user_id 不再是当前聊天；重启后将不再响应。如确定，用 /restart force"
            );
        }
    }
    let next_token = next.telegram.bot_token.trim().to_string();
    let current_token = current.telegram.bot_token.trim().to_string();
    let fallback =
        (!current_token.is_empty() && current_token != next_token).then_some(current_token);
    let notify = if next_token.is_empty() && fallback.is_none() {
        None
    } else {
        Some(RestartNotify {
            chat_id: chat,
            bot_token: next_token,
            fallback_bot_token: fallback,
            expect_telegram,
            chat_allowed,
        })
    };
    Ok(RestartRequest { notify })
}

/// 写通知凭据并启动 detached helper；调用方随后停止 daemon。
pub(crate) fn launch(paths: &PishPaths, request: RestartRequest) -> Result<()> {
    let notify_path = notify_path(paths);
    if let Some(spec) = request.notify {
        let bytes = serde_json::to_vec(&spec)?;
        paths::write_private(&notify_path, &bytes).context("写入重启通知凭据失败")?;
    } else {
        let _ = std::fs::remove_file(&notify_path);
    }
    match spawn_helper(paths, std::process::id()) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&notify_path);
            Err(err)
        }
    }
}

fn helper_command(paths: &PishPaths, parent_pid: u32) -> Result<Command> {
    let exe = current_exe_for_restart()?;
    let mut command = Command::new(exe);
    command
        .arg("__restart-helper")
        .arg("--pid")
        .arg(parent_pid.to_string())
        .env("PISH_HOME", &paths.home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

#[cfg(windows)]
fn spawn_helper(paths: &PishPaths, parent_pid: u32) -> Result<()> {
    use std::os::windows::process::CommandExt;

    // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB
    const FLAGS: u32 = 0x0000_0008 | 0x0000_0200 | 0x0100_0000;

    let mut command = helper_command(paths, parent_pid)?;
    command.creation_flags(FLAGS);
    match command.spawn() {
        Ok(_) => Ok(()),
        // ERROR_ACCESS_DENIED：当前 Job 不允许 breakaway，退回不带 breakaway 的 flags。
        Err(err) if err.raw_os_error() == Some(5) => {
            let mut retry = helper_command(paths, parent_pid)?;
            retry.creation_flags(0x0000_0008 | 0x0000_0200);
            retry
                .spawn()
                .context("启动重启 helper 失败（已回退 breakaway）")?;
            Ok(())
        }
        Err(err) => Err(err).context("启动重启 helper 失败"),
    }
}

#[cfg(target_os = "linux")]
fn spawn_helper(paths: &PishPaths, parent_pid: u32) -> Result<()> {
    if service::installed(paths) {
        return spawn_helper_systemd(paths, parent_pid);
    }
    use std::os::unix::process::CommandExt;

    let mut command = helper_command(paths, parent_pid)?;
    command.process_group(0);
    command.spawn().context("启动重启 helper 失败")?;
    Ok(())
}

/// The `systemd-run` argv for the restart helper.
///
/// Deliberately OS independent so the scope it asks for is testable on any host:
/// without `--scope`/`--collect` the helper would die with the daemon's own unit
/// and the restart would never complete.
#[cfg(any(target_os = "linux", test))]
fn systemd_run_argv(
    exe: &std::path::Path,
    home: &std::path::Path,
    parent_pid: u32,
    unit: &str,
) -> Vec<std::ffi::OsString> {
    let mut argv: Vec<std::ffi::OsString> = [
        "--quiet".into(),
        "--collect".into(),
        "--unit".into(),
        unit.into(),
        format!("--setenv=PISH_HOME={}", home.display()).into(),
        "--".into(),
        exe.as_os_str().to_os_string(),
        "__restart-helper".into(),
        "--pid".into(),
        parent_pid.to_string().into(),
    ]
    .to_vec();
    argv.insert(0, "systemd-run".into());
    argv
}

#[cfg(target_os = "linux")]
fn spawn_helper_systemd(paths: &PishPaths, parent_pid: u32) -> Result<()> {
    let exe = current_exe_for_restart()?;
    let unit = format!("pish-restart-{}", uuid::Uuid::new_v4().simple());
    let argv = systemd_run_argv(&exe, &paths.home, parent_pid, &unit);
    let output = Command::new(&argv[0])
        .args(&argv[1..])
        .output()
        .context("执行 systemd-run 失败")?;
    if !output.status.success() {
        bail!(
            "systemd-run 启动重启 helper 失败: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    log::info!("restart helper started via systemd-run ({unit})");
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux")))]
fn spawn_helper(_paths: &PishPaths, _parent_pid: u32) -> Result<()> {
    bail!("当前系统不支持自动重启 daemon")
}

fn current_exe_for_restart() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("无法定位 pish 可执行文件")?;
    #[cfg(target_os = "linux")]
    {
        if !exe.exists() {
            let text = exe.to_string_lossy();
            if let Some(stripped) = text.strip_suffix(" (deleted)") {
                let candidate = PathBuf::from(stripped);
                if candidate.exists() {
                    return Ok(candidate);
                }
            }
        }
    }
    Ok(exe)
}

/// `__restart-helper` 的入口：等旧进程退出、拉起新 daemon、把结果发给用户。
pub(crate) fn run_helper(paths: &PishPaths, rt: &Runtime, parent_pid: u32) -> Result<()> {
    let notify = read_notify(paths);
    let outcome = restart_core(paths, rt, parent_pid, notify.as_ref());
    let text = render_outcome(&outcome, notify.as_ref());
    if let Some(spec) = notify.as_ref() {
        send_telegram(rt, spec, &text);
    }
    log::info!("restart helper: {text}");
    Ok(())
}

enum Outcome {
    Cancelled(String),
    Restarted { warning: Option<String> },
    Failed(String),
}

fn restart_core(
    paths: &PishPaths,
    rt: &Runtime,
    parent_pid: u32,
    notify: Option<&RestartNotify>,
) -> Outcome {
    if !wait_for_exit(parent_pid, PARENT_EXIT_TIMEOUT) {
        return Outcome::Cancelled(format!(
            "旧 daemon（PID {parent_pid}）在 60 秒内没有退出，未启动第二个实例"
        ));
    }
    // 让 IPC/socket/Telegram 连接落定。
    std::thread::sleep(Duration::from_millis(500));

    let mut last_error: Option<String> = None;
    for attempt in 0..START_ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(attempt as u64));
        }
        match service::start(paths, rt) {
            Ok(()) => {
                if !stability_ok(paths, rt) {
                    last_error = Some("新 daemon 启动后 5 秒内退出".to_string());
                    continue;
                }
                let warning = telegram_check(paths, rt, notify);
                return Outcome::Restarted { warning };
            }
            Err(err) => last_error = Some(format!("{err:#}")),
        }
    }
    std::thread::sleep(Duration::from_secs(2));
    if service::is_running(paths, rt) {
        return Outcome::Restarted { warning: None };
    }
    Outcome::Failed(last_error.unwrap_or_else(|| "未知错误".to_string()))
}

fn stability_ok(paths: &PishPaths, rt: &Runtime) -> bool {
    let deadline = Instant::now() + STABILITY_WINDOW;
    while Instant::now() < deadline {
        if !service::is_running(paths, rt) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    service::is_running(paths, rt)
}

fn telegram_check(
    paths: &PishPaths,
    rt: &Runtime,
    notify: Option<&RestartNotify>,
) -> Option<String> {
    let spec = notify?;
    if !spec.expect_telegram || !spec.chat_allowed {
        return None;
    }
    let deadline = Instant::now() + TELEGRAM_HEALTH_TIMEOUT;
    let mut last_state = "unknown".to_string();
    while Instant::now() < deadline {
        let Some(info) = service::probe(paths, rt) else {
            return Some("daemon 在 Telegram 健康检查时失去响应".to_string());
        };
        if info["telegram"] != Value::Bool(true) {
            return Some("新配置未启用 Telegram".to_string());
        }
        let health = &info["telegram_health"];
        let state = health["state"].as_str().unwrap_or("unknown").to_string();
        last_state = state.clone();
        match state.as_str() {
            "error" => {
                return Some(format!(
                    "Telegram 适配器报错：{}",
                    health["error"].as_str().unwrap_or("未知错误")
                ));
            }
            "running" => {
                std::thread::sleep(Duration::from_secs(1));
                match service::probe(paths, rt) {
                    Some(info) if info["telegram_health"]["state"] == "running" => return None,
                    Some(_) => {}
                    None => {
                        return Some("daemon 在 Telegram 健康检查时失去响应".to_string());
                    }
                }
            }
            _ => std::thread::sleep(Duration::from_millis(250)),
        }
    }
    Some(format!(
        "Telegram 适配器未在 5 秒内就绪（最后状态: {last_state}）"
    ))
}

fn render_outcome(outcome: &Outcome, notify: Option<&RestartNotify>) -> String {
    match outcome {
        Outcome::Cancelled(reason) => {
            format!("⚠️ pish 重启已取消：{reason}。未启动第二个实例。")
        }
        Outcome::Restarted {
            warning: Some(warning),
        } => format!(
            "⚠️ pish daemon 已启动，但 {warning}。\n请运行 `pish status` 或 `pish logs` 检查。"
        ),
        Outcome::Restarted { warning: None } => match notify {
            None => "♻️ pish daemon 已重启完成。".to_string(),
            Some(spec) if !spec.expect_telegram => {
                "♻️ pish daemon 已重启完成；新配置未启用 Telegram。".to_string()
            }
            Some(spec) if !spec.chat_allowed => {
                "♻️ pish daemon 已重启完成；但新配置的 Telegram 白名单不包含本聊天，之后不会再响应。"
                    .to_string()
            }
            Some(_) => "♻️ pish daemon 已重启完成。".to_string(),
        },
        Outcome::Failed(err) => format!(
            "⚠️ pish daemon 重启失败：{err}\n\n旧进程已退出，当前 Telegram 暂时无人响应。\n请到电脑上运行 `pish restart`，或 `pish logs` 查看原因。"
        ),
    }
}

/// Telegram 与 IPC 共用的忙碌摘要。
pub(crate) fn format_busy(ids: &[String]) -> String {
    let shown = ids.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
    let suffix = if ids.len() > 3 { " 等" } else { "" };
    format!("有 {} 个会话正在运行：{shown}{suffix}", ids.len())
}

fn notify_path(paths: &PishPaths) -> PathBuf {
    paths.home.join(RESTART_NOTIFY_FILE)
}

fn read_notify(paths: &PishPaths) -> Option<RestartNotify> {
    let path = notify_path(paths);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            log::warn!("读取重启通知凭据失败: {err:#}");
            return None;
        }
    };
    let _ = std::fs::remove_file(&path);
    match serde_json::from_str(&text) {
        Ok(spec) => Some(spec),
        Err(err) => {
            log::warn!("解析重启通知凭据失败: {err:#}");
            None
        }
    }
}

fn send_telegram(rt: &Runtime, spec: &RestartNotify, text: &str) {
    use teloxide::prelude::Requester;

    let text = truncate_chars(text, 3500);
    let mut tokens: Vec<&str> = Vec::new();
    let primary = spec.bot_token.trim();
    if !primary.is_empty() {
        tokens.push(primary);
    }
    if let Some(fallback) = spec.fallback_bot_token.as_deref() {
        let fallback = fallback.trim();
        if !fallback.is_empty() && !tokens.contains(&fallback) {
            tokens.push(fallback);
        }
    }
    if tokens.is_empty() {
        log::warn!("重启结果没有可用的 Telegram token，仅写入日志");
        return;
    }
    rt.block_on(async {
        for token in tokens {
            let bot = teloxide::Bot::new(token);
            for attempt in 1..=TELEGRAM_SEND_ATTEMPTS {
                match tokio::time::timeout(
                    TELEGRAM_SEND_TIMEOUT,
                    bot.send_message(teloxide::types::ChatId(spec.chat_id), text.as_str()),
                )
                .await
                {
                    Ok(Ok(_)) => return,
                    Ok(Err(err)) => log::warn!("重启结果发送失败（第 {attempt} 次）: {err:#}"),
                    Err(_) => log::warn!("重启结果发送超时（第 {attempt} 次）"),
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    });
    log::warn!("重启结果发送失败；请查看 pish logs");
}

fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn wait_for_exit(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !process_alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    !process_alive(pid)
}

#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    let filter = format!("PID eq {pid}");
    let output = Command::new("tasklist")
        .args(["/FI", filter.as_str(), "/FO", "CSV", "/NH"])
        .output();
    let Ok(output) = output else {
        return true;
    };
    if !output.status.success() {
        return true;
    }
    String::from_utf8_lossy(&output.stdout).lines().any(|line| {
        line.split(',')
            .nth(1)
            .map(|field| field.trim().trim_matches('"') == pid.to_string())
            .unwrap_or(false)
    })
}

#[cfg(target_os = "linux")]
fn process_alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn process_alive(_pid: u32) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TelegramConfig;
    use std::path::Path;

    fn temp_paths() -> (PathBuf, PishPaths) {
        let dir = std::env::temp_dir().join(format!("pish-restart-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = PishPaths {
            home: dir.clone(),
            config: dir.join("config.json"),
            db: dir.join("state.db"),
            lock: dir.join("pish.lock"),
            socket: dir.join("pish.sock"),
            logs: dir.join("logs"),
            memories: dir.join("memories"),
            skills: dir.join("skills"),
            attachments: dir.join("attachments"),
        };
        (dir, paths)
    }

    fn valid_config(dir: &Path) -> Config {
        Config {
            api_base: "http://127.0.0.1:1/v1".to_string(),
            api_key: "test".to_string(),
            model: "m".to_string(),
            workspace: dir.join("ws"),
            telegram: TelegramConfig {
                bot_token: "old-token".to_string(),
                allowed_user_id: Some(123),
                ..Default::default()
            },
            ..Config::default()
        }
    }

    #[test]
    fn prepare_accepts_matching_telegram_config() {
        let (dir, paths) = temp_paths();
        let config = valid_config(&dir);
        config.save(&paths).unwrap();
        let request = prepare(&paths, &config, Some(123), false).unwrap();
        let spec = request.notify.expect("notify spec");
        assert_eq!(spec.chat_id, 123);
        assert_eq!(spec.bot_token, "old-token");
        assert_eq!(spec.fallback_bot_token, None);
        assert!(spec.expect_telegram);
        assert!(spec.chat_allowed);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn prepare_rejects_invalid_json() {
        let (dir, paths) = temp_paths();
        std::fs::write(&paths.config, b"{").unwrap();
        let config = valid_config(&dir);
        let err = prepare(&paths, &config, Some(123), false).unwrap_err();
        assert!(
            err.to_string().contains("解析配置文件失败"),
            "unexpected error: {err:#}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn prepare_rejects_telegram_identity_change_without_force() {
        let (dir, paths) = temp_paths();
        let current = valid_config(&dir);
        let next = Config {
            telegram: TelegramConfig {
                bot_token: "old-token".to_string(),
                allowed_user_id: Some(999),
                ..Default::default()
            },
            ..valid_config(&dir)
        };
        next.save(&paths).unwrap();
        let err = prepare(&paths, &current, Some(123), false).unwrap_err();
        assert!(
            err.to_string().contains("allowed_user_id"),
            "unexpected error: {err:#}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn prepare_force_keeps_old_token_as_fallback() {
        let (dir, paths) = temp_paths();
        let current = valid_config(&dir);
        let next = Config {
            telegram: TelegramConfig {
                bot_token: "new-token".to_string(),
                allowed_user_id: Some(123),
                ..Default::default()
            },
            ..valid_config(&dir)
        };
        next.save(&paths).unwrap();
        let request = prepare(&paths, &current, Some(123), true).unwrap();
        let spec = request.notify.expect("notify spec");
        assert_eq!(spec.bot_token, "new-token");
        assert_eq!(spec.fallback_bot_token, Some("old-token".to_string()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn format_busy_shows_at_most_three_ids() {
        let ids = ["a", "b", "c", "d"].map(ToString::to_string).to_vec();
        assert_eq!(format_busy(&ids), "有 4 个会话正在运行：a, b, c 等");
    }

    #[test]
    fn truncate_chars_respects_char_boundaries() {
        assert_eq!(truncate_chars("你好abc", 2), "你好");
    }

    #[test]
    fn restart_helper_runs_in_its_own_systemd_scope() {
        let argv = systemd_run_argv(
            std::path::Path::new("/usr/local/bin/pish"),
            std::path::Path::new("/home/u/.pish"),
            4242,
            "pish-restart-unit",
        );
        let argv = argv
            .iter()
            .map(|arg| arg.to_string_lossy().to_string())
            .collect::<Vec<_>>();
        assert_eq!(argv[0], "systemd-run");
        // `--collect` + `--unit` are what keep the helper alive after the
        // daemon's own unit stops.
        assert!(argv.contains(&"--quiet".to_string()), "{argv:?}");
        assert!(argv.contains(&"--collect".to_string()), "{argv:?}");
        assert!(argv.iter().any(|arg| arg == "--unit"), "{argv:?}");
        assert!(
            argv.iter().any(|arg| arg == "pish-restart-unit"),
            "{argv:?}"
        );
        assert!(
            argv.iter()
                .any(|arg| arg == "--setenv=PISH_HOME=/home/u/.pish"),
            "{argv:?}"
        );
        let separator = argv
            .iter()
            .position(|arg| arg == "--")
            .expect("argv separator");
        assert_eq!(argv[separator + 1], "/usr/local/bin/pish");
        assert_eq!(argv[separator + 2], "__restart-helper");
        assert_eq!(argv.last().map(String::as_str), Some("4242"));
    }

    #[test]
    fn current_exe_for_restart_exists() {
        assert!(current_exe_for_restart().unwrap().exists());
    }

    #[test]
    fn wait_for_exit_returns_true_for_exited_child() {
        #[cfg(windows)]
        let mut child = Command::new("cmd")
            .args(["/C", "exit", "0"])
            .spawn()
            .unwrap();
        #[cfg(target_os = "linux")]
        let mut child = Command::new("sh").args(["-c", "exit 0"]).spawn().unwrap();
        #[cfg(not(any(windows, target_os = "linux")))]
        let mut child = Command::new("true").spawn().unwrap();
        let pid = child.id();
        assert!(wait_for_exit(pid, Duration::from_secs(5)));
        let _ = child.wait();
    }

    #[test]
    fn process_alive_is_true_for_current_process() {
        assert!(process_alive(std::process::id()));
    }
}
