use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::Value;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::process::Command;
#[cfg(target_os = "linux")]
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;

use crate::ipc::IpcClient;
use crate::paths::PishPaths;

const START_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Serialize)]
pub struct ServiceStatus {
    pub installed: bool,
    pub name: String,
    pub path: PathBuf,
}

pub fn install(paths: &PishPaths) -> Result<()> {
    platform_install(paths)
}

#[allow(dead_code)]
pub fn uninstall(paths: &PishPaths) -> Result<()> {
    platform_stop(paths, None).ok();
    platform_uninstall(paths)
}

pub fn installed(paths: &PishPaths) -> bool {
    platform_installed(paths).unwrap_or(false)
}

pub fn status(paths: &PishPaths) -> ServiceStatus {
    ServiceStatus {
        installed: installed(paths),
        name: service_name(paths),
        path: service_artifact(paths),
    }
}

pub fn start(paths: &PishPaths, rt: &Runtime) -> Result<()> {
    if is_running(paths, rt) {
        return Ok(());
    }
    if let Some(pid) = pid_file(paths).filter(|pid| process_is_pish(*pid)) {
        bail!("pish daemon 进程 {pid} 存在但不响应；请先运行 `pish stop`");
    }
    if installed(paths) {
        platform_start(paths)?;
    } else {
        spawn_daemon(paths)?;
    }
    wait_ready(paths, rt)
}

pub fn stop(paths: &PishPaths, rt: &Runtime) -> Result<()> {
    let pid = daemon_pid(paths, rt);
    let _ = rt.block_on(async {
        tokio::time::timeout(PROBE_TIMEOUT, async {
            let mut client = IpcClient::connect(paths).await?;
            client
                .call("runtime.shutdown", serde_json::json!({}))
                .await?;
            Ok::<(), anyhow::Error>(())
        })
        .await
    });
    // Give a healthy daemon its drain window before the service manager (or
    // Windows taskkill) gets involved. A wedged daemon then takes the fallback.
    if wait_stopped_for(paths, rt, Duration::from_secs(3)) {
        let still_alive = pid.is_some_and(process_is_pish);
        if !still_alive {
            return Ok(());
        }
    }
    platform_stop(paths, pid).ok();
    wait_stopped(paths, rt)
}

pub fn restart(paths: &PishPaths, rt: &Runtime) -> Result<()> {
    stop(paths, rt).ok();
    if installed(paths) {
        platform_start(paths)?;
    } else {
        spawn_daemon(paths)?;
    }
    wait_ready(paths, rt)
}

pub fn spawn_daemon(paths: &PishPaths) -> Result<()> {
    let exe = std::env::current_exe().context("无法定位 pish 可执行文件")?;
    #[cfg(windows)]
    {
        spawn_daemon_windows(paths, &exe)
    }
    #[cfg(target_os = "linux")]
    {
        spawn_daemon_linux(paths, &exe)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (paths, exe);
        bail!("当前系统不支持后台启动 daemon")
    }
}

#[cfg(windows)]
fn spawn_daemon_windows(paths: &PishPaths, exe: &std::path::Path) -> Result<()> {
    let script = write_daemon_script(paths, exe)?;
    let task = format!("pish-start-{:016x}", hash_path(paths));
    let output = Command::new("schtasks")
        .args([
            "/Create",
            "/F",
            "/SC",
            "ONCE",
            "/ST",
            "23:59",
            "/TN",
            &task,
            "/TR",
            &format!("\"{}\"", script.display()),
        ])
        .output()
        .context("创建 daemon 启动任务失败")?;
    if !output.status.success() {
        bail!(
            "创建 daemon 启动任务失败: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let _ = Command::new("schtasks")
        .args(["/Run", "/TN", &task])
        .output();
    std::thread::sleep(Duration::from_millis(300));
    let _ = Command::new("schtasks")
        .args(["/Delete", "/F", "/TN", &task])
        .output();
    Ok(())
}

#[cfg(windows)]
fn write_daemon_script(paths: &PishPaths, exe: &std::path::Path) -> Result<PathBuf> {
    let script = paths.home.join("daemon.cmd");
    fs::write(
        &script,
        format!(
            "@echo off\r\nset \"PISH_HOME={}\"\r\nstart \"\" /B \"{}\" daemon\r\n",
            paths.home.display(),
            exe.display()
        ),
    )?;
    Ok(script)
}

#[cfg(target_os = "linux")]
fn spawn_daemon_linux(paths: &PishPaths, exe: &std::path::Path) -> Result<()> {
    use std::os::unix::process::CommandExt;

    let log_path = paths.logs.join("daemon-console.log");
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("打开 daemon 日志失败: {}", log_path.display()))?;
    Command::new(exe)
        .arg("daemon")
        .env("PISH_HOME", &paths.home)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log))
        .process_group(0)
        .spawn()
        .context("启动 daemon 失败")?;
    Ok(())
}

const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

pub(crate) fn probe(paths: &PishPaths, rt: &Runtime) -> Option<Value> {
    rt.block_on(async {
        tokio::time::timeout(PROBE_TIMEOUT, async {
            let mut client = IpcClient::connect(paths).await?;
            let info = client
                .call("runtime.describe", serde_json::json!({}))
                .await?;
            let version = info.get("version").and_then(Value::as_str);
            let pid = info.get("pid").and_then(Value::as_u64);
            anyhow::ensure!(
                version.is_some_and(|value| !value.is_empty())
                    && pid.is_some_and(|value| value > 0),
                "daemon 返回的 runtime.describe 不完整"
            );
            Ok::<Value, anyhow::Error>(info)
        })
        .await
        .ok()?
        .ok()
    })
}

fn pid_file(paths: &PishPaths) -> Option<u32> {
    std::fs::read_to_string(paths.pid_file())
        .ok()
        .and_then(|text| text.trim().parse::<u32>().ok())
}

fn daemon_pid(paths: &PishPaths, rt: &Runtime) -> Option<u32> {
    probe(paths, rt)
        .and_then(|info| info.get("pid").and_then(Value::as_u64))
        .and_then(|pid| u32::try_from(pid).ok())
        .or_else(|| pid_file(paths).filter(|pid| process_is_pish(*pid)))
}

fn process_is_pish(pid: u32) -> bool {
    #[cfg(windows)]
    let is_pish = {
        let filter = format!("PID eq {pid}");
        let output = Command::new("tasklist")
            .args(["/FI", &filter, "/FO", "CSV", "/NH"])
            .output();
        output
            .ok()
            .filter(|output| output.status.success())
            .is_some_and(|output| {
                String::from_utf8_lossy(&output.stdout)
                    .to_ascii_lowercase()
                    .contains("pish.exe")
            })
    };
    #[cfg(target_os = "linux")]
    let is_pish = {
        let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
            return false;
        };
        String::from_utf8_lossy(&cmdline).split('\0').any(|arg| {
            std::path::Path::new(arg)
                .file_name()
                .is_some_and(|name| name == "pish")
        })
    };
    #[cfg(not(any(windows, target_os = "linux")))]
    let is_pish = {
        let _ = pid;
        false
    };
    is_pish
}

pub fn is_running(paths: &PishPaths, rt: &Runtime) -> bool {
    probe(paths, rt).is_some()
}

fn wait_ready(paths: &PishPaths, rt: &Runtime) -> Result<()> {
    let deadline = Instant::now() + START_TIMEOUT;
    while Instant::now() < deadline {
        if is_running(paths, rt) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    bail!("daemon 启动超时；查看 {}", paths.logs.display())
}

fn wait_stopped_for(paths: &PishPaths, rt: &Runtime, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !is_running(paths, rt) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

fn wait_stopped(paths: &PishPaths, rt: &Runtime) -> Result<()> {
    if wait_stopped_for(paths, rt, Duration::from_secs(5)) {
        return Ok(());
    }
    bail!("daemon 停止超时")
}

fn service_name(paths: &PishPaths) -> String {
    if cfg!(windows) {
        format!("pish-daemon-{:016x}", hash_path(paths))
    } else {
        "pish.service".to_string()
    }
}

fn hash_path(paths: &PishPaths) -> u64 {
    let mut hasher = DefaultHasher::new();
    paths.home.hash(&mut hasher);
    hasher.finish()
}

fn service_artifact(paths: &PishPaths) -> PathBuf {
    #[cfg(windows)]
    {
        paths.home.join("daemon.cmd")
    }
    #[cfg(target_os = "linux")]
    {
        dirs::config_dir()
            .unwrap_or_else(|| paths.home.join(".config"))
            .join("systemd/user/pish.service")
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        paths.home.join("unsupported-service")
    }
}

#[cfg(windows)]
fn platform_install(paths: &PishPaths) -> Result<()> {
    let exe = std::env::current_exe()?;
    let script = write_daemon_script(paths, &exe)?;
    registry_add(paths, &script)
}

#[cfg(windows)]
fn platform_uninstall(paths: &PishPaths) -> Result<()> {
    let task = service_name(paths);
    let _ = Command::new("reg")
        .args(["delete", REGISTRY_KEY, "/v", &task, "/f"])
        .output();
    let _ = fs::remove_file(paths.home.join("daemon.cmd"));
    Ok(())
}

#[cfg(windows)]
fn platform_installed(paths: &PishPaths) -> Result<bool> {
    let task = service_name(paths);
    let output = Command::new("reg")
        .args(["query", REGISTRY_KEY, "/v", &task])
        .output()?;
    Ok(output.status.success())
}

#[cfg(windows)]
fn platform_start(paths: &PishPaths) -> Result<()> {
    spawn_daemon(paths)
}

#[cfg(windows)]
fn platform_stop(_paths: &PishPaths, pid: Option<u32>) -> Result<()> {
    let Some(pid) = pid else {
        log::warn!("IPC 失联且没有 daemon PID，无法执行 Windows taskkill 兜底");
        return Ok(());
    };
    if !process_is_pish(pid) {
        log::warn!("PID {pid} 已不是 pish daemon，跳过 taskkill");
        return Ok(());
    }
    // Do not sweep by image name: pish.exe is also the CLI. Kill the exact
    // daemon PID obtained from runtime.describe.
    let output = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .output()
        .context("执行 taskkill 失败")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        log::warn!("taskkill {} 失败: {} {}", pid, stdout.trim(), stderr.trim());
    }
    Ok(())
}

#[cfg(windows)]
const REGISTRY_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

#[cfg(windows)]
fn registry_add(paths: &PishPaths, script: &std::path::Path) -> Result<()> {
    let task = service_name(paths);
    let output = Command::new("reg")
        .args([
            "add",
            REGISTRY_KEY,
            "/v",
            &task,
            "/t",
            "REG_SZ",
            "/d",
            &format!("\"{}\"", script.display()),
            "/f",
        ])
        .output()
        .context("写入 Windows 启动项失败")?;
    if !output.status.success() {
        bail!(
            "写入 Windows 启动项失败: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub(crate) fn systemd_quote(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '%' => quoted.push_str("%%"),
            '$' => quoted.push_str("$$"),
            _ => quoted.push(ch),
        }
    }
    quoted.push('"');
    quoted
}

#[cfg(target_os = "linux")]
pub(crate) fn enable_linger_best_effort() {
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .ok();
    let mut command = Command::new("loginctl");
    command.arg("enable-linger");
    if let Some(user) = user.as_deref() {
        command.arg(user);
    }
    match command.output() {
        Ok(output) if output.status.success() => {
            log::info!("已启用 systemd linger（登录注销后 daemon 仍可运行）");
        }
        Ok(output) => {
            log::warn!(
                "启用 systemd linger 失败（daemon 可能在注销后停止）：{}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Err(err) => log::warn!("无法执行 loginctl enable-linger: {err}"),
    }
}

#[cfg(target_os = "linux")]
fn platform_install(paths: &PishPaths) -> Result<()> {
    let exe = std::env::current_exe()?;
    let unit_dir = dirs::config_dir()
        .unwrap_or_else(|| paths.home.join(".config"))
        .join("systemd/user");
    fs::create_dir_all(&unit_dir)?;
    let environment = systemd_quote(&format!("PISH_HOME={}", paths.home.display()));
    let exec_start = format!(
        "{} {}",
        systemd_quote(&exe.display().to_string()),
        systemd_quote("daemon")
    );
    let unit = format!(
        "[Unit]\nDescription=pish daemon\nAfter=default.target\n\n[Service]\nType=simple\nEnvironment={environment}\nExecStart={exec_start}\nRestart=on-failure\nRestartSec=3\n\n[Install]\nWantedBy=default.target\n"
    );
    fs::write(unit_dir.join("pish.service"), unit)?;
    run_checked(
        Command::new("systemctl").args(["--user", "daemon-reload"]),
        "systemctl daemon-reload 失败",
    )?;
    run_checked(
        Command::new("systemctl").args(["--user", "enable", "pish.service"]),
        "启用 pish.service 失败",
    )?;
    enable_linger_best_effort();
    Ok(())
}

#[cfg(target_os = "linux")]
fn platform_uninstall(_paths: &PishPaths) -> Result<()> {
    let _ = Command::new("systemctl")
        .args(["--user", "disable", "pish.service"])
        .output();
    if let Some(config) = dirs::config_dir() {
        let _ = fs::remove_file(config.join("systemd/user/pish.service"));
        let _ = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .output();
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn platform_installed(_paths: &PishPaths) -> Result<bool> {
    Ok(dirs::config_dir()
        .map(|config| config.join("systemd/user/pish.service").exists())
        .unwrap_or(false))
}

#[cfg(target_os = "linux")]
fn platform_start(_paths: &PishPaths) -> Result<()> {
    run_checked(
        Command::new("systemctl").args(["--user", "start", "pish.service"]),
        "启动 pish.service 失败",
    )
}

#[cfg(target_os = "linux")]
fn platform_stop(_paths: &PishPaths, _pid: Option<u32>) -> Result<()> {
    let _ = Command::new("systemctl")
        .args(["--user", "stop", "pish.service"])
        .output();
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux")))]
fn platform_install(_paths: &PishPaths) -> Result<()> {
    bail!("当前系统不支持安装系统服务")
}

#[cfg(not(any(windows, target_os = "linux")))]
fn platform_uninstall(_paths: &PishPaths) -> Result<()> {
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux")))]
fn platform_installed(_paths: &PishPaths) -> Result<bool> {
    Ok(false)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn platform_start(_paths: &PishPaths) -> Result<()> {
    bail!("当前系统不支持启动系统服务")
}

#[cfg(not(any(windows, target_os = "linux")))]
fn platform_stop(_paths: &PishPaths, _pid: Option<u32>) -> Result<()> {
    Ok(())
}

#[cfg(target_os = "linux")]
fn run_checked(command: &mut Command, message: &str) -> Result<()> {
    let output = command.output().with_context(|| message.to_string())?;
    if !output.status.success() {
        bail!(
            "{message}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn systemd_quote_escapes_specifiers_and_quotes() {
        let quoted = systemd_quote("/tmp/a b%$\\\"q");
        assert_eq!(quoted, "\"/tmp/a b%%$$\\\\\\\"q\"");
    }
}
