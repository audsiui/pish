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
    log::info!(
        "请求安装服务: 主目录={} 服务={}",
        paths.home.display(),
        service_name(paths),
    );
    let result = platform_install(paths);
    if let Err(err) = &result {
        log::warn!("服务安装失败: {err:#}");
    }
    result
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
        log::info!("跳过服务启动: daemon 已在运行");
        return Ok(());
    }
    log::info!("服务启动: 主目录={}", paths.home.display());
    if let Some(pid) = pid_file(paths).filter(|pid| process_is_our_daemon(*pid, paths)) {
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
    log::info!("服务停止: pid={pid:?}");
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
    if wait_stopped_for(paths, rt, Duration::from_secs(3), pid) {
        let still_alive = pid.is_some_and(|pid| process_is_our_daemon(pid, paths));
        if !still_alive {
            return Ok(());
        }
    }
    platform_stop(paths, pid)?;
    wait_stopped(paths, rt, pid)
}

pub fn restart(paths: &PishPaths, rt: &Runtime) -> Result<()> {
    log::info!("服务重启: 主目录={}", paths.home.display());
    stop(paths, rt)?;
    if installed(paths) {
        platform_start(paths)?;
    } else {
        spawn_daemon(paths)?;
    }
    wait_ready(paths, rt)
}

/// The binary to relaunch.
///
/// After the handoff helper replaces `pish` on disk, Linux keeps the running
/// image's `/proc/self/exe` pointing at `/path/pish (deleted)`. Spawning that
/// path fails, so strip the suffix when the real file is back.
pub(crate) fn current_exe_path() -> Result<PathBuf> {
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

pub fn spawn_daemon(paths: &PishPaths) -> Result<()> {
    let exe = current_exe_path()?;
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
    Command::new("wscript.exe")
        .arg("//B")
        .arg(&script)
        .spawn()
        .context("启动 daemon VBS 失败")?;
    Ok(())
}

#[cfg(windows)]
fn write_daemon_script(paths: &PishPaths, exe: &std::path::Path) -> Result<PathBuf> {
    let script = paths.home.join("daemon.vbs");
    let run_arg = format!("\"{}\" daemon", exe.display()).replace('"', "\"\"");
    let content = format!(
        "Set shell = CreateObject(\"WScript.Shell\")\r\n\
         shell.Environment(\"PROCESS\")(\"PISH_HOME\") = \"{}\"\r\n\
         shell.Run \"{}\", 0, False\r\n",
        paths.home.display(),
        run_arg
    );
    fs::write(&script, content)?;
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
        .or_else(|| pid_file(paths).filter(|pid| process_is_our_daemon(*pid, paths)))
}

/// Stronger than [`process_is_pish`]: a stale pid file may be reused by a
/// `pish` CLI or another profile's daemon. On Linux require the `daemon` argv
/// and, when the environment is readable, a matching `PISH_HOME`.
fn process_is_our_daemon(pid: u32, paths: &PishPaths) -> bool {
    if !process_is_pish(pid) {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
            return false;
        };
        if !cmdline.split(|byte| *byte == 0).any(|arg| arg == b"daemon") {
            return false;
        }
        if let Ok(environ) = std::fs::read(format!("/proc/{pid}/environ")) {
            let mut expected = b"PISH_HOME=".to_vec();
            expected.extend_from_slice(paths.home.as_os_str().as_bytes());
            let mut mismatched_absolute = false;
            let mut matches_home = false;
            for entry in environ.split(|byte| *byte == 0) {
                if let Some(value) = entry.strip_prefix(b"PISH_HOME=") {
                    if entry == expected.as_slice() {
                        matches_home = true;
                    } else if !value.is_empty()
                        && std::path::Path::new(std::ffi::OsStr::from_bytes(value)).is_absolute()
                    {
                        mismatched_absolute = true;
                    }
                }
            }
            if mismatched_absolute && !matches_home {
                return false;
            }
        }
        true
    }
    #[cfg(windows)]
    {
        let _ = paths;
        true
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = paths;
        false
    }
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

fn wait_stopped_for(paths: &PishPaths, rt: &Runtime, timeout: Duration, pid: Option<u32>) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !is_running(paths, rt) && !pid.is_some_and(|pid| process_is_our_daemon(pid, paths)) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

fn wait_stopped(paths: &PishPaths, rt: &Runtime, pid: Option<u32>) -> Result<()> {
    if wait_stopped_for(paths, rt, Duration::from_secs(5), pid) {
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
        paths.home.join("daemon.vbs")
    }
    #[cfg(target_os = "linux")]
    {
        let _ = paths;
        PathBuf::from("/etc/systemd/system/pish.service")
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
    let _ = fs::remove_file(paths.home.join("daemon.cmd"));
    registry_add(paths, &script)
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
fn platform_stop(paths: &PishPaths, pid: Option<u32>) -> Result<()> {
    let Some(pid) = pid else {
        log::warn!("IPC 失联且没有 daemon PID，无法执行 Windows taskkill 兜底");
        return Ok(());
    };
    if !process_is_our_daemon(pid, paths) {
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
    let value = format!("wscript.exe //B \"{}\"", script.display());
    let output = Command::new("reg")
        .args([
            "add",
            REGISTRY_KEY,
            "/v",
            &task,
            "/t",
            "REG_SZ",
            "/d",
            &value,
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
fn require_root() -> Result<()> {
    // SAFETY: `geteuid` takes no arguments, has no preconditions, and only reads
    // the calling process's effective user id.
    if unsafe { libc::geteuid() } != 0 {
        bail!("安装系统级 pish.service 需要 root；请用 root 运行 `pish setup`");
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn platform_install(paths: &PishPaths) -> Result<()> {
    require_root()?;
    let exe = std::env::current_exe()?;
    let unit = service_artifact(paths);
    if let Some(parent) = unit.parent() {
        fs::create_dir_all(parent)?;
    }
    let environment = systemd_quote(&format!("PISH_HOME={}", paths.home.display()));
    let exec_start = format!(
        "{} {}",
        systemd_quote(&exe.display().to_string()),
        systemd_quote("daemon")
    );
    let unit_text = format!(
        "[Unit]\nDescription=pish daemon\nAfter=network-online.target\nWants=network-online.target\n\n[Service]\nType=simple\nUser=root\nEnvironment={environment}\nExecStart={exec_start}\nRestart=on-failure\nRestartSec=3\n\n[Install]\nWantedBy=multi-user.target\n"
    );
    fs::write(&unit, unit_text)?;
    if let Some(config) = dirs::config_dir() {
        let _ = Command::new("systemctl")
            .args(["--user", "disable", "pish.service"])
            .output();
        let _ = fs::remove_file(config.join("systemd/user/pish.service"));
    }
    let install = (|| -> Result<()> {
        run_checked(
            Command::new("systemctl").args(["daemon-reload"]),
            "systemctl daemon-reload 失败",
        )?;
        run_checked(
            Command::new("systemctl").args(["enable", "pish.service"]),
            "启用 pish.service 失败",
        )?;
        Ok(())
    })();
    if let Err(err) = install {
        // Do not leave a half-installed unit behind: `platform_installed`
        // treats the file as proof that the service is configured.
        let _ = fs::remove_file(&unit);
        return Err(err);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn platform_installed(paths: &PishPaths) -> Result<bool> {
    Ok(service_artifact(paths).exists())
}

#[cfg(target_os = "linux")]
fn platform_start(_paths: &PishPaths) -> Result<()> {
    run_checked(
        Command::new("systemctl").args(["start", "pish.service"]),
        "启动 pish.service 失败",
    )
}

#[cfg(target_os = "linux")]
fn platform_stop(paths: &PishPaths, pid: Option<u32>) -> Result<()> {
    let _ = Command::new("systemctl")
        .args(["stop", "pish.service"])
        .output();
    // A manually started daemon (or a wedged one) is not covered by the
    // service manager; terminate the exact PID we probed.
    let Some(pid) = pid else {
        return Ok(());
    };
    if !process_is_our_daemon(pid, paths) {
        return Ok(());
    }
    terminate_pish(pid, paths);
    Ok(())
}

#[cfg(target_os = "linux")]
fn terminate_pish(pid: u32, paths: &PishPaths) {
    // SAFETY: `pid` came from `runtime.describe` or the pid file, and
    // `process_is_our_daemon` confirmed it is still this profile's daemon.
    // `kill` only sends a signal to that process.
    let _ = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if !process_is_our_daemon(pid, paths) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    // SAFETY: Same PID check as above; SIGKILL is the final fallback.
    let _ = unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
}

#[cfg(not(any(windows, target_os = "linux")))]
fn platform_install(_paths: &PishPaths) -> Result<()> {
    bail!("当前系统不支持安装系统服务")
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
