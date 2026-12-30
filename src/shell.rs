use anyhow::{Context, Result, bail};
use std::collections::HashMap;
#[cfg(windows)]
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
#[cfg(windows)]
use std::sync::LazyLock;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Child;
use tokio_util::sync::CancellationToken;

use crate::spill::{Spill, prune_spills};

pub const MAX_OUTPUT: usize = 30_000;
const HEAD_RATIO: f64 = 0.4;
/// How long a finished shell may keep draining its output pipes before a
/// lingering grandchild is cut off.
const READER_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(test)]
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(180);
const INTERRUPTED: &str = "Command interrupted";
const TIMED_OUT: &str = "Command timed out";

#[derive(Debug)]
pub struct ShellOutput {
    pub output: String,
    pub exit_code: Option<i32>,
    pub truncated: bool,
    pub full_output_path: Option<PathBuf>,
    pub total_chars: usize,
}

pub struct ShellSession {
    workspace: PathBuf,
    state_dir: PathBuf,
    cwd: PathBuf,
    env: Option<HashMap<String, String>>,
}

impl ShellSession {
    pub fn new(workspace: PathBuf, state_dir: PathBuf) -> Self {
        prune_spills(&state_dir.join("spill"));
        // A daemon restart or a cache eviction must not silently reset the
        // working directory. Only `cwd` is persisted: `env` holds the whole
        // process environment (tokens included), so it stays in memory.
        let cwd = load_persisted_cwd(&state_dir)
            .filter(|cwd| cwd.is_dir())
            .unwrap_or_else(|| workspace.clone());
        Self {
            cwd,
            workspace,
            state_dir,
            env: None,
        }
    }

    pub fn cwd(&self) -> PathBuf {
        if self.cwd.is_dir() {
            self.cwd.clone()
        } else {
            self.workspace.clone()
        }
    }

    pub fn env_snapshot(&self) -> Option<HashMap<String, String>> {
        self.env.clone()
    }

    pub fn seed_state(&mut self, cwd: PathBuf, env: Option<HashMap<String, String>>) {
        if cwd.is_dir() {
            self.cwd = cwd;
            persist_cwd(&self.state_dir, &self.cwd);
        }
        if env.is_some() {
            self.env = env;
        }
    }

    pub fn state_dir(&self) -> PathBuf {
        self.state_dir.clone()
    }

    /// Convenience wrapper for tests: default timeout, persist state.
    #[cfg(test)]
    pub async fn run(&mut self, command: &str, cancel: &CancellationToken) -> Result<ShellOutput> {
        self.run_with_timeout(command, cancel, DEFAULT_TIMEOUT)
            .await
    }

    #[cfg(test)]
    pub(crate) async fn run_with_timeout(
        &mut self,
        command: &str,
        cancel: &CancellationToken,
        timeout: Duration,
    ) -> Result<ShellOutput> {
        self.run_in(command, None, cancel, timeout, true).await
    }

    /// Run one command. `cwd` overrides the session cwd for this call only;
    /// `persist` controls whether the resulting cwd/env become the new session
    /// state (a `workdir` command must leave the session cwd untouched).
    pub async fn run_in(
        &mut self,
        command: &str,
        cwd: Option<&Path>,
        cancel: &CancellationToken,
        timeout: Duration,
        persist: bool,
    ) -> Result<ShellOutput> {
        if command.trim().is_empty() {
            bail!("命令不能为空");
        }
        if cancel.is_cancelled() {
            return Ok(interrupted_output());
        }
        let cwd = match cwd {
            Some(dir) => dir.to_path_buf(),
            None => {
                let cwd = if self.cwd.is_dir() {
                    self.cwd.clone()
                } else {
                    self.workspace.clone()
                };
                if cwd.is_dir() {
                    cwd
                } else {
                    std::env::current_dir().context("无法确定命令工作目录")?
                }
            }
        };
        if persist {
            self.cwd = cwd.clone();
        }
        std::fs::create_dir_all(&self.state_dir)
            .with_context(|| format!("无法创建 shell 状态目录: {}", self.state_dir.display()))?;
        restrict_dir(&self.state_dir);
        let token = uuid::Uuid::new_v4().simple().to_string();
        let script_path = self.state_dir.join(format!("cmd-{token}{}", SCRIPT_EXT));
        let cwd_path = self.state_dir.join(format!("cwd-{token}"));
        let env_path = self.state_dir.join(format!("env-{token}"));
        // Removed on every exit path, including a dropped `run_in` future.
        let _temp_files = TempCommandFiles(vec![
            script_path.clone(),
            cwd_path.clone(),
            env_path.clone(),
        ]);

        let script = build_script(command, &cwd, &cwd_path, &env_path);
        write_script(&script_path, &script)?;

        let mut cmd = new_shell_command(&script_path);
        cmd.current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(env) = &self.env {
            cmd.env_clear();
            cmd.envs(env);
        }
        #[cfg(unix)]
        cmd.process_group(0);
        #[cfg(windows)]
        cmd.creation_flags(0x08000000);

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(err) => return Err(err).context("无法启动 shell"),
        };
        let stdout = child.stdout.take().context("无法读取 shell stdout")?;
        let stderr = child.stderr.take().context("无法读取 shell stderr")?;
        let collector = Arc::new(Mutex::new(ShellCollector::new(&self.state_dir)));
        let mut process = ShellProcess::new(
            child,
            tokio::spawn(read_output(stdout, collector.clone())),
            tokio::spawn(read_output(stderr, collector.clone())),
        );

        enum Outcome {
            Exited(std::io::Result<std::process::ExitStatus>),
            Cancelled,
            TimedOut,
        }
        let outcome = {
            let wait = process.child_mut().wait();
            tokio::pin!(wait);
            tokio::select! {
                _ = cancel.cancelled() => Outcome::Cancelled,
                _ = tokio::time::sleep(timeout) => Outcome::TimedOut,
                status = &mut wait => Outcome::Exited(status),
            }
        };

        let (exit_code, suffix) = match &outcome {
            Outcome::Exited(Ok(status)) => (status.code(), String::new()),
            Outcome::Exited(Err(err)) => {
                log::warn!("等待 shell 进程失败: {err}");
                process.kill_tree().await;
                (
                    None,
                    "\n[Command failed while waiting for exit]".to_string(),
                )
            }
            Outcome::Cancelled => {
                process.kill_tree().await;
                (Some(130), format!("\n[{INTERRUPTED}]"))
            }
            Outcome::TimedOut => {
                process.kill_tree().await;
                (
                    Some(124),
                    format!("\n[{TIMED_OUT} after {}s]", timeout.as_secs_f64()),
                )
            }
        };

        // If the command itself backgrounded a grandchild, the pipe may stay
        // open after the shell exits. Bound the drain so the tool call returns.
        process.drain_readers().await;
        // The child is reaped or killed and both readers are finished; nothing
        // remains for the drop guard to clean up on the normal path.
        process.disarm();

        if persist && matches!(outcome, Outcome::Exited(Ok(_))) {
            self.apply_state(&cwd_path, &env_path);
        }

        let (output, truncated, full_output_path, total_chars) = {
            let mut collector = collector.lock().expect("lock poisoned");
            collector.render(&suffix)
        };
        Ok(ShellOutput {
            output,
            exit_code,
            truncated,
            full_output_path,
            total_chars,
        })
    }

    fn apply_state(&mut self, cwd_path: &Path, env_path: &Path) {
        if let Ok(bytes) = std::fs::read(cwd_path)
            && let Ok(text) = String::from_utf8(bytes)
        {
            let text = text.trim();
            if !text.is_empty() {
                self.cwd = PathBuf::from(text);
                persist_cwd(&self.state_dir, &self.cwd);
            }
        }
        let Some(env) = read_env(env_path) else {
            return;
        };
        if !env.is_empty() {
            self.env = Some(env);
        }
    }
}

/// Temporary script/state files for one command. Dropping the guard deletes
/// them, so a cancelled or timed-out `run_in` future cannot leak them.
struct TempCommandFiles(Vec<PathBuf>);

impl Drop for TempCommandFiles {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The spawned shell together with its stdout/stderr readers. Owning all three
/// lets `run_in` clean up even when its future is dropped mid-run: the tool
/// batch cancels and times out by dropping the tool future, which otherwise
/// left the descendants running and the reader tasks detached holding pipes.
struct ShellProcess {
    child: Option<Child>,
    stdout_task: Option<tokio::task::JoinHandle<()>>,
    stderr_task: Option<tokio::task::JoinHandle<()>>,
}

impl ShellProcess {
    fn new(
        child: Child,
        stdout_task: tokio::task::JoinHandle<()>,
        stderr_task: tokio::task::JoinHandle<()>,
    ) -> Self {
        Self {
            child: Some(child),
            stdout_task: Some(stdout_task),
            stderr_task: Some(stderr_task),
        }
    }

    fn child_mut(&mut self) -> &mut Child {
        self.child
            .as_mut()
            .expect("shell child is present until disarmed")
    }

    async fn kill_tree(&mut self) {
        if let Some(child) = self.child.as_mut() {
            kill_process_tree(child).await;
        }
    }

    /// Drain both readers, bounded so a grandchild holding the pipes open
    /// cannot keep the tool call waiting. Readers still running at the deadline
    /// are aborted; while waiting they stay owned here so a dropped `run_in`
    /// future can still reach them.
    async fn drain_readers(&mut self) {
        let timed_out = {
            let stdout = self.stdout_task.as_mut();
            let stderr = self.stderr_task.as_mut();
            match (stdout, stderr) {
                (Some(stdout), Some(stderr)) => tokio::time::timeout(READER_DRAIN_TIMEOUT, async {
                    let _ = tokio::join!(stdout, stderr);
                })
                .await
                .is_err(),
                // A missing reader is treated like one that never finished so
                // whichever handle remains is aborted rather than detached.
                _ => true,
            }
        };
        if let Some(handle) = self.stdout_task.take()
            && timed_out
        {
            handle.abort();
        }
        if let Some(handle) = self.stderr_task.take()
            && timed_out
        {
            handle.abort();
        }
    }

    /// Both the child and its readers are finished; disarm the drop guard.
    fn disarm(&mut self) {
        self.child = None;
        self.stdout_task = None;
        self.stderr_task = None;
    }
}

impl Drop for ShellProcess {
    fn drop(&mut self) {
        if let Some(handle) = self.stdout_task.take() {
            handle.abort();
        }
        if let Some(handle) = self.stderr_task.take() {
            handle.abort();
        }
        let Some(mut child) = self.child.take() else {
            return;
        };
        // `kill_process_tree` awaits its OS helper, which `Drop` cannot do.
        // Hand the child to a background task so `taskkill /T` (or the Unix
        // process-group signals) still sees a live root process while tearing
        // down the descendants; `kill_on_drop` alone only kills the shell.
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(async move {
                    kill_process_tree(&mut child).await;
                });
            }
            Err(_) => {
                // No runtime left to drive the background kill; at least stop
                // the direct shell.
                let _ = child.start_kill();
            }
        }
    }
}

#[cfg(windows)]
const SCRIPT_EXT: &str = ".ps1";
#[cfg(not(windows))]
const SCRIPT_EXT: &str = ".sh";

/// Windows interpreter: `PISH_POWERSHELL` if set, else PowerShell 7
/// (`pwsh.exe`) when installed, else Windows PowerShell 5.1. Cached after the
/// first terminal/background/cron launch.
#[cfg(windows)]
static POWERSHELL_EXE: LazyLock<OsString> = LazyLock::new(resolve_powershell);

#[cfg(windows)]
pub(crate) fn powershell_exe() -> &'static OsStr {
    POWERSHELL_EXE.as_os_str()
}

#[cfg(windows)]
fn resolve_powershell() -> OsString {
    if let Some(value) = std::env::var_os("PISH_POWERSHELL")
        .filter(|value| !value.to_string_lossy().trim().is_empty())
    {
        return value;
    }
    find_pwsh()
        .map(PathBuf::into_os_string)
        .unwrap_or_else(|| OsString::from("powershell.exe"))
}

#[cfg(windows)]
fn find_pwsh() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join("pwsh.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    // Standard MSI location when PATH has not been refreshed.
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(root) = std::env::var_os(var) {
            let candidate = PathBuf::from(root)
                .join("PowerShell")
                .join("7")
                .join("pwsh.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(windows)]
fn new_shell_command(script: &Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(powershell_exe());
    cmd.args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
    ])
    .arg(script);
    cmd
}

#[cfg(not(windows))]
fn new_shell_command(script: &Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("bash");
    cmd.arg("--noprofile").arg("--norc").arg(script);
    cmd
}

#[cfg(windows)]
fn build_script(command: &str, cwd: &Path, cwd_path: &Path, env_path: &Path) -> String {
    let cwd = quote_powershell(&cwd.display().to_string());
    let cwd_file = quote_powershell(&cwd_path.display().to_string());
    let env_file = quote_powershell(&env_path.display().to_string());
    format!(
        "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8\n\
         $OutputEncoding = [System.Text.Encoding]::UTF8\n\
         try {{ Set-Location -LiteralPath {cwd} -ErrorAction Stop }} catch {{ Write-Error $_; exit 1 }}\n\
         $global:LASTEXITCODE = $null\n\
         & {{\n{command}\n$global:__PISH_EXIT = if ($null -ne $LASTEXITCODE) {{ $LASTEXITCODE }} elseif ($?) {{ 0 }} else {{ 1 }}\n}} 2>&1\n\
         $__pish_status = $global:__PISH_EXIT\n\
         [System.IO.File]::WriteAllText({cwd_file}, (Get-Location).Path, (New-Object System.Text.UTF8Encoding($false)))\n\
         $envJson = @(Get-ChildItem Env: | ForEach-Object {{ [PSCustomObject]@{{ Name = $_.Name; Value = $_.Value }} }}) | ConvertTo-Json -Compress\n\
         [System.IO.File]::WriteAllText({env_file}, $envJson, (New-Object System.Text.UTF8Encoding($false)))\n\
         exit $__pish_status\n"
    )
}

#[cfg(not(windows))]
fn build_script(command: &str, cwd: &Path, cwd_path: &Path, env_path: &Path) -> String {
    let cwd = quote_posix(&cwd.display().to_string());
    let cwd_file = quote_posix(&cwd_path.display().to_string());
    let env_file = quote_posix(&env_path.display().to_string());
    format!(
        "cd {cwd} || exit 1\n\
         {{ {command}\n}} 2>&1\n\
         __pish_status=$?\n\
         printf '%s' \"$PWD\" > {cwd_file}\n\
         cat /proc/self/environ > {env_file}\n\
         exit $__pish_status\n"
    )
}

#[cfg(windows)]
fn quote_powershell(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

#[cfg(not(windows))]
fn quote_posix(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(windows)]
fn write_script(path: &Path, script: &str) -> Result<()> {
    let mut content = String::with_capacity(script.len() + 1);
    content.push('\u{feff}');
    content.push_str(script);
    write_private(path, content.as_bytes())
}

#[cfg(not(windows))]
fn write_script(path: &Path, script: &str) -> Result<()> {
    write_private(path, script.as_bytes())
}

pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(path)
        .with_context(|| format!("无法写入 shell 脚本: {}", path.display()))?;
    crate::paths::restrict_file(&file);
    file.write_all(bytes)
        .with_context(|| format!("无法写入 shell 脚本: {}", path.display()))?;
    Ok(())
}

fn interrupted_output() -> ShellOutput {
    ShellOutput {
        output: format!("[{INTERRUPTED}]\n"),
        exit_code: Some(130),
        truncated: false,
        full_output_path: None,
        total_chars: 0,
    }
}

async fn read_output<R: AsyncRead + Unpin>(mut reader: R, collector: Arc<Mutex<ShellCollector>>) {
    let mut buf = [0u8; 8192];
    let mut decoder = encoding_rs::UTF_8.new_decoder();
    let mut text = String::new();
    loop {
        let n = match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => break,
        };
        text.clear();
        decode_utf8(&mut decoder, &buf[..n], &mut text, false);
        if !text.is_empty() {
            collector.lock().expect("lock poisoned").append(&text);
        }
    }
    text.clear();
    decode_utf8(&mut decoder, &[], &mut text, true);
    if !text.is_empty() {
        collector.lock().expect("lock poisoned").append(&text);
    }
}

pub(crate) fn decode_utf8(
    decoder: &mut encoding_rs::Decoder,
    bytes: &[u8],
    out: &mut String,
    last: bool,
) {
    // decode_to_string treats the String's spare capacity as the output limit
    // and never reallocates. Worst case is one replacement char per input byte.
    out.reserve(bytes.len().saturating_mul(3).saturating_add(3));
    let mut remaining = bytes;
    loop {
        let (result, read, _) = decoder.decode_to_string(remaining, out, last);
        remaining = &remaining[read..];
        if remaining.is_empty() || result != encoding_rs::CoderResult::OutputFull {
            break;
        }
        if read == 0 {
            break;
        }
        out.reserve(remaining.len().saturating_mul(3).saturating_add(3));
    }
}

struct ShellCollector {
    max_chars: usize,
    head_limit: usize,
    tail_limit: usize,
    head: String,
    tail: String,
    total_chars: usize,
    spill: Option<Spill>,
    spill_failed: bool,
    spill_dir: PathBuf,
}

impl ShellCollector {
    fn new(state_dir: &Path) -> Self {
        let max_chars = MAX_OUTPUT;
        let head_limit = (max_chars as f64 * HEAD_RATIO).round() as usize;
        Self {
            max_chars,
            head_limit,
            tail_limit: max_chars.saturating_sub(head_limit),
            head: String::new(),
            tail: String::new(),
            total_chars: 0,
            spill: None,
            spill_failed: false,
            spill_dir: state_dir.join("spill"),
        }
    }

    fn append(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.total_chars += text.chars().count();
        if self.spill.is_none() && !self.spill_failed && self.total_chars > self.max_chars {
            self.start_spill();
        }
        if let Some(spill) = &mut self.spill {
            spill.write(text);
        }
        let mut rest = text;
        let head_len = self.head.chars().count();
        if head_len < self.head_limit {
            let head_needed = self.head_limit - head_len;
            let take: String = rest.chars().take(head_needed).collect();
            let take_len = take.len();
            self.head.push_str(&take);
            rest = &rest[take_len..];
        }
        if rest.is_empty() {
            return;
        }
        self.tail.push_str(rest);
        let tail_len = self.tail.chars().count();
        if tail_len > self.tail_limit {
            let skip = tail_len - self.tail_limit;
            self.tail = self.tail.chars().skip(skip).collect();
        }
    }

    fn start_spill(&mut self) {
        prune_spills(&self.spill_dir);
        match Spill::new(&self.spill_dir) {
            Ok(mut spill) => {
                spill.write(&self.head);
                spill.write(&self.tail);
                self.spill = Some(spill);
            }
            Err(err) => {
                self.spill_failed = true;
                log::warn!("无法创建命令输出落盘文件: {err:#}");
            }
        }
    }

    fn render(&mut self, suffix: &str) -> (String, bool, Option<PathBuf>, usize) {
        let spill_path = self.spill.take().map(Spill::finish);
        let truncated = self.total_chars > self.max_chars;
        let mut text = String::new();
        if !truncated {
            text.push_str(&self.head);
            text.push_str(&self.tail);
        } else {
            let suffix_len = suffix.chars().count();
            let mut omitted = self.total_chars.saturating_sub(self.max_chars);
            let mut notice = String::new();
            let mut budget = self.max_chars;
            for _ in 0..3 {
                notice = format!("\n... [{omitted} chars omitted] ...\n");
                budget = self
                    .max_chars
                    .saturating_sub(notice.chars().count() + suffix_len);
                omitted = self.total_chars.saturating_sub(budget);
            }
            let head_take = (budget as f64 * HEAD_RATIO).round() as usize;
            let tail_take = budget.saturating_sub(head_take);
            text.push_str(&self.head.chars().take(head_take).collect::<String>());
            text.push_str(&notice);
            let tail_len = self.tail.chars().count();
            text.push_str(
                &self
                    .tail
                    .chars()
                    .skip(tail_len.saturating_sub(tail_take))
                    .collect::<String>(),
            );
        }
        text.push_str(suffix);
        let output = strip_ansi_escapes::strip_str(&text);
        (output, truncated, spill_path, self.total_chars)
    }
}

fn read_env(path: &Path) -> Option<HashMap<String, String>> {
    let bytes = std::fs::read(path).ok()?;
    #[cfg(windows)]
    {
        let text = String::from_utf8_lossy(&bytes);
        let text = text.trim_start_matches('\u{feff}');
        let value: serde_json::Value = serde_json::from_str(text).ok()?;
        parse_windows_env(value)
    }
    #[cfg(not(windows))]
    {
        let mut env = HashMap::new();
        for entry in bytes.split(|byte| *byte == 0) {
            if entry.is_empty() {
                continue;
            }
            let Some(eq) = entry.iter().position(|byte| *byte == b'=') else {
                continue;
            };
            let name = String::from_utf8_lossy(&entry[..eq]).to_string();
            if name.is_empty() {
                continue;
            }
            let value = String::from_utf8_lossy(&entry[eq + 1..]).to_string();
            env.insert(name, value);
        }
        Some(env)
    }
}

#[cfg(windows)]
fn parse_windows_env(value: serde_json::Value) -> Option<HashMap<String, String>> {
    let items = match value {
        serde_json::Value::Array(items) => items,
        other @ serde_json::Value::Object(_) => vec![other],
        _ => return None,
    };
    let mut env = HashMap::new();
    for item in items {
        let Some(name) = item.get("Name").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Some(value) = item.get("Value").and_then(serde_json::Value::as_str) else {
            continue;
        };
        env.insert(name.to_string(), value.to_string());
    }
    Some(env)
}

pub(crate) async fn kill_process_tree(child: &mut Child) {
    #[cfg(unix)]
    {
        if let Some(pid) = child.id() {
            // SAFETY: `kill(2)` only reads the supplied pid and signal. A
            // missing process group makes it return -1, which is ignored here
            // because the following SIGKILL is best-effort cleanup.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGTERM);
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            // SAFETY: same call and same precondition as the SIGTERM above.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
    }
    #[cfg(windows)]
    {
        if let Some(pid) = child.id() {
            let mut cmd = tokio::process::Command::new("taskkill");
            cmd.args(["/T", "/F", "/PID", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(0x08000000);
            let _ = cmd.status().await;
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
}

const SHELL_STATE_FILE: &str = "state.json";

#[derive(serde::Serialize, serde::Deserialize)]
struct PersistedShellState {
    cwd: String,
}

fn load_persisted_cwd(state_dir: &Path) -> Option<PathBuf> {
    let raw = std::fs::read(state_dir.join(SHELL_STATE_FILE)).ok()?;
    let state: PersistedShellState = serde_json::from_slice(&raw).ok()?;
    let cwd = state.cwd.trim();
    (!cwd.is_empty()).then(|| PathBuf::from(cwd))
}

fn persist_cwd(state_dir: &Path, cwd: &Path) {
    if std::fs::create_dir_all(state_dir).is_err() {
        return;
    }
    restrict_dir(state_dir);
    let state = PersistedShellState {
        cwd: cwd.to_string_lossy().into_owned(),
    };
    let Ok(raw) = serde_json::to_vec(&state) else {
        return;
    };
    if let Err(err) = write_private(&state_dir.join(SHELL_STATE_FILE), &raw) {
        log::warn!("保存 shell 工作目录失败: {err:#}");
    }
}

#[cfg(unix)]
pub(crate) fn restrict_dir(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
pub(crate) fn restrict_dir(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn test_shell() -> ShellSession {
        let dir = std::env::temp_dir().join(format!("pish-shell-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        ShellSession::new(dir.join("ws"), dir.join("state"))
    }

    #[tokio::test]
    async fn shell_echo_smoke() {
        let cancel = CancellationToken::new();
        let mut shell = test_shell();
        let out = shell.run("echo pish-shell-test", &cancel).await.unwrap();
        assert_eq!(out.exit_code, Some(0), "{out:?}");
        assert!(out.output.contains("pish-shell-test"), "{}", out.output);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_shell_prefers_powershell_7_when_available() {
        if find_pwsh().is_none() || std::env::var_os("PISH_POWERSHELL").is_some() {
            return;
        }
        let cancel = CancellationToken::new();
        let mut shell = test_shell();
        let out = shell
            .run("$PSVersionTable.PSVersion.Major", &cancel)
            .await
            .unwrap();
        assert_eq!(out.exit_code, Some(0), "{out:?}");
        let major: u32 = out.output.trim().parse().unwrap_or(0);
        assert!(
            major >= 7,
            "expected PowerShell 7+, got {major}: {}",
            out.output
        );
    }

    #[tokio::test]
    async fn shell_preserves_output_without_trailing_newline() {
        let cancel = CancellationToken::new();
        let mut shell = test_shell();
        let command = if cfg!(windows) {
            "Write-Host -NoNewline partial"
        } else {
            "printf partial"
        };
        let out = shell.run(command, &cancel).await.unwrap();
        assert!(out.output.contains("partial"), "{}", out.output);
        assert_eq!(out.exit_code, Some(0));
    }

    #[tokio::test]
    async fn shell_reports_real_exit_code() {
        let cancel = CancellationToken::new();
        let mut shell = test_shell();
        let command = if cfg!(windows) {
            "cmd /c exit 7"
        } else {
            "exit 7"
        };
        let out = shell.run(command, &cancel).await.unwrap();
        assert_eq!(out.exit_code, Some(7));
    }

    #[tokio::test]
    async fn shell_persists_cwd_and_env() {
        let cancel = CancellationToken::new();
        let mut shell = test_shell();
        let target = std::env::temp_dir().join(format!("pish-cd-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&target).unwrap();
        let command = if cfg!(windows) {
            format!(
                "Set-Location -LiteralPath '{}'; $env:PISH_TEST_VALUE='yes'",
                target.display()
            )
        } else {
            format!("cd '{}' && export PISH_TEST_VALUE=yes", target.display())
        };
        let out = shell.run(&command, &cancel).await.unwrap();
        assert_eq!(out.exit_code, Some(0), "{}", out.output);
        // PowerShell may resolve a temp path to its long name while
        // std::env::temp_dir() returns the 8.3 short name on Windows.
        assert_eq!(
            std::fs::canonicalize(shell.cwd()).unwrap(),
            std::fs::canonicalize(&target).unwrap()
        );
        assert_eq!(
            shell
                .env_snapshot()
                .and_then(|env| env.get("PISH_TEST_VALUE").cloned()),
            Some("yes".to_string())
        );
        let command = if cfg!(windows) {
            "Write-Output $env:PISH_TEST_VALUE"
        } else {
            "printf '%s' \"$PISH_TEST_VALUE\""
        };
        let out = shell.run(command, &cancel).await.unwrap();
        assert!(out.output.contains("yes"), "{}", out.output);
        let _ = std::fs::remove_dir_all(&target);
    }

    #[tokio::test]
    async fn shell_cancel_smoke() {
        let cancel = CancellationToken::new();
        let mut shell = test_shell();
        let canceller = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            canceller.cancel();
        });
        let command = if cfg!(windows) {
            "Start-Sleep -Seconds 30"
        } else {
            "sleep 30"
        };
        let out = shell.run(command, &cancel).await.unwrap();
        assert_eq!(out.exit_code, Some(130));
        assert!(out.output.contains(INTERRUPTED), "{}", out.output);
    }

    #[tokio::test]
    async fn shell_timeout_keeps_partial_output() {
        let cancel = CancellationToken::new();
        let mut shell = test_shell();
        let command = if cfg!(windows) {
            "Write-Output partial; Start-Sleep -Seconds 30"
        } else {
            "printf partial; sleep 30"
        };
        // PowerShell startup needs a few seconds on a loaded Windows runner;
        // a POSIX shell starts immediately. The command itself sleeps far
        // longer than either timeout.
        let timeout = if cfg!(windows) {
            Duration::from_secs(4)
        } else {
            Duration::from_millis(500)
        };
        let out = shell
            .run_with_timeout(command, &cancel, timeout)
            .await
            .unwrap();
        assert_eq!(out.exit_code, Some(124));
        assert!(out.output.contains("partial"), "{}", out.output);
        assert!(out.output.contains(TIMED_OUT), "{}", out.output);
    }

    #[tokio::test]
    async fn shell_large_output_spills() {
        let cancel = CancellationToken::new();
        let mut shell = test_shell();
        let command = if cfg!(windows) {
            "[Console]::Out.Write('x' * 150000)"
        } else {
            "head -c 150000 /dev/zero | tr '\\0' 'x'"
        };
        let out = shell.run(command, &cancel).await.unwrap();
        assert!(out.truncated, "{}", out.output);
        let path = out.full_output_path.expect("spill file");
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.chars().count(), 150_000);
        assert!(out.output.contains("chars omitted"));
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn shell_combines_stdout_and_stderr() {
        let cancel = CancellationToken::new();
        let mut shell = test_shell();
        let command = if cfg!(windows) {
            "Write-Output out; [Console]::Error.WriteLine('err')"
        } else {
            "printf out; printf err >&2"
        };
        let out = shell.run(command, &cancel).await.unwrap();
        assert!(out.output.contains("out"), "{:?}", out.output);
        assert!(out.output.contains("err"), "{:?}", out.output);
    }

    #[tokio::test]
    async fn shell_keeps_utf8_output() {
        let cancel = CancellationToken::new();
        let mut shell = test_shell();
        let command = if cfg!(windows) {
            "Write-Output '中文输出'"
        } else {
            "printf '中文输出'"
        };
        let out = shell.run(command, &cancel).await.unwrap();
        assert!(out.output.contains("中文输出"), "{:?}", out.output);
    }

    #[tokio::test]
    async fn shell_strips_ansi() {
        let cancel = CancellationToken::new();
        let mut shell = test_shell();
        let command = if cfg!(windows) {
            "Write-Output \"$([char]27)[31mred$([char]27)[0m\""
        } else {
            "printf '\\033[31mred\\033[0m'"
        };
        let out = shell.run(command, &cancel).await.unwrap();
        assert!(out.output.contains("red"), "{}", out.output);
        assert!(!out.output.contains('\u{1b}'), "{:?}", out.output);
    }

    #[tokio::test]
    async fn output_spill_keeps_full_text() {
        let text = "x".repeat(MAX_OUTPUT + 10);
        let mut collector = ShellCollector::new(&std::env::temp_dir());
        collector.append(&text);
        let (output, truncated, path, total) = collector.render("");
        assert!(truncated);
        assert_eq!(total, text.chars().count());
        assert!(output.contains("chars omitted"));
        let path = path.expect("spill file");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn output_reads_utf8_across_chunks() {
        let text = "中文输出".repeat(10);
        let bytes = text.as_bytes();
        let split = bytes.len() - 2;
        let mut decoder = encoding_rs::UTF_8.new_decoder();
        let mut out = String::new();
        decode_utf8(&mut decoder, &bytes[..split], &mut out, false);
        decode_utf8(&mut decoder, &bytes[split..], &mut out, false);
        decode_utf8(&mut decoder, &[], &mut out, true);
        assert_eq!(out, text);
    }

    #[test]
    fn shell_session_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Arc<ShellSession>>();
    }

    #[test]
    fn seed_state_restores_parent_cwd_and_env() {
        let dir = std::env::temp_dir().join(format!("pish-shell-seed-{}", uuid::Uuid::new_v4()));
        let workspace = dir.join("workspace");
        let parent_cwd = dir.join("parent-cwd");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&parent_cwd).unwrap();
        let mut shell = ShellSession::new(workspace.clone(), dir.join("state"));
        let mut env = HashMap::new();
        env.insert("PISH_PARENT_ENV".to_string(), "1".to_string());

        shell.seed_state(parent_cwd.clone(), Some(env.clone()));

        assert_eq!(shell.cwd(), parent_cwd);
        assert_eq!(shell.env_snapshot(), Some(env));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cwd_survives_reload_but_env_does_not() {
        let dir = std::env::temp_dir().join(format!("pish-shell-state-{}", uuid::Uuid::new_v4()));
        let workspace = dir.join("workspace");
        let moved = dir.join("moved");
        let state_dir = dir.join("state");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&moved).unwrap();

        let mut shell = ShellSession::new(workspace.clone(), state_dir.clone());
        let mut env = HashMap::new();
        env.insert("PISH_TEST_SECRET".to_string(), "hunter2".to_string());
        shell.seed_state(moved.clone(), Some(env));
        drop(shell);

        // A daemon restart or an LRU eviction rebuilds the session from disk.
        let reloaded = ShellSession::new(workspace, state_dir.clone());
        assert_eq!(reloaded.cwd(), moved);
        assert!(
            reloaded.env_snapshot().is_none(),
            "the environment can contain credentials and must stay in memory"
        );
        let state = std::fs::read_to_string(state_dir.join(SHELL_STATE_FILE)).unwrap();
        assert!(state.contains("moved"));
        assert!(!state.contains("hunter2"), "secret leaked into state.json");
        let _ = std::fs::remove_dir_all(dir);
    }
}
