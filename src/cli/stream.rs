use super::*;

use super::cron_cmd::cron_jobs;
use super::repl::CliDriver;
use super::repl::LineSink;
use super::repl::abandon_clarify;
use super::repl::attach_current_turn;
use super::repl::restore_pending_clarify;
use super::repl::stop_current;
use super::repl::submit_prompt;
use super::repl::watch_notices;
use super::session_view::clip_text;
use super::session_view::compaction_text;
use super::session_view::create_session;
use super::session_view::history_lines;
use super::session_view::interrupted_notice;
use super::session_view::resume_recap_lines;
use super::session_view::resume_session;
pub(crate) async fn submit_and_stream(
    client: &mut IpcClient,
    session_id: &str,
    text: &str,
) -> Result<()> {
    let response = client
        .call(
            "prompt.submit",
            json!({"session_id": session_id, "text": text}),
        )
        .await?;
    if !response
        .get("accepted")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        bail!("daemon 未接受请求");
    }
    let paused = response
        .get("paused")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let queued = response
        .get("queued")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let position = response
        .get("position")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if paused {
        eprintln!("上一回合结果未知，先运行 /discard 再继续。");
        return Ok(());
    }
    if queued {
        eprintln!("已排队（第 {position} 位）");
    }

    let mut stdout = io::stdout();
    // A one-shot prompt can still compress over several rounds.
    let mut compaction_warned = false;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                let _ = client
                    .call("session.interrupt", json!({"session_id": session_id}))
                    .await;
                eprintln!("\n[已请求中断]");
            }
            event = client.next_event() => {
                let WireMsg::Event { event, data } = event? else {
                    continue;
                };
                match event.as_str() {
                    "text.delta" => {
                        if let Some(text) = data.get("text").and_then(Value::as_str) {
                            print!("{text}");
                            stdout.flush().ok();
                        }
                    }
                    "tool.completed" => {
                        let name = data.get("name").and_then(Value::as_str).unwrap_or("tool");
                        let status = data.get("status").and_then(Value::as_str).unwrap_or("?");
                        let duration = data
                            .get("duration_ms")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        eprintln!("[tool] {name} {status} {duration}ms");
                    }
                    "retrying" => {
                        let reason = data.get("reason").and_then(Value::as_str).unwrap_or("?");
                        let attempt = data.get("attempt").and_then(Value::as_u64).unwrap_or(0);
                        let max = data
                            .get("max_attempts")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let delay = data.get("delay_ms").and_then(Value::as_u64).unwrap_or(0);
                        eprintln!("[retry] {reason} {attempt}/{max} +{delay}ms");
                    }
                    "compaction" => {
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
                        let (line, warn) =
                            compaction_text(status, phase, before, after, attempt, error);
                        if !warn || !compaction_warned {
                            eprintln!("{line}");
                            compaction_warned |= warn;
                        }
                    }
                    "turn.completed" => {
                        println!();
                        break;
                    }
                    "turn.interrupted" => {
                        let reason = data.get("reason").and_then(Value::as_str).unwrap_or("?");
                        eprintln!("\n[已中断] {reason}");
                        break;
                    }
                    "turn.failed" => {
                        let error = data
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("未知错误");
                        eprintln!("\n[失败] {error}");
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

pub(crate) async fn handle_command_async(
    client: &mut IpcClient,
    paths: &PishPaths,
    driver: &mut CliDriver,
    line: &str,
    out: &mut dyn LineSink,
) -> Result<bool> {
    macro_rules! say {
        ($($arg:tt)*) => {
            out.line(&format!($($arg)*))
        };
    }
    let mut parts = line.splitn(2, ' ');
    let command = parts.next().unwrap_or("");
    let arg = parts.next().unwrap_or("").trim();

    match command {
        "/quit" | "/exit" => return Ok(true),
        "/help" => {
            out.line(
                "\
/new              新建会话
/resume [id|序号] 列出或恢复会话
/delete [id|序号] 删除当前或指定会话
/history [N] [--before <seq>] 查看当前会话历史（可向前翻页）
/search <query>   搜索历史消息
/read <id> [N]    读取某条消息前后的上下文（N 为前后条数，默认 5，最大 20）
/usage            查看当前会话用量、缓存命中与上下文
/model <name>     切换当前会话模型
/refresh          按当前 AGENTS/SOUL/技能/记忆重建系统提示（下一次回合生效）
/reasoning [level] 查看或设置思考等级（auto/none/minimal/low/medium/high/xhigh/max；auto = 不发送该字段，用提供商默认）
/title <text>     设置会话标题
/stop             中断当前回合并停止本会话后台进程与子代理
/steer <text>     不中断当前回合，把纠正插入下一次模型请求
/restart [force]  重启 daemon（忙时拒绝；force 强制）
/status           显示 daemon 与会话状态
/memory           查看记忆；/memory add <text> 或 /memory user <text> 写入
/compact          异步压缩当前会话
/queue            查看队列
/queue cancel <n> 取消第 n 条排队消息
/queue clear      清空排队消息
/discard          丢弃未知回合并恢复队列
/skill [name]     列出技能，或加载指定技能
/learn [request]  从代码/文档/对话中提炼技能
/cron [list|add|rm] 管理定时任务；add 用法 /cron add <schedule> | <prompt>（完整管理用 pish cron）
/help             显示帮助
/quit             退出",
            );
        }
        "/new" => {
            abandon_clarify(client, driver).await;
            match create_session(client, "user").await {
                Ok(init) => {
                    driver.session_id = init.id.clone();
                    driver.active_turn = None;
                    driver.active_compaction = None;
                    driver.submissions.clear();
                    driver.pending_clarify = None;
                    watch_notices(client, driver, &init.id).await;
                    say!("新会话: {}", init.id);
                }
                Err(err) => say!("错误: {err:#}"),
            }
        }
        "/resume" => {
            if arg.is_empty() {
                match client.call("session.list", json!({})).await {
                    Ok(result) => match format_sessions(&result) {
                        Ok(lines) => {
                            for line in lines {
                                out.line(&line);
                            }
                            out.line("使用 /resume <id|序号> 恢复。");
                        }
                        Err(err) => say!("错误: {err:#}"),
                    },
                    Err(err) => say!("错误: {err:#}"),
                }
            } else {
                // Leaving this session must not strand its blocked turn on a
                // question the user can no longer see.
                abandon_clarify(client, driver).await;
                match resolve_session_arg(client, arg).await {
                    Ok(id) => match resume_session(client, &id).await {
                        Ok(init) => {
                            driver.session_id = init.id.clone();
                            driver.active_turn = None;
                            driver.active_compaction = None;
                            driver.submissions.clear();
                            driver.pending_clarify = None;
                            say!("已恢复会话: {}", init.id);
                            for line in interrupted_notice(client, &init.id).await {
                                out.line(&line);
                            }
                            match resume_recap_lines(client, &init.id).await {
                                Ok(lines) => {
                                    for line in lines {
                                        out.line(&line);
                                    }
                                }
                                Err(err) => say!("读取历史失败: {err:#}"),
                            }
                            // The resumed session may be sitting on a question.
                            if let Err(err) = attach_current_turn(client, driver, out).await {
                                log::debug!("重挂回合事件失败: {err:#}");
                            }
                            watch_notices(client, driver, &init.id).await;
                            if let Err(err) = restore_pending_clarify(client, driver, out).await {
                                log::debug!("读取待回答问题失败: {err:#}");
                            }
                        }
                        Err(err) => say!("错误: {err:#}"),
                    },
                    Err(err) => say!("错误: {err:#}"),
                }
            }
        }
        "/delete" => {
            let target = if arg.is_empty() {
                if driver.session_id.is_empty() {
                    say!("当前没有会话。");
                    return Ok(false);
                }
                driver.session_id.clone()
            } else {
                match resolve_session_arg(client, arg).await {
                    Ok(id) => id,
                    Err(err) => {
                        say!("错误: {err:#}");
                        return Ok(false);
                    }
                }
            };
            match client
                .call("session.delete", json!({"session_id": target}))
                .await
            {
                Ok(_) => {
                    say!("已删除会话: {target}");
                    if target == driver.session_id {
                        match create_session(client, "user").await {
                            Ok(init) => {
                                driver.session_id = init.id.clone();
                                driver.active_turn = None;
                                driver.active_compaction = None;
                                driver.submissions.clear();
                                driver.pending_clarify = None;
                                say!("已新建会话: {}", init.id);
                            }
                            Err(err) => {
                                driver.session_id.clear();
                                say!("会话已删除，但新建会话失败: {err:#}");
                            }
                        }
                    }
                }
                Err(err) => say!("错误: {err:#}"),
            }
        }
        "/history" => {
            let (limit, before_seq) = match parse_history_args(arg) {
                Ok(parsed) => parsed,
                Err(message) => {
                    say!("{message}");
                    return Ok(false);
                }
            };
            match history_lines(client, &driver.session_id, limit, before_seq).await {
                Ok(lines) => {
                    for line in lines {
                        out.line(&line);
                    }
                }
                Err(err) => say!("错误: {err:#}"),
            }
        }
        "/read" => {
            let mut tokens = arg.split_whitespace();
            let Some(message_id) = tokens.next() else {
                say!("用法: /read <message_id> [window]");
                return Ok(false);
            };
            let window = match tokens.next() {
                None => 5,
                Some(value) => match value.parse::<usize>() {
                    Ok(value) if (1..=20).contains(&value) => value,
                    _ => {
                        say!("用法: /read <message_id> [window]（window 为 1–20）");
                        return Ok(false);
                    }
                },
            };
            match client
                .call(
                    "session.read_around",
                    json!({"message_id": message_id, "window": window}),
                )
                .await
            {
                Ok(result) => match read_around_lines(&result) {
                    Ok(lines) => {
                        for line in lines {
                            out.line(&line);
                        }
                    }
                    Err(err) => say!("错误: {err:#}"),
                },
                Err(err) => say!("错误: {err:#}"),
            }
        }
        "/search" => {
            if arg.is_empty() {
                say!("用法: /search <query>");
            } else {
                match client
                    .call("session.search", json!({"query": arg, "limit": 20}))
                    .await
                {
                    Ok(result) => match search_result_lines(&result) {
                        Ok(lines) => {
                            for line in lines {
                                out.line(&line);
                            }
                        }
                        Err(err) => say!("错误: {err:#}"),
                    },
                    Err(err) => say!("错误: {err:#}"),
                }
            }
        }
        "/usage" => {
            if driver.session_id.is_empty() {
                say!("当前没有会话。");
                return Ok(false);
            }
            match client
                .call("session.usage", json!({"session_id": driver.session_id}))
                .await
            {
                Ok(result) => {
                    match serde_json::from_value::<crate::report::SessionReport>(result) {
                        Ok(report) => out.line(&crate::report::usage_text(&report)),
                        Err(err) => say!("错误: {err:#}"),
                    }
                }
                Err(err) => say!("错误: {err:#}"),
            }
        }
        "/model" => {
            if arg.is_empty() {
                say!("用法: /model <name>");
            } else {
                match client
                    .call(
                        "session.set_model",
                        json!({"session_id": driver.session_id, "model": arg}),
                    )
                    .await
                {
                    Ok(_) => say!("模型已切换为 {arg}（仅当前会话）"),
                    Err(err) => say!("错误: {err:#}"),
                }
            }
        }
        "/reasoning" => {
            if driver.session_id.is_empty() {
                say!("当前没有会话；先发一条消息或 /new。");
                return Ok(false);
            }
            if arg.is_empty() {
                let global = Config::load_raw(paths)
                    .ok()
                    .and_then(|config| config.reasoning_effort);
                let session_level = client
                    .call("session.usage", json!({"session_id": driver.session_id}))
                    .await
                    .ok()
                    .and_then(|result| {
                        result
                            .get("session")
                            .and_then(|session| session.get("reasoning_effort"))
                            .and_then(Value::as_str)
                            .map(ToString::to_string)
                    });
                let session_line = session_level.as_deref().unwrap_or("auto (inherit)");
                let global_line = global
                    .map(|level| level.as_str().to_string())
                    .unwrap_or_else(|| "auto (provider default)".to_string());
                say!("session: {session_line}\nglobal: {global_line}");
            } else {
                match client
                    .call(
                        "session.set_reasoning",
                        json!({"session_id": driver.session_id, "level": arg}),
                    )
                    .await
                {
                    Ok(_) => {
                        let normalized = arg.trim().to_ascii_lowercase();
                        if normalized.is_empty() || normalized == "auto" || normalized == "reset" {
                            say!("思考等级已恢复为继承全局");
                        } else {
                            say!("思考等级已设置为 {normalized}（仅当前会话）");
                        }
                    }
                    Err(err) => say!("错误: {err:#}"),
                }
            }
        }
        "/title" => {
            if arg.is_empty() {
                say!("用法: /title <text>");
            } else {
                match client
                    .call(
                        "session.set_title",
                        json!({"session_id": driver.session_id, "title": arg}),
                    )
                    .await
                {
                    Ok(_) => say!("标题已更新"),
                    Err(err) => say!("错误: {err:#}"),
                }
            }
        }
        "/stop" => {
            if let Err(err) = stop_current(client, driver, out).await {
                say!("错误: {err:#}");
            }
        }
        "/restart" => {
            let force = match arg {
                "" => false,
                "force" => true,
                _ => {
                    say!("用法: /restart [force]");
                    return Ok(false);
                }
            };
            match client
                .call("runtime.restart", json!({"force": force}))
                .await
            {
                Ok(result) => {
                    let message = result
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("正在重启 daemon…");
                    say!("{message}");
                }
                Err(err) => say!("错误: {err:#}"),
            }
        }
        "/status" => {
            let runtime = match client.call("runtime.describe", json!({})).await {
                Ok(value) => match serde_json::from_value::<crate::report::RuntimeReport>(value) {
                    Ok(report) => report,
                    Err(err) => {
                        say!("错误: {err:#}");
                        return Ok(false);
                    }
                },
                Err(err) => {
                    say!("错误: {err:#}");
                    return Ok(false);
                }
            };
            let session = if driver.session_id.is_empty() {
                None
            } else {
                client
                    .call("session.usage", json!({"session_id": driver.session_id}))
                    .await
                    .ok()
                    .and_then(|value| {
                        serde_json::from_value::<crate::report::SessionReport>(value).ok()
                    })
            };
            out.line(&crate::report::status_text(&runtime, session.as_ref()));
        }
        "/memory" => {
            if arg.is_empty() {
                match client.call("memory.get", json!({})).await {
                    Ok(result) => {
                        let memory = result.get("memory").and_then(Value::as_str).unwrap_or("");
                        let user = result.get("user").and_then(Value::as_str).unwrap_or("");
                        out.line(&format!(
                            "== MEMORY ==\n{}\n== USER ==\n{}",
                            memory.trim(),
                            user.trim()
                        ));
                    }
                    Err(err) => say!("错误: {err:#}"),
                }
            } else {
                let (target, content) = match crate::memory::parse_command_argument(arg) {
                    Ok((target, content)) => (target.as_str(), content),
                    Err(_) => {
                        say!("用法: /memory | /memory add <text> | /memory user <text>");
                        return Ok(false);
                    }
                };
                match client
                    .call(
                        "memory.append",
                        json!({"target": target, "content": content}),
                    )
                    .await
                {
                    Ok(_) => say!("已写入 {target} 记忆（新会话生效）"),
                    Err(err) => say!("错误: {err:#}"),
                }
            }
        }
        "/discard" => {
            match client
                .call(
                    "session.resolve_unknown",
                    json!({"session_id": driver.session_id}),
                )
                .await
            {
                Ok(result) => {
                    let resolved = result.get("resolved").and_then(Value::as_u64).unwrap_or(0);
                    say!("已丢弃 {resolved} 个未知回合");
                }
                Err(err) => say!("错误: {err:#}"),
            }
        }
        "/queue" => {
            let mut parts = arg.splitn(2, ' ');
            let action = parts.next().unwrap_or("");
            let rest = parts.next().unwrap_or("").trim();
            match action {
                "" | "list" => {
                    match client
                        .call("session.queue", json!({"session_id": driver.session_id}))
                        .await
                    {
                        Ok(result) => {
                            let items = result
                                .get("items")
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default();
                            for line in format_queue_items(&items) {
                                out.line(&line);
                            }
                        }
                        Err(err) => say!("错误: {err:#}"),
                    }
                }
                "cancel" => {
                    let Ok(position) = rest.parse::<usize>() else {
                        say!("用法: /queue cancel <n>");
                        return Ok(false);
                    };
                    let queue = client
                        .call("session.queue", json!({"session_id": driver.session_id}))
                        .await?;
                    let admission_id = queue
                        .get("items")
                        .and_then(Value::as_array)
                        .and_then(|items| items.get(position.saturating_sub(1)))
                        .and_then(|item| item.get("admission_id"))
                        .and_then(Value::as_str)
                        .map(ToString::to_string);
                    let Some(admission_id) = admission_id else {
                        say!("没有第 {position} 条排队消息。");
                        return Ok(false);
                    };
                    match client
                        .call(
                            "session.queue_cancel",
                            json!({
                                "session_id": driver.session_id,
                                "admission_id": admission_id,
                            }),
                        )
                        .await
                    {
                        Ok(result) if result.get("cancelled") == Some(&Value::Bool(true)) => {
                            driver.submissions.remove(&admission_id);
                            say!("已取消第 {position} 条排队消息。");
                        }
                        Ok(result) => {
                            let reason = result
                                .get("reason")
                                .and_then(Value::as_str)
                                .unwrap_or("unknown");
                            say!("未能取消（{reason}）。");
                        }
                        Err(err) => say!("错误: {err:#}"),
                    }
                }
                "clear" => {
                    match client
                        .call(
                            "session.queue_clear",
                            json!({"session_id": driver.session_id}),
                        )
                        .await
                    {
                        Ok(result) => {
                            let cancelled =
                                result.get("cancelled").and_then(Value::as_u64).unwrap_or(0);
                            say!("已清空队列（取消 {cancelled} 条）。");
                        }
                        Err(err) => say!("错误: {err:#}"),
                    }
                }
                _ => say!("用法: /queue [list] | /queue cancel <n> | /queue clear"),
            }
        }
        "/refresh" => match client
            .call(
                "session.refresh_prompt",
                json!({"session_id": driver.session_id}),
            )
            .await
        {
            Ok(_) => say!("系统提示已刷新（下一次回合生效）"),
            Err(err) => say!("错误: {err:#}"),
        },
        "/steer" => {
            if arg.is_empty() {
                say!("用法: /steer <correction>");
            } else {
                match client
                    .call(
                        "session.steer",
                        json!({"session_id": driver.session_id, "text": arg}),
                    )
                    .await
                {
                    Ok(_) => say!("已排队，将在下一次模型请求前生效"),
                    Err(err) => say!("错误: {err:#}"),
                }
            }
        }
        "/compact" => {
            match client
                .call("session.compact", json!({"session_id": driver.session_id}))
                .await
            {
                Ok(result) => {
                    if let Some(turn_id) = result.get("turn_id").and_then(Value::as_str) {
                        driver.active_compaction = Some(turn_id.to_string());
                        say!("压缩已开始（{turn_id}）");
                    } else {
                        say!("没有可压缩的内容");
                    }
                }
                Err(err) => say!("错误: {err:#}"),
            }
        }
        "/skill" => {
            if arg.is_empty() {
                let names = crate::tools::skills::skill_names(paths);
                if names.is_empty() {
                    say!("没有技能。把 SKILL.md 放到 {}", paths.skills.display());
                } else {
                    out.line(&names.join("\n"));
                }
            } else {
                let mut parts = arg.splitn(2, ' ');
                let name = parts.next().unwrap_or("");
                let request = parts.next().unwrap_or("").trim();
                match crate::tools::skills::read_skill(paths, name, None) {
                    Ok(content) => {
                        let prompt = if request.is_empty() {
                            format!("[Skill: {name}]\n\n{content}")
                        } else {
                            format!("[Skill: {name}]\n\n{content}\n\n用户请求: {request}")
                        };
                        if let Err(err) = submit_prompt(client, driver, &prompt, out).await {
                            say!("错误: {err:#}");
                        }
                    }
                    Err(err) => say!("错误: {err:#}"),
                }
            }
        }
        "/learn" => {
            let prompt = crate::learn::build_prompt(arg);
            if let Err(err) = submit_prompt(client, driver, &prompt, out).await {
                say!("错误: {err:#}");
            }
        }
        "/cron" => {
            let mut parts = arg.splitn(2, ' ');
            let sub = parts.next().unwrap_or("");
            let rest = parts.next().unwrap_or("").trim();
            match sub {
                "" | "list" => match cron_jobs(paths)
                    .and_then(|(jobs, _)| crate::cron::jobs::summary(&jobs, false))
                {
                    Ok(text) => out.line(&text),
                    Err(err) => say!("错误: {err:#}"),
                },
                "add" | "create" => match crate::cron::jobs::parse_slash_add(rest) {
                    Ok((schedule, prompt)) => {
                        let result = cron_jobs(paths).and_then(|(jobs, config)| {
                            crate::cron::jobs::create_job(
                                &jobs,
                                config.telegram.enabled(),
                                crate::cron::jobs::NewJob {
                                    schedule,
                                    prompt: Some(prompt),
                                    ..crate::cron::jobs::NewJob::default()
                                },
                            )
                        });
                        match result {
                            Ok(job) => say!(
                                "已创建 cron 任务 {}（{}），下次运行: {}",
                                job.id,
                                job.name,
                                job.next_run_at.as_deref().unwrap_or("-")
                            ),
                            Err(err) => say!("错误: {err:#}"),
                        }
                    }
                    Err(err) => say!("错误: {err:#}"),
                },
                "rm" | "remove" => {
                    if rest.is_empty() {
                        say!("用法: /cron rm <job>");
                    } else {
                        match cron_jobs(paths)
                            .and_then(|(jobs, _)| crate::cron::jobs::remove_job(&jobs, rest))
                        {
                            Ok(job) => say!("已删除 cron 任务 {}（{}）", job.id, job.name),
                            Err(err) => say!("错误: {err:#}"),
                        }
                    }
                }
                _ => say!("用法: /cron [list|add|rm]；完整管理请用 `pish cron --help`"),
            }
        }
        _ => say!("未知命令: {command}（/help 查看可用命令）"),
    }

    Ok(false)
}

pub(crate) async fn resolve_session_arg(client: &mut IpcClient, arg: &str) -> Result<String> {
    if let Ok(index) = arg.parse::<usize>() {
        let result = client.call("session.list", json!({})).await?;
        let id = result
            .get("sessions")
            .and_then(Value::as_array)
            .and_then(|rows| rows.get(index.saturating_sub(1)))
            .and_then(|row| row.get("id"))
            .and_then(Value::as_str)
            .with_context(|| format!("序号超出范围: {arg}"))?;
        Ok(id.to_string())
    } else {
        Ok(arg.to_string())
    }
}

pub(crate) fn format_sessions(result: &Value) -> Result<Vec<String>> {
    let sessions = result
        .get("sessions")
        .and_then(Value::as_array)
        .context("daemon 返回缺少 sessions")?;
    if sessions.is_empty() {
        return Ok(vec!["没有会话。".to_string()]);
    }
    let mut lines = Vec::with_capacity(sessions.len());
    for (index, session) in sessions.iter().enumerate() {
        let id = session.get("id").and_then(Value::as_str).unwrap_or("?");
        let title = session.get("title").and_then(Value::as_str).unwrap_or("");
        let updated = session
            .get("updated_at")
            .and_then(Value::as_str)
            .unwrap_or("");
        let title = if title.is_empty() {
            "(未命名)"
        } else {
            title
        };
        let kind = session.get("kind").and_then(Value::as_str).unwrap_or("");
        let kind = match kind {
            "cron" => " [cron]",
            "ephemeral" => " [ephemeral]",
            _ => "",
        };
        lines.push(format!("{:>2}. {title}{kind}  {id}  {updated}", index + 1));
    }
    Ok(lines)
}

pub(crate) fn format_queue_items(items: &[Value]) -> Vec<String> {
    if items.is_empty() {
        return vec!["队列为空。".to_string()];
    }
    let mut lines = vec![format!("队列（{}）:", items.len())];
    for item in items {
        let position = item.get("position").and_then(Value::as_u64).unwrap_or(0);
        let kind = item.get("kind").and_then(Value::as_str).unwrap_or("?");
        let preview = item
            .get("text_preview")
            .and_then(Value::as_str)
            .unwrap_or("");
        lines.push(format!("{position}. [{kind}] {preview}"));
    }
    lines
}

pub(crate) fn parse_history_args(arg: &str) -> std::result::Result<(usize, Option<i64>), String> {
    let usage = "用法: /history [N] [--before <seq>]（N 为 1–100）";
    let mut limit = 100usize;
    let mut before_seq = None;
    let mut tokens = arg.split_whitespace();
    while let Some(token) = tokens.next() {
        if token == "--before" {
            let Some(value) = tokens.next() else {
                return Err(usage.to_string());
            };
            match value.parse::<i64>() {
                Ok(seq) if seq > 0 => before_seq = Some(seq),
                _ => return Err(usage.to_string()),
            }
            continue;
        }
        match token.parse::<usize>() {
            Ok(value) => limit = value,
            Err(_) => return Err(usage.to_string()),
        }
    }
    Ok((limit, before_seq))
}

pub(crate) fn read_around_lines(result: &Value) -> Result<Vec<String>> {
    let messages = result
        .get("messages")
        .and_then(Value::as_array)
        .context("daemon 返回缺少 messages")?;
    let anchor = result
        .get("anchor_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let session_id = result
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut lines = vec![format!("\n--- 消息上下文 {anchor}（会话 {session_id}）---")];
    for message in messages {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        let content = message.get("content").and_then(Value::as_str).unwrap_or("");
        let marker = if message.get("id").and_then(Value::as_str) == Some(anchor) {
            " ←"
        } else {
            ""
        };
        lines.push(format!("[{role}] {}{marker}", clip_text(content, 4000)));
    }
    Ok(lines)
}

pub(crate) fn search_result_lines(result: &Value) -> Result<Vec<String>> {
    let rows = result
        .get("results")
        .and_then(Value::as_array)
        .context("daemon 返回缺少 results")?;
    if rows.is_empty() {
        return Ok(vec!["没有匹配结果。".to_string()]);
    }
    let mut groups: Vec<(String, String, Vec<String>)> = Vec::new();
    for row in rows {
        let session_id = row.get("session_id").and_then(Value::as_str).unwrap_or("");
        let title = row.get("title").and_then(Value::as_str).unwrap_or("");
        let snippet = row.get("snippet").and_then(Value::as_str).unwrap_or("");
        let message_id = row.get("message_id").and_then(Value::as_str).unwrap_or("");
        let role = row.get("role").and_then(Value::as_str).unwrap_or("");
        let seq = row.get("seq").and_then(Value::as_i64).unwrap_or(0);
        let line = format!("  #{seq} {message_id} [{role}] {snippet}");
        match groups.iter_mut().find(|group| group.0 == session_id) {
            Some(group) => group.2.push(line),
            None => groups.push((session_id.to_string(), title.to_string(), vec![line])),
        }
    }
    let mut lines = Vec::new();
    for (session_id, title, rows) in groups {
        lines.push(format!("\n{title}  {session_id}"));
        for line in rows.iter().take(3) {
            lines.push(line.clone());
        }
    }
    lines.push(
        "\n使用 /read <message_id> [window] 查看命中上下文；/resume <id> 恢复会话。".to_string(),
    );
    Ok(lines)
}
