use std::sync::Arc;

use crate::daemon::AppState;

/// Chat-side cron management; errors are returned as text, never as `Err`.
pub(crate) async fn cron_command(state: &Arc<AppState>, arg: &str) -> String {
    let mut parts = arg.splitn(2, ' ');
    let sub = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("").trim();
    let result: std::result::Result<String, String> = match sub {
        "" => state
            .cron
            .jobs
            .all()
            .map(|all| {
                format!(
                    "定时任务: {} 个（scheduled {} / paused {} / completed {} / error {}）\n用 /cron list 查看，/cron create <schedule> | <prompt> 创建。",
                    all.len(),
                    all.iter().filter(|job| job.effective_state() == "scheduled").count(),
                    all.iter().filter(|job| job.effective_state() == "paused").count(),
                    all.iter().filter(|job| job.effective_state() == "completed").count(),
                    all.iter().filter(|job| job.effective_state() == "error").count(),
                )
            })
            .map_err(|err| format!("{err:#}")),
        "list" => {
            let all = rest.contains("--all");
            crate::cron::jobs::summary(&state.cron.jobs, all)
                .map_err(|err| format!("{err:#}"))
        }
        "show" => {
            if rest.is_empty() {
                Err("用法: /cron show <id>".to_string())
            } else {
                match state.cron.jobs.resolve(rest) {
                    Ok(job) => serde_json::to_string_pretty(&crate::cron::jobs::public_job(&job))
                        .map_err(|err| format!("{err:#}")),
                    Err(err) => Err(format!("{err:#}")),
                }
            }
        }
        "add" | "create" => {
            match crate::cron::jobs::parse_slash_add(rest) {
                Ok((schedule, prompt)) => {
                    let new = crate::cron::jobs::NewJob {
                        schedule,
                        prompt: Some(prompt),
                        deliver: Some("telegram".to_string()),
                        ..crate::cron::jobs::NewJob::default()
                    };
                    match crate::cron::jobs::create_job(&state.cron.jobs, true, new) {
                        Ok(job) => Ok(format!(
                            "已创建 cron 任务 {}（{}），下次运行: {}",
                            job.id,
                            job.name,
                            job.next_run_at.as_deref().unwrap_or("-")
                        )),
                        Err(err) => Err(format!("{err:#}")),
                    }
                }
                Err(err) => Err(format!("{err:#}")),
            }
        }
        "pause" => {
            if rest.is_empty() {
                Err("用法: /cron pause <id> [reason]".to_string())
            } else {
                let mut split = rest.splitn(2, ' ');
                let target = split.next().unwrap_or("");
                let reason = split.next().map(str::trim).filter(|value| !value.is_empty());
                match crate::cron::jobs::pause_job(&state.cron.jobs, target, reason.map(ToString::to_string)) {
                    Ok(job) => Ok(format!("已暂停 cron 任务 {}（{}）", job.id, job.name)),
                    Err(err) => Err(format!("{err:#}")),
                }
            }
        }
        "resume" => {
            if rest.is_empty() {
                Err("用法: /cron resume <id>".to_string())
            } else {
                match crate::cron::jobs::resume_job(&state.cron.jobs, rest) {
                    Ok(job) => Ok(format!(
                        "已恢复 cron 任务 {}（{}），下次运行: {}",
                        job.id,
                        job.name,
                        job.next_run_at.as_deref().unwrap_or("-")
                    )),
                    Err(err) => Err(format!("{err:#}")),
                }
            }
        }
        "remove" | "rm" | "delete" => {
            if rest.is_empty() {
                Err("用法: /cron remove <id>".to_string())
            } else {
                match state.cron.jobs.resolve(rest) {
                    Ok(job) => {
                        if state.cron.is_running(&job.id) {
                            state
                                .cron
                                .cancel_and_wait(&job.id, std::time::Duration::from_secs(5))
                                .await;
                        }
                        match crate::cron::jobs::remove_job(&state.cron.jobs, &job.id) {
                            Ok(removed) => {
                                let _ = state.cron.store.delete_notepad(&removed.id).await;
                                Ok(format!("已删除 cron 任务 {}（{}）", removed.id, removed.name))
                            }
                            Err(err) => Err(format!("{err:#}")),
                        }
                    }
                    Err(err) => Err(format!("{err:#}")),
                }
            }
        }
        "run" => {
            if rest.is_empty() {
                Err("用法: /cron run <id>".to_string())
            } else {
                match state.cron.jobs.resolve(rest) {
                    Ok(job) => {
                        if job.is_completed() {
                            Err("job is completed; create a new job".to_string())
                        } else if state.cron.is_running(&job.id) {
                            Err("job is already running".to_string())
                        } else {
                            let trigger = crate::cron::service::CronTrigger {
                                job_id: job.id.clone(),
                                prompt: None,
                                source: "telegram".to_string(),
                                notify_session: None,
                            };
                            match state.cron.trigger_tx.send(trigger) {
                                Ok(()) => Ok(format!("已开始运行 cron 任务 {}", job.id)),
                                Err(_) => Err("cron scheduler unavailable".to_string()),
                            }
                        }
                    }
                    Err(err) => Err(format!("{err:#}")),
                }
            }
        }
        "cancel" => {
            if rest.is_empty() {
                Err("用法: /cron cancel <id>".to_string())
            } else {
                match state.cron.jobs.resolve(rest) {
                    Ok(job) => {
                        let cancelled = state.cron.cancel(&job.id);
                        Ok(if cancelled {
                            format!("已请求取消 cron 任务 {}", job.id)
                        } else {
                            format!("该任务当前没有运行中的实例: {}", job.id)
                        })
                    }
                    Err(err) => Err(format!("{err:#}")),
                }
            }
        }
        "status" => match crate::cron::scheduler::status(state).await {
            Ok(status) => serde_json::to_string_pretty(&status).map_err(|err| format!("{err:#}")),
            Err(err) => Err(format!("{err:#}")),
        },
        "runs" => {
            let job_id = if rest.is_empty() {
                None
            } else {
                match state.cron.jobs.resolve(rest) {
                    Ok(job) => Some(job.id),
                    Err(err) => return format!("错误: {err:#}"),
                }
            };
            match state.cron.store.list_executions(job_id.as_deref(), 10).await {
                Ok(rows) if rows.is_empty() => Ok("没有运行记录。".to_string()),
                Ok(rows) => Ok(rows
                    .iter()
                    .map(crate::cron::store::describe_execution)
                    .collect::<Vec<_>>()
                    .join("\n")),
                Err(err) => Err(format!("{err:#}")),
            }
        }
        "incidents" => {
            let mut split = rest.splitn(2, ' ');
            let action = split.next().unwrap_or("");
            let id = split.next().unwrap_or("").trim();
            if action == "ack" {
                if id.is_empty() {
                    Err("用法: /cron incidents ack <id>".to_string())
                } else {
                    match state.cron.store.ack_incident(id).await {
                        Ok(true) => Ok("已关闭该 incident".to_string()),
                        Ok(false) => Err("未找到该 incident".to_string()),
                        Err(err) => Err(format!("{err:#}")),
                    }
                }
            } else {
                match state.cron.store.list_incidents(None).await {
                    Ok(rows) if rows.is_empty() => Ok("没有 incident。".to_string()),
                    Ok(rows) => Ok(rows
                        .iter()
                        .take(10)
                        .map(|row| {
                            format!(
                                "{} state={} occurrences={} last={}\n{}",
                                row.id, row.state, row.occurrences, row.last_at, row.detail
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")),
                    Err(err) => Err(format!("{err:#}")),
                }
            }
        }
        other => Err(format!(
            "未知 /cron 子命令 {other}；可用: list, show, add, create, pause, resume, remove, run, cancel, status, runs, incidents"
        )),
    };
    match result {
        Ok(text) => text,
        Err(err) => format!("错误: {err}"),
    }
}
