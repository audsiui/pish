use super::*;

pub(crate) struct SessionInit {
    pub(crate) id: String,
    /// Active message sequence at the moment the session was created or
    /// resumed; the headless client uses it as the replay baseline.
    pub(crate) last_seq: i64,
}

pub(crate) fn session_init(result: &Value) -> Result<SessionInit> {
    let session = result.get("session").context("daemon 返回缺少 session")?;
    let id = session
        .get("id")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .context("daemon 返回缺少 session.id")?;
    let last_seq = session.get("last_seq").and_then(Value::as_i64).unwrap_or(0);
    Ok(SessionInit { id, last_seq })
}

pub(crate) async fn init_session(
    client: &mut IpcClient,
    continue_session: bool,
    session: Option<&str>,
    model: Option<&str>,
    kind: &str,
) -> Result<SessionInit> {
    let (init, resumed) = if let Some(id) = session {
        (resume_session(client, id).await?, true)
    } else if continue_session {
        let result = client.call("session.list", json!({})).await?;
        let id = result
            .get("sessions")
            .and_then(Value::as_array)
            .and_then(|rows| rows.first())
            .and_then(|row| row.get("id"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        match id {
            Some(id) => (resume_session(client, &id).await?, true),
            None => (create_session(client, kind).await?, false),
        }
    } else {
        (create_session(client, kind).await?, false)
    };

    if let Some(model) = model {
        client
            .call(
                "session.set_model",
                json!({"session_id": init.id, "model": model}),
            )
            .await?;
    }

    for line in interrupted_notice(client, &init.id).await {
        println!("{line}");
    }
    if resumed {
        match resume_recap_lines(client, &init.id).await {
            Ok(lines) => {
                for line in lines {
                    println!("{line}");
                }
            }
            Err(err) => eprintln!("读取历史失败: {err:#}"),
        }
    }
    Ok(init)
}

pub(crate) async fn interrupted_notice(client: &mut IpcClient, session_id: &str) -> Vec<String> {
    let Ok(result) = client
        .call("session.usage", json!({"session_id": session_id}))
        .await
    else {
        return Vec::new();
    };
    let Some(when) = result
        .get("session")
        .and_then(|session| session.get("interrupted_at"))
        .and_then(Value::as_str)
    else {
        return Vec::new();
    };
    let paused = result
        .get("session")
        .and_then(|session| session.get("queue_paused"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut lines = vec![format!(
        "提示: 上一个回合在 {when} 因 daemon 中断结束；未完成部分可能不完整，未完成的工具调用会标记为结果未知。"
    )];
    if paused {
        lines.push("该会话的队列已暂停；确认现场后运行 /discard 恢复排队回合。".to_string());
    }
    let _ = client
        .call("session.ack_interrupted", json!({"session_id": session_id}))
        .await;
    lines
}

pub(crate) async fn create_session(client: &mut IpcClient, kind: &str) -> Result<SessionInit> {
    let result = client.call("session.create", json!({"kind": kind})).await?;
    session_init(&result)
}

pub(crate) async fn resume_session(client: &mut IpcClient, id: &str) -> Result<SessionInit> {
    let result = client
        .call("session.resume", json!({"session_id": id}))
        .await?;
    session_init(&result)
}

const RESUME_EXCHANGES: usize = 10;
const RESUME_USER_CHARS: usize = 300;
const RESUME_ASSISTANT_CHARS: usize = 200;
const RESUME_ASSISTANT_LINES: usize = 3;
const HISTORY_PREVIEW_CHARS: usize = 400;

pub(crate) struct MessagePage {
    pub(crate) messages: Vec<Value>,
    total: usize,
    filtered_total: usize,
}

pub(crate) async fn fetch_messages(
    client: &mut IpcClient,
    session_id: &str,
    limit: usize,
    before_seq: Option<i64>,
) -> Result<MessagePage> {
    let limit = limit.clamp(1, 100);
    let mut params = json!({"session_id": session_id, "limit": limit});
    if let Some(before_seq) = before_seq {
        params["before_seq"] = json!(before_seq);
    }
    let result = client.call("session.messages", params).await?;
    let messages = result
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .context("daemon 返回缺少 messages")?;
    let total = result
        .get("total")
        .and_then(Value::as_u64)
        .unwrap_or(messages.len() as u64) as usize;
    let filtered_total = result
        .get("filtered_total")
        .and_then(Value::as_u64)
        .unwrap_or(total as u64) as usize;
    Ok(MessagePage {
        messages,
        total,
        filtered_total,
    })
}

pub(crate) fn clean_text(text: &str) -> String {
    strip_ansi_escapes::strip_str(text)
        .chars()
        .filter(|ch| *ch == '\n' || *ch == '\t' || !ch.is_control())
        .collect()
}

pub(crate) fn clip_text(text: &str, max: usize) -> String {
    let text = clean_text(text);
    if text.chars().count() > max {
        format!("{}...", text.chars().take(max).collect::<String>())
    } else {
        text
    }
}

pub(crate) fn tool_calls_summary(calls: Option<&str>) -> Option<String> {
    let calls: Value = serde_json::from_str(calls?).ok()?;
    let calls = calls.as_array()?;
    if calls.is_empty() {
        return None;
    }
    let mut names: Vec<String> = Vec::new();
    for call in calls {
        let name = call
            .get("function")
            .and_then(|function| function.get("name"))
            .and_then(Value::as_str)
            .or_else(|| call.get("name").and_then(Value::as_str));
        if let Some(name) = name
            && !names.iter().any(|seen| seen == name)
        {
            names.push(clean_text(name));
        }
    }
    let suffix = if calls.len() > 4 { ", ..." } else { "" };
    if names.is_empty() {
        Some(format!("[{} 个工具调用]", calls.len()))
    } else {
        Some(format!(
            "[{} 个工具调用: {}{}]",
            calls.len(),
            names.iter().take(4).cloned().collect::<Vec<_>>().join(", "),
            suffix
        ))
    }
}

pub(crate) fn assistant_preview(content: &str, calls: Option<&str>) -> String {
    let content = clean_text(content);
    let summary = tool_calls_summary(calls);
    let mut parts = Vec::new();
    if !content.trim().is_empty() {
        let lines = content
            .lines()
            .take(RESUME_ASSISTANT_LINES)
            .collect::<Vec<_>>();
        let mut preview = lines.join("\n");
        if content.lines().count() > RESUME_ASSISTANT_LINES {
            preview.push_str(" ...");
        }
        parts.push(clip_text(&preview, RESUME_ASSISTANT_CHARS));
    }
    if let Some(summary) = summary {
        parts.push(summary);
    }
    parts.join(" ")
}

pub(crate) async fn resume_recap_lines(
    client: &mut IpcClient,
    session_id: &str,
) -> Result<Vec<String>> {
    let page = fetch_messages(client, session_id, 100, None).await?;
    let mut entries: Vec<(&'static str, String)> = Vec::new();
    let mut last_assistant: Option<(usize, String)> = None;

    for message in &page.messages {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        let content = message.get("content").and_then(Value::as_str).unwrap_or("");
        let calls = message.get("tool_calls").and_then(Value::as_str);
        match role {
            "user" => {
                let text = clip_text(content, RESUME_USER_CHARS);
                if !text.trim().is_empty() {
                    entries.push(("用户", text));
                }
            }
            "assistant" => {
                let preview = assistant_preview(content, calls);
                if preview.trim().is_empty() {
                    continue;
                }
                let summary = tool_calls_summary(calls);
                let full = clean_text(content);
                let full = match summary {
                    Some(summary) if full.trim().is_empty() => summary,
                    Some(summary) => format!("{}\n{}", full.trim_end(), summary),
                    None => full,
                };
                entries.push(("助手", preview));
                last_assistant = Some((entries.len() - 1, full));
            }
            _ => {}
        }
    }

    if entries.is_empty() {
        return Ok(vec!["（没有可显示的会话历史）".to_string()]);
    }

    let skipped = entries
        .len()
        .saturating_sub(RESUME_EXCHANGES.saturating_mul(2));
    let mut lines = vec!["\n--- 上次会话 ---".to_string()];
    if skipped > 0 {
        lines.push(format!("（更早的 {skipped} 条未显示）"));
    }
    let last_idx = last_assistant.as_ref().map(|(index, _)| *index);
    let last_full = last_assistant.map(|(_, full)| full);
    for (visible, (role, text)) in entries.iter().skip(skipped).enumerate() {
        let actual = skipped + visible;
        let text = if last_idx == Some(actual) {
            last_full.as_deref().unwrap_or(text)
        } else {
            text
        };
        lines.push(format!("[{role}] {text}"));
    }
    if page.total > page.messages.len() {
        lines.push(format!("（仅加载了最近 {} 条消息）", page.messages.len()));
    }
    Ok(lines)
}

pub(crate) async fn history_lines(
    client: &mut IpcClient,
    session_id: &str,
    limit: usize,
    before_seq: Option<i64>,
) -> Result<Vec<String>> {
    let page = fetch_messages(client, session_id, limit, before_seq).await?;
    if page.messages.is_empty() {
        return Ok(vec!["（没有可显示的会话历史）".to_string()]);
    }
    let mut lines = vec!["\n--- 会话历史 ---".to_string()];
    let mut hidden_tools = 0usize;
    for message in &page.messages {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        let content = message.get("content").and_then(Value::as_str).unwrap_or("");
        let calls = message.get("tool_calls").and_then(Value::as_str);
        match role {
            "tool" => hidden_tools += 1,
            "user" => lines.push(format!(
                "[用户] {}",
                clip_text(content, HISTORY_PREVIEW_CHARS)
            )),
            "assistant" => {
                let mut text = clip_text(content, HISTORY_PREVIEW_CHARS);
                if let Some(summary) = tool_calls_summary(calls) {
                    if text.is_empty() {
                        text = summary;
                    } else {
                        text.push('\n');
                        text.push_str(&summary);
                    }
                }
                if !text.trim().is_empty() {
                    lines.push(format!("[助手] {text}"));
                }
            }
            _ => {}
        }
    }
    if hidden_tools > 0 {
        lines.push(format!("\n（隐藏了 {hidden_tools} 条工具结果）"));
    }
    if page.filtered_total > page.messages.len() {
        if let Some(oldest_seq) = page
            .messages
            .first()
            .and_then(|message| message.get("seq"))
            .and_then(Value::as_i64)
        {
            lines.push(format!(
                "（更早消息: /history {} --before {oldest_seq}）",
                page.messages.len()
            ));
        }
    } else if page.total > page.messages.len() {
        lines.push(format!(
            "（仅显示最近 {} 条，共 {} 条；可用 /history <N> 或 --limit 调整）",
            page.messages.len(),
            page.total
        ));
    }
    Ok(lines)
}

/// One rendered compaction line, and whether it is a warning that must appear
/// only once per automatic turn (a manual `/compact` always reports its own
/// outcome).
pub(crate) fn compaction_text(
    status: &str,
    phase: &str,
    before: u64,
    after: u64,
    attempt: u64,
    error: Option<&str>,
) -> (String, bool) {
    let manual = phase == "manual";
    let line = match status {
        "started" => format!(
            "[compact] 正在压缩上下文…（约 {} tokens）",
            crate::report::thousands(before)
        ),
        "completed" => format!(
            "[compact] 已压缩 {} → {} tokens，继续处理",
            crate::report::thousands(before),
            crate::report::thousands(after)
        ),
        "pruned" => format!(
            "[compact] 已裁剪工具输出 {} → {} tokens",
            crate::report::thousands(before),
            crate::report::thousands(after)
        ),
        "timeout" => "[compact] 压缩超时，本轮不压缩".to_string(),
        "cancelled" => "[compact] 压缩已取消".to_string(),
        "failed" => format!(
            "[compact] 压缩失败：{}；继续处理",
            error.unwrap_or("未知错误")
        ),
        // The event carries the ineffective verdict count: the first one has
        // not installed the cooldown yet.
        "ineffective" if attempt >= 2 => "[compact] 上次压缩未减量，已进入冷却".to_string(),
        "ineffective" => "[compact] 上次压缩未减量".to_string(),
        "floor" => "[compact] 系统提示与工具定义本身已超过阈值，压缩无法解决".to_string(),
        "noop" if manual => "[compact] 没有可压缩的内容".to_string(),
        "limit" if manual => "[compact] 已达到压缩次数上限，本次未压缩".to_string(),
        "cooldown" if manual => "[compact] 压缩冷却中，请稍后再试".to_string(),
        "blocked" | "limit" | "cooldown" | "noop" => {
            "[compact] 上下文超过压缩阈值但无法继续压缩；可用 /usage 查看、/new 开新会话"
                .to_string()
        }
        other => format!("[compact] {phase} {other}"),
    };
    let warn = !manual && matches!(status, "blocked" | "limit" | "floor" | "cooldown" | "noop");
    (line, warn)
}
