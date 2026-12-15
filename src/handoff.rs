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

const HANDOFF_FILE: &str = "handoff.json";
const PARENT_EXIT_TIMEOUT: Duration = Duration::from_secs(60);
const START_ATTEMPTS: usize = 3;
const STABILITY_WINDOW: Duration = Duration::from_secs(5);
const TELEGRAM_HEALTH_TIMEOUT: Duration = Duration::from_secs(5);
const TELEGRAM_SEND_TIMEOUT: Duration = Duration::from_secs(10);
const TELEGRAM_SEND_ATTEMPTS: usize = 3;

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct HandoffNotify {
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

/// helper 退出后要做的事。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum HandoffAction {
    Restart,
    Update,
}

impl HandoffAction {
    fn verb(self) -> &'static str {
        match self {
            HandoffAction::Restart => "重启",
            HandoffAction::Update => "更新",
        }
    }

    fn command(self) -> &'static str {
        match self {
            HandoffAction::Restart => "restart",
            HandoffAction::Update => "update",
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct HandoffRequest {
    pub(crate) action: HandoffAction,
    #[serde(default)]
    pub(crate) force: bool,
    /// `Update` 的 update_repo；其他动作忽略。
    #[serde(default)]
    pub(crate) repo: Option<String>,
    pub(crate) notify: Option<HandoffNotify>,
}

/// 停机前预检新配置。返回 `Err` 时调用方必须继续运行旧 daemon。
pub(crate) fn prepare(
    paths: &PishPaths,
    current: &Config,
    chat_id: Option<i64>,
    force: bool,
    action: HandoffAction,
    repo: Option<String>,
) -> Result<HandoffRequest> {
    let next = Config::load(paths)?;
    let Some(chat) = chat_id else {
        return Ok(HandoffRequest {
            action,
            force,
            repo,
            notify: None,
        });
    };
    let chat_u64 = u64::try_from(chat).context("chat_id 必须为正数")?;
    let expect_telegram = next.telegram.enabled();
    let chat_allowed = next.telegram.allowed_user_id == Some(chat_u64);
    if !force {
        let verb = action.verb();
        let command = action.command();
        if !expect_telegram {
            bail!(
                "新配置未启用 Telegram（bot_token 为空或 allowed_user_id 为空）；{verb}后当前聊天会失联。如确定，用 /{command} force"
            );
        }
        if next.telegram.bot_token.trim() != current.telegram.bot_token.trim() {
            bail!(
                "新配置更换了 Telegram bot_token；{verb}后当前聊天会失联。如确定，用 /{command} force"
            );
        }
        if !chat_allowed {
            bail!(
                "新配置的 telegram.allowed_user_id 不再是当前聊天；{verb}后将不再响应。如确定，用 /{command} force"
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
        Some(HandoffNotify {
            chat_id: chat,
            bot_token: next_token,
            fallback_bot_token: fallback,
            expect_telegram,
            chat_allowed,
        })
    };
    Ok(HandoffRequest {
        action,
        force,
        repo,
        notify,
    })
}

/// 写 handoff 载荷并启动 detached helper；调用方随后停止 daemon。
pub(crate) fn launch(paths: &PishPaths, request: HandoffRequest) -> Result<()> {
    let path = handoff_path(paths);
    let bytes = serde_json::to_vec(&request)?;
    paths::write_private(&path, &bytes).context("写入 handoff 文件失败")?;
    match spawn_helper(paths, std::process::id()) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&path);
            Err(err)
        }
    }
}

fn helper_command(paths: &PishPaths, parent_pid: u32) -> Result<Command> {
    let exe = service::current_exe_path()?;
    let mut command = Command::new(exe);
    command
        .arg("__handoff-helper")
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
                .context("启动 handoff helper 失败（已回退 breakaway）")?;
            Ok(())
        }
        Err(err) => Err(err).context("启动 handoff helper 失败"),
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
    command.spawn().context("启动 handoff helper 失败")?;
    Ok(())
}

/// The `systemd-run` argv for the handoff helper.
///
/// Deliberately OS independent so the scope it asks for is testable on any host:
/// without `--scope`/`--collect` the helper would die with the daemon's own unit
/// and the restart/update would never complete.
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
        "__handoff-helper".into(),
        "--pid".into(),
        parent_pid.to_string().into(),
    ]
    .to_vec();
    argv.insert(0, "systemd-run".into());
    argv
}

#[cfg(target_os = "linux")]
fn spawn_helper_systemd(paths: &PishPaths, parent_pid: u32) -> Result<()> {
    let exe = service::current_exe_path()?;
    let unit = format!("pish-handoff-{}", uuid::Uuid::new_v4().simple());
    let argv = systemd_run_argv(&exe, &paths.home, parent_pid, &unit);
    let output = Command::new(&argv[0])
        .args(&argv[1..])
        .output()
        .context("执行 systemd-run 失败")?;
    if !output.status.success() {
        bail!(
            "systemd-run 启动 handoff helper 失败: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    log::info!("handoff helper started via systemd-run ({unit})");
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux")))]
fn spawn_helper(_paths: &PishPaths, _parent_pid: u32) -> Result<()> {
    bail!("当前系统不支持自动拉起 daemon")
}

/// `__handoff-helper` 的入口：等旧进程退出、拉起新 daemon、把结果发给用户。
pub(crate) fn run_helper(paths: &PishPaths, rt: &Runtime, parent_pid: u32) -> Result<()> {
    let request = read_handoff(paths)?;
    let notify = request.notify.as_ref();
    let text = match request.action {
        HandoffAction::Restart => {
            render_restart_outcome(&restart_core(paths, rt, parent_pid, notify), notify)
        }
        HandoffAction::Update => {
            render_update_outcome(&update_core(paths, rt, parent_pid, &request), notify)
        }
    };
    if let Some(spec) = notify {
        send_telegram(rt, spec, &text);
    }
    log::info!("handoff helper: {text}");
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
    notify: Option<&HandoffNotify>,
) -> Outcome {
    if !wait_for_exit(parent_pid, PARENT_EXIT_TIMEOUT) {
        return Outcome::Cancelled(format!("旧 daemon（PID {parent_pid}）在 60 秒内没有退出"));
    }
    // 让 IPC/socket/Telegram 连接落定。
    std::thread::sleep(Duration::from_millis(500));
    match start_daemon_with_checks(paths, rt, notify) {
        Ok(warning) => Outcome::Restarted { warning },
        Err(err) => Outcome::Failed(err),
    }
}

/// 拉起 daemon 并确认它在 5 秒稳定窗口与 Telegram 健康检查里都活着。
fn start_daemon_with_checks(
    paths: &PishPaths,
    rt: &Runtime,
    notify: Option<&HandoffNotify>,
) -> std::result::Result<Option<String>, String> {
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
                return Ok(warning);
            }
            Err(err) => last_error = Some(format!("{err:#}")),
        }
    }
    std::thread::sleep(Duration::from_secs(2));
    if service::is_running(paths, rt) {
        return Ok(None);
    }
    Err(last_error.unwrap_or_else(|| "未知错误".to_string()))
}

enum UpdateOutcome {
    Cancelled(String),
    Updated {
        version: String,
        warning: Option<String>,
    },
    AlreadyLatest {
        version: String,
    },
    InstallFailed {
        error: String,
        restarted: bool,
    },
    StartFailed {
        version: String,
        error: String,
    },
}

/// 旧 daemon 已退出：下载替换二进制，再把它拉起来。
fn update_core(
    paths: &PishPaths,
    rt: &Runtime,
    parent_pid: u32,
    request: &HandoffRequest,
) -> UpdateOutcome {
    if !wait_for_exit(parent_pid, PARENT_EXIT_TIMEOUT) {
        return UpdateOutcome::Cancelled(format!(
            "旧 daemon（PID {parent_pid}）在 60 秒内没有退出"
        ));
    }
    // 让 IPC/socket/Telegram 连接落定。
    std::thread::sleep(Duration::from_millis(500));

    let notify = request.notify.as_ref();
    let Some(repo) = request.repo.as_deref() else {
        let restarted = start_daemon_with_checks(paths, rt, notify).is_ok();
        return UpdateOutcome::InstallFailed {
            error: "handoff 缺少 update_repo".to_string(),
            restarted,
        };
    };
    // `install` 是阻塞调用，只能在 helper 主线程执行，不能塞进 `rt.block_on`。
    match crate::update::install(repo, request.force) {
        Ok(Some(version)) => {
            crate::update::record_installed(paths, &version).ok();
            match start_daemon_with_checks(paths, rt, notify) {
                Ok(warning) => UpdateOutcome::Updated { version, warning },
                Err(error) => UpdateOutcome::StartFailed { version, error },
            }
        }
        Ok(None) => {
            let version = env!("CARGO_PKG_VERSION").to_string();
            match start_daemon_with_checks(paths, rt, notify) {
                Ok(_) => UpdateOutcome::AlreadyLatest { version },
                Err(error) => UpdateOutcome::StartFailed { version, error },
            }
        }
        Err(err) => {
            // 旧二进制未被替换，直接把它拉回来。
            let restarted = start_daemon_with_checks(paths, rt, notify).is_ok();
            UpdateOutcome::InstallFailed {
                error: format!("{err:#}"),
                restarted,
            }
        }
    }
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
    notify: Option<&HandoffNotify>,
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

fn render_restart_outcome(outcome: &Outcome, notify: Option<&HandoffNotify>) -> String {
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

fn render_update_outcome(outcome: &UpdateOutcome, notify: Option<&HandoffNotify>) -> String {
    match outcome {
        UpdateOutcome::Cancelled(reason) => {
            format!(
                "⚠️ pish 更新已取消：{reason}。\n旧 daemon 当时仍在运行；若它随后退出，请到电脑上运行 `pish start`。"
            )
        }
        UpdateOutcome::Updated {
            version,
            warning: Some(warning),
        } => format!(
            "⚠️ pish 已更新到 v{version}，但 {warning}。\n请运行 `pish status` 或 `pish logs` 检查。"
        ),
        UpdateOutcome::Updated {
            version,
            warning: None,
        } => match notify {
            None => format!("⬆️ pish 已更新到 v{version}。"),
            Some(spec) if !spec.expect_telegram => {
                format!("⬆️ pish 已更新到 v{version}；新配置未启用 Telegram。")
            }
            Some(spec) if !spec.chat_allowed => format!(
                "⬆️ pish 已更新到 v{version}；但新配置的 Telegram 白名单不包含本聊天，之后不会再响应。"
            ),
            Some(_) => format!("⬆️ pish 已更新到 v{version}。"),
        },
        UpdateOutcome::AlreadyLatest { version } => {
            format!("pish 已是最新版本 v{version}。")
        }
        UpdateOutcome::InstallFailed {
            error,
            restarted: true,
        } => format!("⚠️ pish 更新失败：{error}\n旧版本已恢复运行。查看 `pish logs`。"),
        UpdateOutcome::InstallFailed {
            error,
            restarted: false,
        } => format!(
            "⚠️ pish 更新失败：{error}\n旧 daemon 也未能自动启动。请到电脑上运行 `pish start`，或 `pish logs` 查看原因。"
        ),
        UpdateOutcome::StartFailed { version, error } => format!(
            "⚠️ pish 已安装 v{version}，但新 daemon 启动失败：{error}\n请到电脑上运行 `pish start` 或 `pish logs` 检查。"
        ),
    }
}

/// Busy summary for Telegram replies.
pub(crate) fn format_busy(ids: &[String]) -> String {
    let shown = ids.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
    let suffix = if ids.len() > 3 { " 等" } else { "" };
    format!("有 {} 个会话正在运行：{shown}{suffix}", ids.len())
}

fn handoff_path(paths: &PishPaths) -> PathBuf {
    paths.home.join(HANDOFF_FILE)
}

fn read_handoff(paths: &PishPaths) -> Result<HandoffRequest> {
    let path = handoff_path(paths);
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("缺少 handoff 文件 {}", path.display()))?;
    let _ = std::fs::remove_file(&path);
    serde_json::from_str(&text)
        .with_context(|| format!("解析 handoff 文件失败: {}", path.display()))
}

fn send_telegram(rt: &Runtime, spec: &HandoffNotify, text: &str) {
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
        log::warn!("handoff 结果没有可用的 Telegram token，仅写入日志");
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
                    Ok(Err(err)) => log::warn!("handoff 结果发送失败（第 {attempt} 次）: {err:#}"),
                    Err(_) => log::warn!("handoff 结果发送超时（第 {attempt} 次）"),
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    });
    log::warn!("handoff 结果发送失败；请查看 pish logs");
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
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return std::path::Path::new(&format!("/proc/{pid}")).exists();
    };
    let Some((_, rest)) = stat.rsplit_once(") ") else {
        return true;
    };
    !matches!(rest.as_bytes().first(), Some(b'Z' | b'X' | b'x'))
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
        let dir = std::env::temp_dir().join(format!("pish-handoff-test-{}", uuid::Uuid::new_v4()));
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
        let request = prepare(
            &paths,
            &config,
            Some(123),
            false,
            HandoffAction::Restart,
            None,
        )
        .unwrap();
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
        let err = prepare(
            &paths,
            &config,
            Some(123),
            false,
            HandoffAction::Restart,
            None,
        )
        .unwrap_err();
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
        let err = prepare(
            &paths,
            &current,
            Some(123),
            false,
            HandoffAction::Restart,
            None,
        )
        .unwrap_err();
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
        let request = prepare(
            &paths,
            &current,
            Some(123),
            true,
            HandoffAction::Restart,
            None,
        )
        .unwrap();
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

    fn notify(expect_telegram: bool, chat_allowed: bool) -> HandoffNotify {
        HandoffNotify {
            chat_id: 123,
            bot_token: "token".to_string(),
            fallback_bot_token: None,
            expect_telegram,
            chat_allowed,
        }
    }

    #[test]
    fn handoff_request_round_trips_update_fields() {
        let request = HandoffRequest {
            action: HandoffAction::Update,
            force: true,
            repo: Some("a/b".to_string()),
            notify: None,
        };
        let text = serde_json::to_string(&request).unwrap();
        assert!(text.contains(r#""action":"update""#), "{text}");
        let back: HandoffRequest = serde_json::from_str(&text).unwrap();
        assert_eq!(back.action, HandoffAction::Update);
        assert!(back.force);
        assert_eq!(back.repo.as_deref(), Some("a/b"));
        assert!(back.notify.is_none());
    }

    #[test]
    fn render_update_outcome_covers_each_branch() {
        // 只断言每个分支的判别性片段：文案措辞调整不应让行为测试变红。
        let cases: Vec<(UpdateOutcome, Option<HandoffNotify>, &[&str])> = vec![
            (
                UpdateOutcome::Cancelled("旧 daemon（PID 1）在 60 秒内没有退出".to_string()),
                None,
                &["更新已取消", "pish start"],
            ),
            (
                UpdateOutcome::Updated {
                    version: "1.2.3".to_string(),
                    warning: Some("Telegram 适配器报错：boom".to_string()),
                },
                None,
                &["已更新到 v1.2.3", "Telegram 适配器报错：boom", "pish logs"],
            ),
            (
                UpdateOutcome::Updated {
                    version: "1.2.3".to_string(),
                    warning: None,
                },
                None,
                &["已更新到 v1.2.3"],
            ),
            (
                UpdateOutcome::Updated {
                    version: "1.2.3".to_string(),
                    warning: None,
                },
                Some(notify(false, false)),
                &["已更新到 v1.2.3", "未启用 Telegram"],
            ),
            (
                UpdateOutcome::Updated {
                    version: "1.2.3".to_string(),
                    warning: None,
                },
                Some(notify(true, false)),
                &["已更新到 v1.2.3", "白名单不包含本聊天"],
            ),
            (
                UpdateOutcome::AlreadyLatest {
                    version: "0.0.5".to_string(),
                },
                None,
                &["已是最新版本 v0.0.5"],
            ),
            (
                UpdateOutcome::InstallFailed {
                    error: "quer".to_string(),
                    restarted: true,
                },
                None,
                &["更新失败：quer", "旧版本已恢复运行"],
            ),
            (
                UpdateOutcome::InstallFailed {
                    error: "quer".to_string(),
                    restarted: false,
                },
                None,
                &["更新失败：quer", "也未能自动启动", "pish start"],
            ),
            (
                UpdateOutcome::StartFailed {
                    version: "1.2.3".to_string(),
                    error: "socket 打不开".to_string(),
                },
                None,
                &["已安装 v1.2.3", "socket 打不开", "pish start"],
            ),
        ];
        for (outcome, spec, expected) in cases {
            let text = render_update_outcome(&outcome, spec.as_ref());
            for &fragment in expected {
                assert!(text.contains(fragment), "缺少 {fragment:?}: {text}");
            }
        }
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
            "pish-handoff-unit",
        );
        let argv = argv
            .iter()
            .map(|arg| arg.to_string_lossy().to_string())
            .collect::<Vec<_>>();
        assert_eq!(argv[0], "systemd-run");
        // `--collect` + `--unit` are what keep the helper alive after the
        // daemon's own unit stops.
        assert!(argv.iter().any(|arg| arg == "--quiet"), "{argv:?}");
        assert!(argv.iter().any(|arg| arg == "--collect"), "{argv:?}");
        assert!(argv.iter().any(|arg| arg == "--unit"), "{argv:?}");
        assert!(
            argv.iter().any(|arg| arg == "pish-handoff-unit"),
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
        assert_eq!(argv[separator + 2], "__handoff-helper");
        assert_eq!(argv.last().map(String::as_str), Some("4242"));
    }

    #[test]
    fn current_exe_path_exists() {
        assert!(service::current_exe_path().unwrap().exists());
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
