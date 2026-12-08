use anyhow::{Context, Result};
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{Mutex, Notify};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::session::{Session, SessionNotice};
use crate::store::Store;

const MAX_OUTPUT: usize = 100_000;
const MAX_PROCESSES: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProcessStatus {
    Running,
    Exited,
    Killed,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProcessInfo {
    pub id: String,
    pub command: String,
    pub pid: Option<u32>,
    pub status: ProcessStatus,
    pub exit_code: Option<i32>,
    pub started_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProcessOutput {
    #[serde(flatten)]
    pub info: ProcessInfo,
    pub output: String,
}

pub struct ProcessRequest {
    pub command: String,
    pub cwd: PathBuf,
    pub env: Option<HashMap<String, String>>,
    pub script_dir: PathBuf,
    pub notify: bool,
}

#[derive(Default)]
struct ReadersDone {
    remaining: AtomicUsize,
    notify: Notify,
}

impl ReadersDone {
    fn add(&self) {
        self.remaining.fetch_add(1, Ordering::SeqCst);
    }

    fn finish(&self) {
        if self.remaining.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.notify.notify_one();
        }
    }

    async fn wait(&self, timeout: Duration) {
        while self.remaining.load(Ordering::SeqCst) > 0 {
            let notified = self.notify.notified();
            if self.remaining.load(Ordering::SeqCst) == 0 {
                break;
            }
            if tokio::time::timeout(timeout, notified).await.is_err() {
                break;
            }
        }
    }
}

struct ProcessState {
    session_id: String,
    info: ProcessInfo,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    output: String,
    output_chars: usize,
    read_offset: usize,
    truncated: bool,
    script_path: Option<PathBuf>,
}

#[derive(Clone, Default)]
pub struct ProcessRegistry {
    inner: Arc<Mutex<HashMap<String, Arc<Mutex<ProcessState>>>>>,
    notice_tx: Option<UnboundedSender<SessionNotice>>,
}

impl ProcessRegistry {
    pub fn with_notice_sender(tx: UnboundedSender<SessionNotice>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            notice_tx: Some(tx),
        }
    }

    pub async fn start(
        &self,
        request: ProcessRequest,
        session: Arc<Session>,
        store: Store,
        origin: Option<String>,
    ) -> Result<ProcessInfo> {
        let ProcessRequest {
            command,
            cwd,
            env,
            script_dir,
            notify,
        } = request;
        self.prune().await;
        if self.inner.lock().await.len() >= MAX_PROCESSES {
            anyhow::bail!("后台进程过多（上限 {MAX_PROCESSES}）");
        }
        let id = format!("proc-{}", &Uuid::new_v4().to_string()[..8]);
        let session_id = session.id.clone();
        let script_path = stage_script(&script_dir, &command)?;
        let mut process = new_command(&script_path);
        process
            .current_dir(&cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(env) = &env {
            process.env_clear();
            process.envs(env);
        }
        #[cfg(unix)]
        process.process_group(0);
        #[cfg(windows)]
        {
            process.creation_flags(0x08000000);
        }

        let mut child = match process.spawn() {
            Ok(child) => child,
            Err(err) => {
                let _ = std::fs::remove_file(&script_path);
                return Err(err).with_context(|| {
                    format!("启动后台命令失败: {command}（工作目录 {}）", cwd.display())
                });
            }
        };
        let pid = child.id();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let info = ProcessInfo {
            id: id.clone(),
            command,
            pid,
            status: ProcessStatus::Running,
            exit_code: None,
            started_at: chrono::Local::now().to_rfc3339(),
        };
        let state = Arc::new(Mutex::new(ProcessState {
            session_id,
            info: info.clone(),
            child: Some(child),
            stdin,
            output: String::new(),
            output_chars: 0,
            read_offset: 0,
            truncated: false,
            script_path: Some(script_path),
        }));
        self.inner.lock().await.insert(id.clone(), state.clone());

        let readers_done = Arc::new(ReadersDone::default());
        if let Some(stdout) = stdout {
            let state = state.clone();
            let readers_done = readers_done.clone();
            readers_done.add();
            tokio::spawn(async move {
                read_stream(stdout, state).await;
                readers_done.finish();
            });
        }
        if let Some(stderr) = stderr {
            let state = state.clone();
            let readers_done = readers_done.clone();
            readers_done.add();
            tokio::spawn(async move {
                read_stream(stderr, state).await;
                readers_done.finish();
            });
        }

        let notice_tx = self.notice_tx.clone();
        tokio::spawn(watch_process(
            state,
            session,
            store,
            notice_tx,
            origin,
            readers_done,
            notify,
        ));
        Ok(info)
    }

    pub async fn list(&self) -> Vec<ProcessInfo> {
        let states = {
            let inner = self.inner.lock().await;
            inner.values().cloned().collect::<Vec<_>>()
        };
        let mut rows = Vec::with_capacity(states.len());
        for state in states {
            rows.push(state.lock().await.info.clone());
        }
        rows.sort_by(|left, right| left.started_at.cmp(&right.started_at));
        rows
    }

    /// Status plus only the output produced since the previous poll.
    pub async fn poll(&self, id: &str) -> Result<ProcessOutput> {
        let state = self.state(id).await?;
        let mut state = state.lock().await;
        let fresh = output_since(&state.output, state.read_offset);
        state.read_offset = state.output_chars;
        let output = strip_ansi_escapes::strip_str(&fresh);
        let output = if state.truncated {
            format!("[...truncated...]\n{output}")
        } else {
            output
        };
        Ok(ProcessOutput {
            info: state.info.clone(),
            output,
        })
    }

    /// Paged output: `offset` lines skipped, then `limit` lines returned.
    pub async fn log(
        &self,
        id: &str,
        offset: Option<usize>,
        limit: Option<usize>,
    ) -> Result<ProcessOutput> {
        let state = self.state(id).await?;
        let state = state.lock().await;
        let output = stripped_output(&state);
        let page = page_lines(
            &output,
            offset.unwrap_or(0),
            limit.unwrap_or(200).clamp(1, 5000),
        );
        Ok(ProcessOutput {
            info: state.info.clone(),
            output: page,
        })
    }

    /// Block until the process finishes, `timeout` elapses, or the turn is
    /// cancelled. The bool is `true` when the wait timed out.
    pub async fn wait(
        &self,
        id: &str,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<(ProcessOutput, bool)> {
        let shared = self.state(id).await?;
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if cancel.is_cancelled() {
                anyhow::bail!("命令已中断");
            }
            {
                let state = shared.lock().await;
                if state.info.status != ProcessStatus::Running {
                    return Ok((process_snapshot(&state), false));
                }
            }
            if tokio::time::Instant::now() >= deadline {
                let state = shared.lock().await;
                return Ok((process_snapshot(&state), true));
            }
            tokio::select! {
                _ = cancel.cancelled() => anyhow::bail!("命令已中断"),
                _ = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
        }
    }

    /// Kill every running background process owned by one session. The watcher
    /// sees a non-running state and exits without publishing a notice.
    pub async fn kill_session(&self, session_id: &str) -> usize {
        let inner = self.inner.lock().await;
        let mut killed = 0usize;
        for state in inner.values() {
            let mut state = state.lock().await;
            if state.info.status != ProcessStatus::Running || state.session_id != session_id {
                continue;
            }
            if let Some(mut child) = state.child.take() {
                crate::shell::kill_process_tree(&mut child).await;
            }
            state.stdin.take();
            state.info.status = ProcessStatus::Killed;
            state.info.exit_code = None;
            if let Some(path) = state.script_path.take() {
                let _ = std::fs::remove_file(path);
            }
            killed += 1;
        }
        killed
    }

    /// Write raw text to the process stdin; `submit` appends a newline.
    pub async fn write(&self, id: &str, data: &str, submit: bool) -> Result<()> {
        let state = self.state(id).await?;
        let mut state = state.lock().await;
        let stdin = state
            .stdin
            .as_mut()
            .with_context(|| format!("进程 stdin 已关闭或不可用: {id}"))?;
        stdin.write_all(data.as_bytes()).await?;
        if submit {
            stdin.write_all(b"\n").await?;
        }
        stdin.flush().await?;
        Ok(())
    }

    /// Close the process stdin (EOF) without killing the process.
    pub async fn close(&self, id: &str) -> Result<()> {
        let state = self.state(id).await?;
        let mut state = state.lock().await;
        state.stdin.take();
        Ok(())
    }

    pub async fn kill(&self, id: &str) -> Result<ProcessInfo> {
        let state = self.state(id).await?;
        let mut state = state.lock().await;
        if state.info.status != ProcessStatus::Running {
            return Ok(state.info.clone());
        }
        if let Some(mut child) = state.child.take() {
            crate::shell::kill_process_tree(&mut child).await;
        }
        state.stdin.take();
        state.info.status = ProcessStatus::Killed;
        if let Some(path) = state.script_path.take() {
            let _ = std::fs::remove_file(path);
        }
        Ok(state.info.clone())
    }

    async fn state(&self, id: &str) -> Result<Arc<Mutex<ProcessState>>> {
        self.inner
            .lock()
            .await
            .get(id)
            .cloned()
            .with_context(|| format!("未找到后台进程: {id}"))
    }

    async fn prune(&self) {
        let states = {
            let inner = self.inner.lock().await;
            if inner.len() < MAX_PROCESSES {
                return;
            }
            inner
                .iter()
                .map(|(id, state)| (id.clone(), state.clone()))
                .collect::<Vec<_>>()
        };

        let mut completed = Vec::new();
        for (id, state) in states {
            let info = state.lock().await.info.clone();
            if info.status != ProcessStatus::Running {
                completed.push((info.started_at, id));
            }
        }
        completed.sort();

        let mut inner = self.inner.lock().await;
        for (_, id) in completed {
            if inner.len() < MAX_PROCESSES {
                break;
            }
            inner.remove(&id);
        }
    }
}

fn new_command(script: &Path) -> Command {
    #[cfg(windows)]
    {
        let mut process = Command::new(crate::shell::powershell_exe());
        process
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(script);
        process
    }
    #[cfg(not(windows))]
    {
        let mut process = Command::new("bash");
        process.args(["--noprofile", "--norc"]).arg(script);
        process
    }
}

fn stage_script(dir: &Path, command: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("无法创建后台脚本目录: {}", dir.display()))?;
    crate::shell::restrict_dir(dir);
    let (extension, script) = if cfg!(windows) {
        let script = format!(
            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8\n\
             $OutputEncoding = [System.Text.Encoding]::UTF8\n\
             $global:LASTEXITCODE = $null\n\
             & {{\n{command}\n$global:__PISH_EXIT = if ($null -ne $LASTEXITCODE) {{ $LASTEXITCODE }} elseif ($?) {{ 0 }} else {{ 1 }}\n}} 2>&1\n\
             exit $global:__PISH_EXIT\n"
        );
        ("ps1", script)
    } else {
        ("sh", format!("{{\n{command}\n}} 2>&1\nexit $?\n"))
    };
    let path = dir.join(format!("bg-{}.{extension}", Uuid::new_v4().simple()));
    let mut bytes = Vec::with_capacity(script.len() + 3);
    if cfg!(windows) {
        bytes.extend_from_slice("\u{feff}".as_bytes());
    }
    bytes.extend_from_slice(script.as_bytes());
    crate::shell::write_private(&path, &bytes)?;
    Ok(path)
}

async fn read_stream<R>(mut reader: R, state: Arc<Mutex<ProcessState>>)
where
    R: AsyncRead + Unpin,
{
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
        crate::shell::decode_utf8(&mut decoder, &buf[..n], &mut text, false);
        if !text.is_empty() {
            let mut state = state.lock().await;
            append_output(&mut state, &text);
        }
    }
    text.clear();
    crate::shell::decode_utf8(&mut decoder, &[], &mut text, true);
    if !text.is_empty() {
        let mut state = state.lock().await;
        append_output(&mut state, &text);
    }
}

fn append_output(state: &mut ProcessState, text: &str) {
    state.output.push_str(text);
    state.output_chars += text.chars().count();
    if state.output_chars > MAX_OUTPUT {
        let skip = state.output_chars - MAX_OUTPUT;
        let end = state
            .output
            .char_indices()
            .nth(skip)
            .map(|(index, _)| index)
            .unwrap_or(state.output.len());
        state.output.drain(..end);
        state.output_chars = MAX_OUTPUT;
        state.truncated = true;
    }
}

fn stripped_output(state: &ProcessState) -> String {
    let output = strip_ansi_escapes::strip_str(&state.output);
    if state.truncated {
        format!("[...truncated...]\n{output}")
    } else {
        output
    }
}

fn process_snapshot(state: &ProcessState) -> ProcessOutput {
    ProcessOutput {
        info: state.info.clone(),
        output: stripped_output(state),
    }
}

fn output_since(output: &str, offset: usize) -> String {
    output.chars().skip(offset).collect()
}

fn page_lines(output: &str, offset: usize, limit: usize) -> String {
    output
        .lines()
        .skip(offset)
        .take(limit)
        .collect::<Vec<_>>()
        .join("\n")
}

async fn watch_process(
    state: Arc<Mutex<ProcessState>>,
    session: Arc<Session>,
    store: Store,
    notice_tx: Option<UnboundedSender<SessionNotice>>,
    origin: Option<String>,
    readers_done: Arc<ReadersDone>,
    notify_on_complete: bool,
) {
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let finished = {
            let mut state = state.lock().await;
            if state.info.status != ProcessStatus::Running {
                if let Some(path) = state.script_path.take() {
                    let _ = std::fs::remove_file(path);
                }
                return;
            }
            let next = match state.child.as_mut() {
                Some(child) => match child.try_wait() {
                    Ok(Some(status)) => Some((ProcessStatus::Exited, status.code())),
                    Ok(None) => None,
                    Err(_) => Some((ProcessStatus::Exited, None)),
                },
                None => Some((ProcessStatus::Exited, None)),
            };
            if let Some((status, code)) = next {
                state.info.status = status;
                state.info.exit_code = code;
                state.child = None;
                state.stdin.take();
                Some((state.info.clone(), state.script_path.take()))
            } else {
                None
            }
        };

        if let Some((info, script_path)) = finished {
            if let Some(path) = script_path {
                let _ = std::fs::remove_file(path);
            }
            readers_done.wait(Duration::from_secs(2)).await;
            if notify_on_complete {
                notify(session, store, state, &info, notice_tx, origin).await;
            }
            return;
        }
    }
}

async fn notify(
    session: Arc<Session>,
    store: Store,
    state: Arc<Mutex<ProcessState>>,
    info: &ProcessInfo,
    notice_tx: Option<UnboundedSender<SessionNotice>>,
    origin: Option<String>,
) {
    let (tail, truncated) = {
        let state = state.lock().await;
        let tail = state
            .output
            .chars()
            .rev()
            .take(2000)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>();
        (strip_ansi_escapes::strip_str(&tail), state.truncated)
    };
    let note = if truncated {
        "\n（输出已截断）"
    } else {
        ""
    };
    let text = format!(
        "[IMPORTANT: 后台进程 {} 结束] exit={:?}\n命令: {}\n输出尾部:\n{}{}",
        info.id, info.exit_code, info.command, tail, note
    );
    if let Some(tx) = notice_tx {
        let notice = SessionNotice {
            session_id: session.id.clone(),
            origin,
            text: text.clone(),
            delivery_id: None,
        };
        if tx.send(notice).is_ok() {
            return;
        }
        log::warn!("后台进程通知 channel 已关闭，改为直接写会话");
    }
    if let Err(err) = session.push_message(&store, "user", &text).await {
        log::warn!("写入后台进程通知失败: {err:#}");
        return;
    }
    let _ = store.touch_session(&session.id).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_state() -> ProcessState {
        ProcessState {
            session_id: "s".to_string(),
            info: ProcessInfo {
                id: "proc-test".to_string(),
                command: "test".to_string(),
                pid: None,
                status: ProcessStatus::Running,
                exit_code: None,
                started_at: String::new(),
            },
            child: None,
            stdin: None,
            output: String::new(),
            output_chars: 0,
            read_offset: 0,
            truncated: false,
            script_path: None,
        }
    }

    #[test]
    fn poll_returns_only_new_output() {
        assert_eq!(output_since("abcdef", 3), "def");
        assert_eq!(output_since("abcdef", 6), "");
        assert_eq!(page_lines("a\nb\nc", 1, 1), "b");
        assert_eq!(page_lines("a\nb\nc", 2, 5), "c");
        assert_eq!(page_lines("a\nb\nc", 0, 2), "a\nb");
    }

    #[tokio::test]
    async fn output_reads_without_newline() {
        use tokio::io::AsyncWriteExt;
        let (mut writer, reader) = tokio::io::duplex(64);
        writer.write_all(b"partial").await.unwrap();
        drop(writer);
        let state = Arc::new(Mutex::new(test_state()));
        read_stream(reader, state.clone()).await;
        assert_eq!(state.lock().await.output, "partial");
    }

    #[test]
    fn output_keeps_tail() {
        let mut state = test_state();
        append_output(&mut state, &"a".repeat(MAX_OUTPUT + 10));
        assert!(state.truncated);
        assert_eq!(state.output.chars().count(), MAX_OUTPUT);
        assert!(state.output.ends_with('a'));
        append_output(&mut state, "b");
        assert_eq!(state.output.chars().count(), MAX_OUTPUT);
        assert!(state.output.ends_with('b'));
    }
}
