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

use crate::channel::ChannelRoute;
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
    /// The retained in-memory output dropped its beginning (or a page was
    /// bounded). When true, `full_output_path` points to the spill file.
    pub truncated: bool,
    pub full_output_path: Option<PathBuf>,
}

/// WebUI-tailored log view: retained output tail plus whether older text was
/// omitted or the in-memory buffer already dropped the beginning.
pub struct ProcessLogTail {
    pub info: ProcessInfo,
    pub output: String,
    pub truncated: bool,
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
    /// Shared stdin pipe. The inner mutex serializes writers without holding
    /// the process-state lock across a full pipe; a cancelled write leaves the
    /// handle in place instead of closing the child's stdin.
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    /// The last `MAX_OUTPUT` characters the process produced.
    output: String,
    /// Characters produced so far; monotonic, never clamped, so a poll that
    /// lags behind a truncation can still tell what it has already read.
    output_chars: usize,
    /// Characters currently held in `output` (always `<= MAX_OUTPUT`).
    buffer_chars: usize,
    /// Character position in the cumulative output a poll has consumed.
    read_offset: usize,
    truncated: bool,
    /// On-demand spill file: created the first time output exceeds
    /// `MAX_OUTPUT`, so the full history remains readable through `process log`.
    spill: Option<crate::spill::Spill>,
    spill_failed: bool,
    spill_dir: Option<PathBuf>,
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
        origin: Option<ChannelRoute>,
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
        let info = ProcessInfo {
            id: id.clone(),
            command,
            pid,
            status: ProcessStatus::Running,
            exit_code: None,
            started_at: chrono::Local::now().to_rfc3339(),
        };
        log::info!(
            "后台进程启动: 编号={id} 会话={session_id} pid={pid:?} 目录={} 命令前缀={}",
            cwd.display(),
            info.command
                .chars()
                .take(120)
                .collect::<String>()
                .replace(['\n', '\r'], " "),
        );
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let state = Arc::new(Mutex::new(ProcessState {
            session_id,
            info: info.clone(),
            child: Some(child),
            stdin: Arc::new(Mutex::new(stdin)),
            output: String::new(),
            output_chars: 0,
            buffer_chars: 0,
            read_offset: 0,
            truncated: false,
            spill: None,
            spill_failed: false,
            spill_dir: Some(script_dir.join("spill")),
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

    #[cfg(test)]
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

    /// Processes owned by one session. Used by the WebUI surface so a
    /// conversation can inspect only terminals it started.
    pub async fn list_for_session(&self, session_id: &str) -> Vec<ProcessInfo> {
        let states = {
            let inner = self.inner.lock().await;
            inner.values().cloned().collect::<Vec<_>>()
        };
        let mut rows = Vec::with_capacity(states.len());
        for state in states {
            let state = state.lock().await;
            if state.session_id == session_id {
                rows.push(state.info.clone());
            }
        }
        rows.sort_by(|left, right| left.started_at.cmp(&right.started_at));
        rows
    }

    /// Status plus only the output produced since the previous poll.
    #[cfg(test)]
    pub async fn poll(&self, id: &str) -> Result<ProcessOutput> {
        poll_state(self.state(id).await?).await
    }

    /// Status plus only the output produced since the previous poll, limited
    /// to a process owned by `session_id`.
    pub async fn poll_for_session(&self, session_id: &str, id: &str) -> Result<ProcessOutput> {
        poll_state(self.state_for_session(session_id, id).await?).await
    }

    /// Paged output: `offset` lines skipped, then `limit` lines returned.
    #[cfg(test)]
    pub async fn log(
        &self,
        id: &str,
        offset: Option<usize>,
        limit: Option<usize>,
    ) -> Result<ProcessOutput> {
        log_state(self.state(id).await?, offset, limit).await
    }

    /// Paged output limited to a process owned by `session_id`.
    pub async fn log_for_session(
        &self,
        session_id: &str,
        id: &str,
        offset: Option<usize>,
        limit: Option<usize>,
    ) -> Result<ProcessOutput> {
        log_state(self.state_for_session(session_id, id).await?, offset, limit).await
    }

    /// Block until the process finishes, `timeout` elapses, or the turn is
    /// cancelled. The bool is `true` when the wait timed out.
    #[cfg(test)]
    pub async fn wait(
        &self,
        id: &str,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<(ProcessOutput, bool)> {
        wait_state(self.state(id).await?, timeout, cancel).await
    }

    /// Wait for a process owned by `session_id`.
    pub async fn wait_for_session(
        &self,
        session_id: &str,
        id: &str,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<(ProcessOutput, bool)> {
        wait_state(
            self.state_for_session(session_id, id).await?,
            timeout,
            cancel,
        )
        .await
    }

    /// Kill every running background process owned by one session. The watcher
    /// sees a non-running state and exits without publishing a notice.
    pub async fn kill_session(&self, session_id: &str) -> usize {
        // Copy the handles before locking any state: the registry lock must not
        // be held across the process-tree kill.
        let states: Vec<Arc<Mutex<ProcessState>>> = {
            let inner = self.inner.lock().await;
            inner.values().cloned().collect()
        };
        let mut killed = 0usize;
        for state in states {
            let mut state = state.lock().await;
            if state.session_id == session_id && kill_state_locked(&mut state).await {
                killed += 1;
            }
        }
        killed
    }

    /// Kill every running background process, whoever owns it. Shutdown uses
    /// this so no child outlives the daemon.
    pub async fn kill_all(&self) -> usize {
        let states: Vec<Arc<Mutex<ProcessState>>> = {
            let inner = self.inner.lock().await;
            inner.values().cloned().collect()
        };
        let mut killed = 0usize;
        for state in states {
            let mut state = state.lock().await;
            if kill_state_locked(&mut state).await {
                killed += 1;
            }
        }
        killed
    }

    /// Write raw text to the process stdin; `submit` appends a newline.
    #[cfg(test)]
    pub async fn write(&self, id: &str, data: &str, submit: bool) -> Result<()> {
        let state = self.state(id).await?;
        write_state(state, data, submit).await
    }

    /// Close the process stdin (EOF) without killing the process.
    #[cfg(test)]
    pub async fn close(&self, id: &str) -> Result<()> {
        let state = self.state(id).await?;
        close_state(state).await
    }

    #[cfg(test)]
    pub async fn kill(&self, id: &str) -> Result<ProcessInfo> {
        let state = self.state(id).await?;
        let mut state = state.lock().await;
        kill_state_locked(&mut state).await;
        Ok(state.info.clone())
    }

    pub async fn log_tail_for_session(
        &self,
        session_id: &str,
        id: &str,
        limit: Option<usize>,
    ) -> Result<ProcessLogTail> {
        let state = self.state_for_session(session_id, id).await?;
        let state = state.lock().await;
        let output = stripped_output(&state);
        let lines = output.lines().collect::<Vec<_>>();
        let limit = limit.unwrap_or(1000).clamp(1, 2000);
        let truncated = state.truncated || lines.len() > limit;
        let start = lines.len().saturating_sub(limit);
        let output = if lines.is_empty() {
            String::new()
        } else {
            lines[start..].join("\n")
        };
        Ok(ProcessLogTail {
            info: state.info.clone(),
            output,
            truncated,
        })
    }

    pub async fn kill_for_session(&self, session_id: &str, id: &str) -> Result<ProcessInfo> {
        let state = self.state_for_session(session_id, id).await?;
        let mut state = state.lock().await;
        kill_state_locked(&mut state).await;
        Ok(state.info.clone())
    }

    pub async fn write_for_session(
        &self,
        session_id: &str,
        id: &str,
        data: &str,
        submit: bool,
    ) -> Result<()> {
        let state = self.state_for_session(session_id, id).await?;
        write_state(state, data, submit).await
    }

    pub async fn close_for_session(&self, session_id: &str, id: &str) -> Result<()> {
        let state = self.state_for_session(session_id, id).await?;
        close_state(state).await
    }

    async fn state(&self, id: &str) -> Result<Arc<Mutex<ProcessState>>> {
        self.inner
            .lock()
            .await
            .get(id)
            .cloned()
            .with_context(|| format!("未找到后台进程: {id}"))
    }

    async fn state_for_session(
        &self,
        session_id: &str,
        id: &str,
    ) -> Result<Arc<Mutex<ProcessState>>> {
        let state = self.state(id).await?;
        let owned = {
            let state = state.lock().await;
            state.session_id == session_id
        };
        if !owned {
            anyhow::bail!("未找到后台进程: {id}");
        }
        Ok(state)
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

async fn poll_state(state: Arc<Mutex<ProcessState>>) -> Result<ProcessOutput> {
    let mut state = state.lock().await;
    let fresh = take_poll_output(&mut state);
    let output = strip_ansi_escapes::strip_str(&fresh);
    let output = if state.truncated {
        format!("[...truncated...]\n{output}")
    } else {
        output
    };
    Ok(ProcessOutput {
        info: state.info.clone(),
        output,
        truncated: state.truncated,
        full_output_path: spill_path(&state),
    })
}

async fn log_state(
    state: Arc<Mutex<ProcessState>>,
    offset: Option<usize>,
    limit: Option<usize>,
) -> Result<ProcessOutput> {
    let (info, truncated, full_output_path, fallback) = {
        let mut state = state.lock().await;
        if let Some(spill) = state.spill.as_mut() {
            spill.flush();
        }
        (
            state.info.clone(),
            state.truncated,
            spill_path(&state),
            stripped_output(&state),
        )
    };
    let output = match &full_output_path {
        Some(path) => match std::fs::read_to_string(path) {
            Ok(raw) => strip_ansi_escapes::strip_str(&raw),
            Err(err) => {
                log::warn!("读取后台进程输出文件失败 {}: {err}", path.display());
                fallback
            }
        },
        None => fallback,
    };
    let page = page_lines(
        &output,
        offset.unwrap_or(0),
        limit.unwrap_or(200).clamp(1, 5000),
    );
    Ok(ProcessOutput {
        info,
        output: page,
        truncated,
        full_output_path,
    })
}

async fn wait_state(
    shared: Arc<Mutex<ProcessState>>,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<(ProcessOutput, bool)> {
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

async fn write_state(state: Arc<Mutex<ProcessState>>, data: &str, submit: bool) -> Result<()> {
    let (id, stdin) = {
        let state = state.lock().await;
        (state.info.id.clone(), state.stdin.clone())
    };
    let mut guard = stdin.lock().await;
    let stdin = guard
        .as_mut()
        .with_context(|| format!("进程 stdin 已关闭或不可用: {id}"))?;
    stdin.write_all(data.as_bytes()).await?;
    if submit {
        stdin.write_all(b"\n").await?;
    }
    stdin.flush().await?;
    Ok(())
}

async fn close_state(state: Arc<Mutex<ProcessState>>) -> Result<()> {
    let stdin = {
        let state = state.lock().await;
        state.stdin.clone()
    };
    let mut guard = stdin.lock().await;
    *guard = None;
    Ok(())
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

/// Kill one process while its state lock is held. Returns whether it was
/// actually running, so callers count real kills only.
async fn kill_state_locked(state: &mut ProcessState) -> bool {
    if state.info.status != ProcessStatus::Running {
        return false;
    }
    if let Some(mut child) = state.child.take() {
        crate::shell::kill_process_tree(&mut child).await;
    }
    state.info.status = ProcessStatus::Killed;
    state.info.exit_code = None;
    log::info!(
        "后台进程已终止: 编号={} 会话={} pid={:?}",
        state.info.id,
        state.session_id,
        state.info.pid,
    );
    if let Some(path) = state.script_path.take() {
        let _ = std::fs::remove_file(path);
    }
    let stdin = state.stdin.clone();
    // Kill must not wait for a blocked writer; if the writer is still in
    // flight the killed child closes the read end and the write fails shortly.
    if let Ok(mut guard) = tokio::time::timeout(Duration::from_millis(500), stdin.lock()).await {
        *guard = None;
    }
    true
}

fn append_output(state: &mut ProcessState, text: &str) {
    if text.is_empty() {
        return;
    }
    let added = text.chars().count();
    // Start spilling on the first append that would overflow the retained
    // buffer. At this point `output_chars == buffer_chars` (nothing has been
    // dropped yet), so `state.output` still holds the complete output so far.
    if state.spill.is_none()
        && !state.spill_failed
        && state.output_chars == state.buffer_chars
        && state.buffer_chars.saturating_add(added) > MAX_OUTPUT
        && let Some(dir) = state.spill_dir.clone()
    {
        crate::spill::prune_spills(&dir);
        match crate::spill::Spill::for_process(&dir, &state.info.id) {
            Ok(mut spill) => {
                spill.write(&state.output);
                state.spill = Some(spill);
            }
            Err(err) => {
                state.spill_failed = true;
                log::warn!("无法创建后台进程输出落盘文件: {err:#}");
            }
        }
    }
    if let Some(spill) = &mut state.spill {
        spill.write(text);
    }
    state.output.push_str(text);
    state.output_chars = state.output_chars.saturating_add(added);
    state.buffer_chars = state.buffer_chars.saturating_add(added);
    if state.buffer_chars > MAX_OUTPUT {
        let skip = state.buffer_chars - MAX_OUTPUT;
        let end = state
            .output
            .char_indices()
            .nth(skip)
            .map(|(index, _)| index)
            .unwrap_or(state.output.len());
        state.output.drain(..end);
        state.buffer_chars = MAX_OUTPUT;
        state.truncated = true;
    }
}

fn spill_path(state: &ProcessState) -> Option<PathBuf> {
    state
        .truncated
        .then(|| state.spill.as_ref().map(|spill| spill.path().to_path_buf()))
        .flatten()
}

/// Output produced since the previous poll, mapped from the cumulative
/// positions onto the retained window. Once the read pointer falls behind the
/// window, everything still buffered is new.
fn take_poll_output(state: &mut ProcessState) -> String {
    let buffer_start = state.output_chars.saturating_sub(state.buffer_chars);
    let start = state.read_offset.saturating_sub(buffer_start);
    let fresh = output_since(&state.output, start);
    state.read_offset = state.output_chars;
    fresh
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
        truncated: state.truncated,
        full_output_path: spill_path(state),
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
    origin: Option<ChannelRoute>,
    readers_done: Arc<ReadersDone>,
    notify_on_complete: bool,
) {
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let mut stdin_to_close = None;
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
                stdin_to_close = Some(state.stdin.clone());
                Some((state.info.clone(), state.script_path.take()))
            } else {
                None
            }
        };
        if let Some(stdin) = stdin_to_close {
            let mut guard = stdin.lock().await;
            *guard = None;
        }

        if let Some((info, script_path)) = finished {
            log::info!(
                "后台进程已退出: 编号={} 会话={} 状态={:?} 退出码={:?}",
                info.id,
                session.id,
                info.status,
                info.exit_code,
            );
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
    origin: Option<ChannelRoute>,
) {
    let (tail, truncated, full_output_path) = {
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
        (
            strip_ansi_escapes::strip_str(&tail),
            state.truncated,
            spill_path(&state),
        )
    };
    let note = if truncated {
        match full_output_path {
            Some(path) => format!(
                "\n（输出已截断；完整输出保存于 {}，可用 read_file 或 process log 读取）",
                path.display()
            ),
            None => "\n（输出已截断）".to_string(),
        }
    } else {
        String::new()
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
            stdin: Arc::new(Mutex::new(None)),
            output: String::new(),
            output_chars: 0,
            buffer_chars: 0,
            read_offset: 0,
            truncated: false,
            spill: None,
            spill_failed: false,
            spill_dir: None,
            script_path: None,
        }
    }

    #[tokio::test]
    async fn process_output_spills_and_log_pages_full_history() {
        let dir = std::env::temp_dir().join(format!("pish-process-spill-{}", Uuid::new_v4()));
        let mut initial = test_state();
        initial.info.id = "proc-spill".to_string();
        initial.spill_dir = Some(dir.join("spill"));
        let state = Arc::new(Mutex::new(initial));
        let body = format!("{}\nEND-MARKER\n", "a".repeat(MAX_OUTPUT + 10));
        {
            let mut state = state.lock().await;
            append_output(&mut state, &body);
        }
        let path = {
            let state = state.lock().await;
            spill_path(&state).expect("spill path")
        };
        assert!(path.ends_with("proc-proc-spill.log"), "{path:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);

        let head = log_state(state.clone(), Some(0), Some(1)).await.unwrap();
        assert!(head.truncated);
        assert_eq!(head.full_output_path.as_deref(), Some(path.as_path()));
        assert_eq!(head.output, "a".repeat(MAX_OUTPUT + 10));
        let tail = log_state(state.clone(), Some(1), Some(1)).await.unwrap();
        assert_eq!(tail.output, "END-MARKER");

        let polled = poll_state(state).await.unwrap();
        assert!(polled.truncated);
        assert!(
            polled.output.starts_with("[...truncated...]\n"),
            "{}",
            polled.output
        );
        assert!(polled.output.contains("END-MARKER"), "{}", polled.output);
        assert_eq!(polled.full_output_path.as_deref(), Some(path.as_path()));
        let _ = std::fs::remove_dir_all(dir);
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
        assert_eq!(state.output_chars, MAX_OUTPUT + 10);
        assert_eq!(state.buffer_chars, MAX_OUTPUT);
        assert_eq!(state.output.chars().count(), MAX_OUTPUT);
        assert!(state.output.ends_with('a'));
        append_output(&mut state, "b");
        assert_eq!(state.output_chars, MAX_OUTPUT + 11);
        assert_eq!(state.buffer_chars, MAX_OUTPUT);
        assert_eq!(state.output.chars().count(), MAX_OUTPUT);
        assert!(state.output.ends_with('b'));
    }

    #[tokio::test]
    async fn kill_all_marks_every_session() {
        let registry = ProcessRegistry::default();
        {
            let mut inner = registry.inner.lock().await;
            for index in 0..2 {
                let mut state = test_state();
                state.session_id = format!("session-{index}");
                inner.insert(format!("proc-{index}"), Arc::new(Mutex::new(state)));
            }
        }
        assert_eq!(registry.kill_all().await, 2);
        for info in registry.list().await {
            assert_eq!(info.status, ProcessStatus::Killed);
        }
    }

    #[test]
    fn poll_after_truncation_sees_new_tail() {
        let mut state = test_state();
        // 150k characters: the poll starts 50k behind the retained window.
        let produced = "a".repeat(150_000);
        append_output(&mut state, &produced);
        assert_eq!(state.output_chars, produced.chars().count());
        let first = take_poll_output(&mut state);
        assert_eq!(first.chars().count(), MAX_OUTPUT);
        assert_eq!(state.read_offset, state.output_chars);

        append_output(&mut state, "NEW");
        let second = take_poll_output(&mut state);
        assert!(
            second.contains("NEW"),
            "output appended after a truncation is still new: {second:?}"
        );
        assert_eq!(second.trim(), "NEW");
        assert_eq!(state.read_offset, state.output_chars);
    }
}
