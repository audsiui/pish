use super::*;

use super::session_view::compaction_text;
use super::session_view::init_session;
use super::session_view::resume_recap_lines;
use super::stream::handle_command_async;
pub(crate) trait LineSink {
    fn line(&mut self, text: &str);
}

pub(crate) enum Printer {
    External(Box<dyn rustyline::ExternalPrinter>),
    Stdout,
}

impl Printer {
    pub(crate) fn line(&mut self, text: &str) {
        match self {
            // `ExternalPrinter::print` does not add a trailing newline.
            Self::External(printer) => {
                let _ = printer.print(format!("{text}\n"));
            }
            Self::Stdout => println!("{text}"),
        }
    }
}

impl LineSink for Printer {
    fn line(&mut self, text: &str) {
        Printer::line(self, text);
    }
}

pub(crate) enum InputEvent {
    Line(String),
    Eof,
}

pub(crate) fn input_thread(
    mut editor: rustyline::DefaultEditor,
    history_path: PathBuf,
    tx: tokio::sync::mpsc::UnboundedSender<InputEvent>,
) {
    loop {
        match editor.readline("pish> ") {
            Ok(line) => {
                let line = line.trim().to_string();
                if line.is_empty() {
                    continue;
                }
                let _ = editor.add_history_entry(line.as_str());
                // Persist every line: /quit must not lose the history.
                let _ = editor.save_history(&history_path);
                if tx.send(InputEvent::Line(line)).is_err() {
                    break;
                }
            }
            Err(rustyline::error::ReadlineError::Interrupted) => continue,
            Err(rustyline::error::ReadlineError::Eof) => {
                let _ = editor.save_history(&history_path);
                let _ = tx.send(InputEvent::Eof);
                break;
            }
            Err(_) => {
                let _ = editor.save_history(&history_path);
                let _ = tx.send(InputEvent::Eof);
                break;
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PendingPrompt {
    id: String,
    question: String,
    choices: Vec<String>,
    multi_select: bool,
    index: usize,
    total: usize,
    /// The user picked "Other" (or the question is open-ended): the next line
    /// is the answer verbatim.
    awaiting_text: bool,
}

pub(crate) struct CliDriver {
    pub(crate) session_id: String,
    pub(crate) active_turn: Option<String>,
    pub(crate) active_compaction: Option<String>,
    /// One compaction warning per turn; the compression gate reports every
    /// round, the user needs to read it once.
    compaction_warned: bool,
    pub(crate) submissions: std::collections::HashSet<String>,
    /// Notice streams this connection already subscribed to. Re-subscribing on
    /// the same connection would spawn a second forwarder and print every
    /// result twice, so repeated `/resume` of one session is a no-op.
    watched_notices: std::collections::HashSet<String>,
    pub(crate) pending_clarify: Option<PendingPrompt>,
    line: String,
    at_line_start: bool,
}

impl CliDriver {
    pub(crate) fn new(session_id: String) -> Self {
        Self {
            session_id,
            active_turn: None,
            active_compaction: None,
            compaction_warned: false,
            submissions: std::collections::HashSet::new(),
            watched_notices: std::collections::HashSet::new(),
            pending_clarify: None,
            line: String::new(),
            at_line_start: true,
        }
    }

    pub(crate) fn flush_line(&mut self, out: &mut dyn LineSink) {
        if self.line.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.line);
        out.line(&text);
        self.at_line_start = true;
    }

    pub(crate) fn on_submit_response(&mut self, response: &Value, out: &mut dyn LineSink) {
        if !response
            .get("accepted")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            let message = response
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("daemon 未接受请求");
            out.line(&format!("错误: {message}"));
            return;
        }
        let paused = response
            .get("paused")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let queued = response
            .get("queued")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let attached = response
            .get("attached")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let already_attached = response
            .get("already_attached")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let started = response
            .get("started")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let admission_id = response
            .get("admission_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if paused {
            out.line("上一回合结果未知；该消息已排队，/discard 后继续。");
        }
        if queued {
            let position = response
                .get("position")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            out.line(&format!("已排队（第 {position} 位）"));
        }
        if already_attached {
            out.line("该提交已有前台接收者，本次不重复接收。");
        } else if !attached {
            if started {
                out.line("该提交已在运行；用 /history 查看当前结果（不重复流式输出）。");
            } else if queued && !paused {
                out.line("未能附加事件，可用 /history 查看结果");
            }
        }
        if attached && !admission_id.is_empty() {
            self.submissions.insert(admission_id);
        }
    }

    pub(crate) fn on_stop_response(&mut self, response: &Value, out: &mut dyn LineSink) {
        let killed = response
            .get("background_killed")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let interrupt = &response["interrupt"];
        let status = interrupt
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let message = match status {
            "interrupted" => format!(
                "已中断回合 {}",
                interrupt
                    .get("turn_id")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
            ),
            "stale" => format!(
                "该回合已结束（当前是 {}）",
                interrupt
                    .get("current_turn_id")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
            ),
            "not_running" => "没有正在运行的回合".to_string(),
            "review_cancelled" => format!(
                "已取消后台自审 {}",
                interrupt
                    .get("review_id")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
            ),
            "starting" => "回合正在启动，请稍后再试".to_string(),
            other => format!("中断状态: {other}"),
        };
        out.line(&message);
        if killed > 0 {
            out.line(&format!("已停止 {killed} 个后台进程"));
        }
        let subagents = response
            .get("subagents_cancelled")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if subagents > 0 {
            out.line(&format!("已停止 {subagents} 个后台子代理"));
        }
        match status {
            "interrupted" | "not_running" | "review_cancelled" => {
                self.active_turn = None;
                self.active_compaction = None;
            }
            "stale" => {
                self.active_turn = interrupt
                    .get("current_turn_id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
            }
            _ => {}
        }
    }

    pub(crate) fn stop_target(&self) -> Option<String> {
        self.active_turn
            .clone()
            .or_else(|| self.active_compaction.clone())
    }

    pub(crate) fn on_event(&mut self, event: &str, data: &Value, out: &mut dyn LineSink) {
        if data.get("session_id").and_then(Value::as_str) != Some(self.session_id.as_str()) {
            return;
        }
        // A notice turn carries a background subagent result: it must not
        // overwrite the user's own turn state or look like their reply.
        let notice = data.get("notice").and_then(Value::as_bool).unwrap_or(false);
        match event {
            "turn.started" => {
                if !self.line.is_empty() {
                    self.flush_line(out);
                }
                if notice {
                    out.line("[后台子代理]");
                    return;
                }
                // A new turn cannot inherit the previous question; the settle
                // event normally cleared it already (lagged streams can lose it).
                self.pending_clarify = None;
                self.compaction_warned = false;
                let turn_id = data
                    .get("turn_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if !turn_id.is_empty() {
                    self.active_turn = Some(turn_id);
                }
                if let Some(admission_id) = data.get("admission_id").and_then(Value::as_str) {
                    self.submissions.remove(admission_id);
                }
            }
            "text.delta" => {
                if let Some(text) = data.get("text").and_then(Value::as_str) {
                    self.line.push_str(text);
                    while let Some(position) = self.line.find('\n') {
                        let line = self.line[..position].to_string();
                        self.line.drain(..=position);
                        out.line(&line);
                        self.at_line_start = true;
                    }
                    if !self.line.is_empty() {
                        self.at_line_start = false;
                    }
                }
            }
            "clarify.requested" => {
                self.flush_line(out);
                let id = data
                    .get("clarify_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if id.is_empty() {
                    return;
                }
                let question = data
                    .get("question")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let choices = data
                    .get("choices")
                    .and_then(Value::as_array)
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(Value::as_str)
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let multi_select = data
                    .get("multi_select")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let index = data.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let total = data.get("total").and_then(Value::as_u64).unwrap_or(1) as usize;
                let pending = PendingPrompt {
                    id,
                    question,
                    choices,
                    multi_select,
                    index,
                    total,
                    awaiting_text: data
                        .get("awaiting_text")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                };
                render_clarify_prompt(&pending, out);
                self.pending_clarify = Some(pending);
            }
            "clarify.settled" => {
                self.flush_line(out);
                let id = data
                    .get("clarify_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if self
                    .pending_clarify
                    .as_ref()
                    .is_some_and(|pending| pending.id == id)
                {
                    self.pending_clarify = None;
                }
                let reason = data.get("reason").and_then(Value::as_str).unwrap_or("");
                if let Some(detail) = data.get("detail").and_then(Value::as_str) {
                    out.line(&format!("✅ 已回答：{detail}"));
                } else {
                    let status = match reason {
                        "skipped" => "已跳过",
                        "timed_out" => "提问已超时",
                        "cancelled" => "提问已取消",
                        "unavailable" => "没有人能回答这个提问",
                        other => other,
                    };
                    out.line(status);
                }
            }
            "tool.completed" => {
                self.flush_line(out);
                let name = data.get("name").and_then(Value::as_str).unwrap_or("tool");
                let status = data.get("status").and_then(Value::as_str).unwrap_or("?");
                let duration = data.get("duration_ms").and_then(Value::as_u64).unwrap_or(0);
                out.line(&format!("[tool] {name} {status} {duration}ms"));
            }
            "retrying" => {
                let reason = data.get("reason").and_then(Value::as_str).unwrap_or("?");
                let attempt = data.get("attempt").and_then(Value::as_u64).unwrap_or(0);
                let max = data
                    .get("max_attempts")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let delay = data.get("delay_ms").and_then(Value::as_u64).unwrap_or(0);
                out.line(&format!("[retry] {reason} {attempt}/{max} +{delay}ms"));
            }
            "compaction" => {
                self.flush_line(out);
                let status = data.get("status").and_then(Value::as_str).unwrap_or("?");
                let phase = data.get("phase").and_then(Value::as_str).unwrap_or("?");
                let before = data
                    .get("before_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let after = data
                    .get("after_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let attempt = data.get("attempt").and_then(Value::as_u64).unwrap_or(0);
                let error = data.get("error").and_then(Value::as_str);
                let (line, warn) = compaction_text(status, phase, before, after, attempt, error);
                if !warn || !self.compaction_warned {
                    out.line(&line);
                    if warn {
                        self.compaction_warned = true;
                    }
                }
                let terminal = matches!(
                    status,
                    "completed"
                        | "failed"
                        | "cancelled"
                        | "timeout"
                        | "noop"
                        | "limit"
                        | "floor"
                        | "cooldown"
                        | "blocked"
                );
                let turn_id = data.get("turn_id").and_then(Value::as_str).unwrap_or("");
                if terminal
                    && self
                        .active_compaction
                        .as_deref()
                        .is_some_and(|active| active == turn_id)
                {
                    self.active_compaction = None;
                    if self.active_turn.as_deref() == Some(turn_id) {
                        self.active_turn = None;
                    }
                }
            }
            "turn.completed" => {
                self.flush_line(out);
                if notice {
                    out.line("");
                    return;
                }
                let turn_id = data.get("turn_id").and_then(Value::as_str).unwrap_or("");
                if self.active_turn.as_deref() == Some(turn_id) {
                    self.active_turn = None;
                }
            }
            "turn.interrupted" => {
                self.flush_line(out);
                let reason = data.get("reason").and_then(Value::as_str).unwrap_or("?");
                out.line(&format!("[已中断] {reason}"));
                let turn_id = data.get("turn_id").and_then(Value::as_str).unwrap_or("");
                if self.active_turn.as_deref() == Some(turn_id) {
                    self.active_turn = None;
                }
            }
            "turn.failed" => {
                self.flush_line(out);
                let error = data
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("未知错误");
                out.line(&format!("[失败] {error}"));
                let turn_id = data.get("turn_id").and_then(Value::as_str).unwrap_or("");
                if self.active_turn.as_deref() == Some(turn_id) {
                    self.active_turn = None;
                }
            }
            "stream.lagged" => {
                let missed = data.get("missed").and_then(Value::as_u64).unwrap_or(0);
                out.line(&format!(
                    "[warn] 事件流落后，缺失 {missed} 条增量；最终结果以消息历史为准"
                ));
            }
            _ => {}
        }
    }
}

pub(crate) async fn submit_prompt(
    client: &mut IpcClient,
    driver: &mut CliDriver,
    text: &str,
    out: &mut dyn LineSink,
) -> Result<()> {
    let response = client
        .call(
            "prompt.submit",
            json!({
                "session_id": driver.session_id,
                "text": text,
                "origin": "cli",
                "submission_id": uuid::Uuid::new_v4().to_string(),
                "interactive": true,
            }),
        )
        .await?;
    driver.on_submit_response(&response, out);
    Ok(())
}

pub(crate) async fn stop_current(
    client: &mut IpcClient,
    driver: &mut CliDriver,
    out: &mut dyn LineSink,
) -> Result<()> {
    let response = client
        .call(
            "session.interrupt",
            json!({
                "session_id": driver.session_id,
                "turn_id": driver.stop_target(),
            }),
        )
        .await?;
    driver.on_stop_response(&response, out);
    Ok(())
}

pub(crate) async fn handle_input_line(
    client: &mut IpcClient,
    paths: &PishPaths,
    driver: &mut CliDriver,
    line: &str,
    out: &mut dyn LineSink,
) -> Result<bool> {
    if line.starts_with('/') {
        return handle_command_async(client, paths, driver, line, out).await;
    }
    if let Some(pending) = driver.pending_clarify.clone() {
        match crate::clarify_text::parse_text_answer(
            &pending.choices,
            pending.multi_select,
            pending.awaiting_text,
            line,
        ) {
            crate::clarify_text::TextAnswer::Answer(values) => {
                if respond_clarify(client, &driver.session_id, &pending.id, values, out).await {
                    driver.pending_clarify = None;
                } else {
                    // The question ended under us; the line is a new message,
                    // never silently dropped.
                    out.line(&format!(
                        "提问「{}」已结束；这条消息将作为新消息排队。",
                        pending.question
                    ));
                    driver.pending_clarify = None;
                }
                return Ok(false);
            }
            crate::clarify_text::TextAnswer::InvalidSelection => {
                out.line("没有这个选项；请回复序号或选项原文，或输入 skip 跳过。");
                render_clarify_prompt(&pending, out);
                return Ok(false);
            }
            crate::clarify_text::TextAnswer::Prose => {
                // Unrelated prose cannot answer a choice card. Cancel the
                // question (the model sees `cancelled`) and let the line become
                // the next prompt, so no input disappears.
                out.line(&format!(
                    "已取消提问「{}」；这条消息将作为新消息排队。",
                    pending.question
                ));
                cancel_clarify(client, &driver.session_id, &pending.id).await;
                driver.pending_clarify = None;
            }
        }
    }
    submit_prompt(client, driver, line, out).await?;
    Ok(false)
}

pub(crate) fn render_clarify_prompt(pending: &PendingPrompt, out: &mut dyn LineSink) {
    let hint = if pending.multi_select {
        "回复序号，多个用逗号分隔（例如 1,3）；输入 skip 跳过。"
    } else {
        "回复序号或选项原文；输入 skip 跳过。"
    };
    for line in crate::clarify_text::render_question(
        &pending.question,
        &pending.choices,
        pending.index,
        pending.total,
        hint,
    )
    .lines()
    {
        out.line(line);
    }
    out.line("其他内容会取消提问并按新消息排队。");
}

/// Reconnect: the question lives in the daemon session, not in the event
/// stream, so a socket drop does not strand a blocked turn.
pub(crate) async fn restore_pending_clarify(
    client: &mut IpcClient,
    driver: &mut CliDriver,
    out: &mut dyn LineSink,
) -> Result<bool> {
    let response = client
        .call(
            "session.pending_clarify",
            json!({"session_id": driver.session_id}),
        )
        .await?;
    let Some(pending) = response.get("pending").filter(|value| !value.is_null()) else {
        // The question ended while this client was away; keep no stale state.
        driver.pending_clarify = None;
        return Ok(false);
    };
    let text = |key: &str| {
        pending
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let id = text("id");
    if id.is_empty() {
        return Ok(false);
    }
    let prompt = PendingPrompt {
        id,
        question: text("question"),
        choices: pending
            .get("choices")
            .and_then(Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        multi_select: pending
            .get("multi_select")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        index: pending.get("index").and_then(Value::as_u64).unwrap_or(0) as usize,
        total: pending.get("total").and_then(Value::as_u64).unwrap_or(1) as usize,
        awaiting_text: pending
            .get("awaiting_text")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };
    render_clarify_prompt(&prompt, out);
    driver.pending_clarify = Some(prompt);
    Ok(true)
}

/// Subscribe to the session's notice-turn stream, so background subagent
/// results are rendered as they stream instead of only showing up in history.
/// Idempotent per connection: a reconnected client is a new channel and must
/// subscribe again, but a repeat on this one would duplicate every event.
pub(crate) async fn watch_notices(
    client: &mut IpcClient,
    driver: &mut CliDriver,
    session_id: &str,
) {
    if !driver.watched_notices.insert(session_id.to_string()) {
        return;
    }
    if let Err(err) = client
        .call("session.watch_notices", json!({"session_id": session_id}))
        .await
    {
        driver.watched_notices.remove(session_id);
        eprintln!("[warn] 无法订阅后台子代理结果: {err:#}");
    }
}

/// Reconnect to a live turn's event stream. Without this the CLI shows the
/// recap but no output from the turn it is still attached to.
pub(crate) async fn attach_current_turn(
    client: &mut IpcClient,
    driver: &mut CliDriver,
    _out: &mut dyn LineSink,
) -> Result<()> {
    let response = client
        .call(
            "session.attach_turn",
            json!({"session_id": driver.session_id, "interactive": true}),
        )
        .await?;
    if let Some(turn_id) = response.get("turn_id").and_then(Value::as_str) {
        driver.active_turn = Some(turn_id.to_string());
    }
    Ok(())
}

/// Drop the current session's waiting question before switching away. The
/// turn would otherwise block until its clarify timeout, holding the queue.
pub(crate) async fn abandon_clarify(client: &mut IpcClient, driver: &mut CliDriver) {
    let Some(pending) = driver.pending_clarify.take() else {
        return;
    };
    cancel_clarify(client, &driver.session_id, &pending.id).await;
}

/// End the question without an answer; the waiter resumes as `cancelled`
/// rather than reporting a skip the user never chose.
pub(crate) async fn cancel_clarify(client: &mut IpcClient, session_id: &str, clarify_id: &str) {
    if let Err(err) = client
        .call(
            "session.clarify_respond",
            json!({
                "session_id": session_id,
                "clarify_id": clarify_id,
                "cancel": true,
            }),
        )
        .await
    {
        log::debug!("取消提问失败: {err:#}");
    }
}

/// False when the question had already ended (timeout, another surface, a
/// daemon restart); the caller then routes the line as a new message.
pub(crate) async fn respond_clarify(
    client: &mut IpcClient,
    session_id: &str,
    clarify_id: &str,
    values: Vec<String>,
    out: &mut dyn LineSink,
) -> bool {
    match client
        .call(
            "session.clarify_respond",
            json!({
                "session_id": session_id,
                "clarify_id": clarify_id,
                "values": values,
            }),
        )
        .await
    {
        Ok(_) => true,
        Err(err) => {
            out.line(&format!("回答失败: {err:#}"));
            false
        }
    }
}

pub(crate) async fn repl(
    paths: &PishPaths,
    continue_session: bool,
    session: Option<&str>,
    model: Option<&str>,
) -> Result<()> {
    let mut client = IpcClient::connect(paths)
        .await
        .context("pish daemon 未运行，请先运行 `pish daemon`")?;
    let init = init_session(&mut client, continue_session, session, model, "user").await?;
    let mut driver = CliDriver::new(init.id);

    let mut editor = rustyline::DefaultEditor::new()?;
    let history_path = paths.home.join("history.txt");
    let _ = editor.load_history(&history_path);
    let mut printer = match editor.create_external_printer() {
        Ok(printer) => Printer::External(Box::new(printer)),
        Err(err) => {
            log::debug!("external printer unavailable: {err}");
            Printer::Stdout
        }
    };
    let (input_tx, mut input_rx) = tokio::sync::mpsc::unbounded_channel::<InputEvent>();
    std::thread::spawn(move || input_thread(editor, history_path, input_tx));

    // A session resumed from the daemon's own state may be blocked on a
    // question asked before this terminal started.
    let _ = attach_current_turn(&mut client, &mut driver, &mut printer).await;
    let session_id = driver.session_id.clone();
    watch_notices(&mut client, &mut driver, &session_id).await;
    let _ = restore_pending_clarify(&mut client, &mut driver, &mut printer).await;

    println!("pish · 输入 /help 查看命令");
    enum Wake {
        Input(Option<InputEvent>),
        Event(Result<WireMsg>),
        Stop,
    }
    loop {
        let wake = tokio::select! {
            input = input_rx.recv() => Wake::Input(input),
            event = client.next_event() => Wake::Event(event),
            _ = tokio::signal::ctrl_c() => Wake::Stop,
        };
        match wake {
            Wake::Input(Some(InputEvent::Line(line))) => {
                if handle_input_line(&mut client, paths, &mut driver, &line, &mut printer).await? {
                    break;
                }
            }
            Wake::Input(Some(InputEvent::Eof)) | Wake::Input(None) => break,
            Wake::Event(Ok(WireMsg::Event { event, data })) => {
                driver.on_event(&event, &data, &mut printer);
            }
            Wake::Event(Ok(other)) => {
                log::debug!("ignoring non-event message: {other:?}");
            }
            Wake::Event(Err(err)) => {
                eprintln!("错误: {err:#}");
                eprintln!("正在等待 daemon 恢复…");
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
                let mut last_error: Option<anyhow::Error> = None;
                let mut reconnected: Option<IpcClient> = None;
                loop {
                    if std::time::Instant::now() >= deadline {
                        break;
                    }
                    match IpcClient::connect(paths).await {
                        Ok(fresh) => {
                            reconnected = Some(fresh);
                            break;
                        }
                        Err(err) => {
                            last_error = Some(err);
                            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                        }
                    }
                }
                match reconnected {
                    Some(fresh) => {
                        client = fresh;
                        eprintln!("已重新连接 daemon；上一轮可能已经完成：");
                        match resume_recap_lines(&mut client, &driver.session_id).await {
                            Ok(lines) => {
                                for line in lines {
                                    printer.line(&line);
                                }
                            }
                            Err(err) => eprintln!("读取历史失败: {err:#}"),
                        }
                        // Attach first: a question settling between the two
                        // calls must still reach this client.
                        if let Err(err) =
                            attach_current_turn(&mut client, &mut driver, &mut printer).await
                        {
                            eprintln!("重挂回合事件失败: {err:#}");
                        }
                        // The old connection's forwarders died with it; the new
                        // channel must subscribe again.
                        driver.watched_notices.clear();
                        let session_id = driver.session_id.clone();
                        watch_notices(&mut client, &mut driver, &session_id).await;
                        if let Err(err) =
                            restore_pending_clarify(&mut client, &mut driver, &mut printer).await
                        {
                            eprintln!("读取待回答问题失败: {err:#}");
                        }
                    }
                    None => {
                        match last_error {
                            Some(err) => eprintln!("重连失败: {err:#}；查看 `pish logs`"),
                            None => eprintln!("重连失败: 超时；查看 `pish logs`"),
                        }
                        break;
                    }
                }
            }
            Wake::Stop => {
                if let Err(err) = stop_current(&mut client, &mut driver, &mut printer).await {
                    eprintln!("错误: {err:#}");
                }
            }
        }
    }
    Ok(())
}
