//! Running cron scripts and monitors as child processes (no sandbox).

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
pub struct ScriptOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
    pub combined: String,
}

const MAX_SCRIPT_OUTPUT_BYTES: u64 = 1_000_000;

/// Read a child pipe without losing output to a non-UTF-8 byte sequence.
/// Invalid bytes become replacement characters; an oversized stream is capped.
async fn read_pipe_lossy<R>(pipe: Option<R>) -> String
where
    R: tokio::io::AsyncRead + Unpin,
{
    let Some(pipe) = pipe else {
        return String::new();
    };
    let mut bytes = Vec::new();
    let _ = pipe
        .take(MAX_SCRIPT_OUTPUT_BYTES)
        .read_to_end(&mut bytes)
        .await;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if bytes.len() as u64 >= MAX_SCRIPT_OUTPUT_BYTES {
        text.push_str("\n[output truncated]");
    }
    text
}
impl ScriptOutput {
    fn new(success: bool, stdout: String, stderr: String) -> Self {
        let combined = if stderr.trim().is_empty() {
            stdout.clone()
        } else if stdout.trim().is_empty() {
            stderr.clone()
        } else {
            format!("{}\n{}", stdout.trim_end(), stderr.trim_end())
        };
        Self {
            success,
            stdout,
            stderr,
            combined,
        }
    }

    fn failure(message: impl Into<String>) -> Self {
        Self::new(false, String::new(), message.into())
    }
}

/// Resolve a script argument: absolute as-is, relative under `<PISH_HOME>/scripts`.
pub fn resolve_script(scripts_dir: &Path, script: &str) -> PathBuf {
    let path = PathBuf::from(script);
    if path.is_absolute() {
        path
    } else {
        scripts_dir.join(path)
    }
}

/// Last non-empty stdout line asking the scheduler to skip the agent.
pub fn suppress_agent(stdout: &str) -> bool {
    let Some(line) = stdout.lines().rev().find(|line| !line.trim().is_empty()) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
        return false;
    };
    value.get("wakeAgent").and_then(serde_json::Value::as_bool) == Some(false)
}

/// Run a script with the configured interpreter, timeout, and cancellation.
pub async fn run_script(
    scripts_dir: &Path,
    script: &str,
    workdir: Option<&Path>,
    interpreter: Option<&str>,
    timeout: Option<Duration>,
    cancel: &CancellationToken,
) -> Result<ScriptOutput> {
    let path = resolve_script(scripts_dir, script);
    if !path.is_file() {
        return Ok(ScriptOutput::failure(format!(
            "脚本不存在: {}",
            path.display()
        )));
    }
    let (mut command, default_python) = build_command(&path, interpreter)?;
    configure(&mut command, workdir);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) if default_python => {
            // Unix images often ship only `python` or only `python3`.
            let mut retry = tokio::process::Command::new("python");
            retry.arg(&path);
            configure(&mut retry, workdir);
            match retry.spawn() {
                Ok(child) => child,
                Err(_) => {
                    return Ok(ScriptOutput::failure(format!(
                        "启动脚本失败（{}）: {err}",
                        path.display()
                    )));
                }
            }
        }
        Err(err) => {
            return Ok(ScriptOutput::failure(format!(
                "启动脚本失败（{}）: {err}",
                path.display()
            )));
        }
    };
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_task = tokio::spawn(read_pipe_lossy(stdout_pipe));
    let stderr_task = tokio::spawn(read_pipe_lossy(stderr_pipe));

    let deadline = timeout.map(|timeout| tokio::time::Instant::now() + timeout);
    enum Stop {
        Exit(std::io::Result<std::process::ExitStatus>),
        Timeout,
        Cancelled,
    }
    let stop = tokio::select! {
        _ = async {
            match deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending::<()>().await,
            }
        } => Stop::Timeout,
        _ = cancel.cancelled() => Stop::Cancelled,
        status = child.wait() => Stop::Exit(status),
    };

    let killed_reason = match stop {
        Stop::Exit(Ok(status)) => {
            let stdout = stdout_task.await.unwrap_or_default();
            let stderr = stderr_task.await.unwrap_or_default();
            return Ok(ScriptOutput::new(status.success(), stdout, stderr));
        }
        Stop::Exit(Err(err)) => {
            return Ok(ScriptOutput::failure(format!("等待脚本失败: {err}")));
        }
        Stop::Timeout => {
            crate::shell::kill_process_tree(&mut child).await;
            match timeout {
                Some(timeout) => format!("脚本超时（{}s）已终止", timeout.as_secs()),
                None => "脚本已终止".to_string(),
            }
        }
        Stop::Cancelled => {
            crate::shell::kill_process_tree(&mut child).await;
            "脚本已取消".to_string()
        }
    };

    let stdout = stdout_task.await.unwrap_or_default();
    let stderr = stderr_task.await.unwrap_or_default();
    let mut output = ScriptOutput::new(false, stdout, stderr);
    if !output.stderr.trim().is_empty() {
        output.stderr.push('\n');
    }
    output.stderr.push_str(&killed_reason);
    output.combined = if output.stdout.trim().is_empty() {
        output.stderr.clone()
    } else {
        format!("{}\n{}", output.stdout.trim_end(), output.stderr.trim_end())
    };
    Ok(output)
}

fn configure(command: &mut tokio::process::Command, workdir: Option<&Path>) {
    if let Some(dir) = workdir.filter(|dir| dir.is_dir()) {
        command.current_dir(dir);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        command.creation_flags(0x08000000);
    }
}

/// Build the command for `path`; the flag says the interpreter was the default
/// `python`, so a failed spawn may be retried with plain `python`.
fn build_command(
    path: &Path,
    interpreter: Option<&str>,
) -> Result<(tokio::process::Command, bool)> {
    if let Some(interpreter) = interpreter.map(str::trim).filter(|value| !value.is_empty()) {
        let mut command = tokio::process::Command::new(interpreter);
        command.arg(path);
        return Ok((command, false));
    }
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let result: std::io::Result<(tokio::process::Command, bool)> = match extension.as_str() {
        "py" | "pyw" => {
            let python = if cfg!(windows) { "python" } else { "python3" };
            let mut command = tokio::process::Command::new(python);
            command.arg(path);
            Ok((command, !cfg!(windows)))
        }
        "ps1" => {
            #[cfg(windows)]
            let mut command = tokio::process::Command::new(crate::shell::powershell_exe());
            #[cfg(not(windows))]
            let mut command = tokio::process::Command::new("pwsh");
            command.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]);
            command.arg(path);
            Ok((command, false))
        }
        "sh" | "bash" => {
            let mut command = tokio::process::Command::new("bash");
            command.arg(path);
            Ok((command, false))
        }
        _ => {
            #[cfg(windows)]
            {
                let mut command = tokio::process::Command::new("cmd");
                command.arg("/C").arg(path);
                Ok((command, false))
            }
            #[cfg(not(windows))]
            {
                Ok((tokio::process::Command::new(path), false))
            }
        }
    };
    result.with_context(|| format!("无法为 {} 构造命令", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scripts_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pish-cron-scripts-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Write a platform-appropriate script; the extension picks the interpreter.
    fn write_script(dir: &Path, stem: &str, unix: &str, windows: &str) -> String {
        if cfg!(windows) {
            let name = format!("{stem}.ps1");
            std::fs::write(dir.join(&name), windows).unwrap();
            name
        } else {
            let name = format!("{stem}.sh");
            std::fs::write(dir.join(&name), unix).unwrap();
            name
        }
    }

    #[tokio::test]
    async fn script_output_is_captured_and_wake_agent_detected() {
        let dir = scripts_dir();
        let name = write_script(
            &dir,
            "watchdog",
            "#!/usr/bin/env bash\necho watchdog-ok\n",
            "Write-Output watchdog-ok\n",
        );
        let output = run_script(
            &dir,
            &name,
            None,
            None,
            Some(Duration::from_secs(60)),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(output.success, "{output:?}");
        assert!(output.stdout.contains("watchdog-ok"), "{output:?}");
        assert!(!suppress_agent(&output.stdout));

        let quiet = "{\"wakeAgent\": false}\n";
        assert!(suppress_agent(quiet));
        assert!(suppress_agent(&format!("line\n{quiet}")));
        assert!(!suppress_agent("{\"wakeAgent\": true}"));
        assert!(!suppress_agent("plain output"));

        let missing = run_script(&dir, "nope.sh", None, None, None, &CancellationToken::new())
            .await
            .unwrap();
        assert!(!missing.success);
        assert!(missing.stderr.contains("脚本不存在"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn script_failure_reports_stderr() {
        let dir = scripts_dir();
        let name = write_script(
            &dir,
            "fail",
            "#!/usr/bin/env bash\necho boom >&2\nexit 3\n",
            "[Console]::Error.WriteLine('boom')\nexit 3\n",
        );
        let output = run_script(
            &dir,
            &name,
            None,
            None,
            Some(Duration::from_secs(60)),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(!output.success, "{output:?}");
        assert!(output.stderr.contains("boom"), "{output:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn timeout_kills_the_script() {
        let dir = scripts_dir();
        let name = write_script(
            &dir,
            "slow",
            "#!/usr/bin/env bash\nsleep 30\n",
            "Start-Sleep -Seconds 30\n",
        );
        let started = std::time::Instant::now();
        let output = run_script(
            &dir,
            &name,
            None,
            None,
            Some(Duration::from_millis(500)),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(!output.success, "{output:?}");
        assert!(output.stderr.contains("超时"), "{output:?}");
        assert!(started.elapsed() < Duration::from_secs(20));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn cancel_kills_the_script() {
        let dir = scripts_dir();
        let name = write_script(
            &dir,
            "cancel",
            "#!/usr/bin/env bash\nsleep 30\n",
            "Start-Sleep -Seconds 30\n",
        );
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            token.cancel();
        });
        let output = run_script(
            &dir,
            &name,
            None,
            None,
            Some(Duration::from_secs(60)),
            &cancel,
        )
        .await
        .unwrap();
        assert!(!output.success, "{output:?}");
        assert!(output.stderr.contains("取消"), "{output:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn invalid_utf8_output_is_preserved_lossily() {
        use tokio::io::AsyncWriteExt;

        let (mut writer, reader) = tokio::io::duplex(16);
        writer.write_all(&[0xff, 0xfe, b'o', b'k']).await.unwrap();
        drop(writer);
        let text = read_pipe_lossy(Some(reader)).await;
        assert!(text.contains('\u{FFFD}'), "{text:?}");
        assert!(text.contains("ok"), "{text:?}");
    }
}
