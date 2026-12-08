use super::*;

use super::args::CreateArgs;
use super::args::CronCmd;
use super::args::EditArgs;
use super::daemon_cmds::daemon_call;
pub(crate) fn cron_command(paths: &PishPaths, rt: &Runtime, cmd: CronCmd) -> Result<()> {
    match cmd {
        CronCmd::Add {
            name,
            schedule,
            prompt,
            deliver,
        } => create_cron(
            paths,
            CreateArgs {
                schedule,
                prompt: Some(prompt),
                name,
                deliver,
                ..CreateArgs::default()
            },
        ),
        CronCmd::Create(args) => create_cron(paths, args),
        CronCmd::List { all } => {
            let (jobs, _) = cron_jobs(paths)?;
            println!("{}", crate::cron::jobs::summary(&jobs, all)?);
            Ok(())
        }
        CronCmd::Show { job } => {
            let (jobs, _) = cron_jobs(paths)?;
            let record = jobs.resolve(&job)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&crate::cron::jobs::public_job(&record))?
            );
            Ok(())
        }
        CronCmd::Edit(args) => {
            let (jobs, config) = cron_jobs(paths)?;
            let patch = patch_from_edit(&args)?;
            let updated =
                crate::cron::jobs::update_job(&jobs, config.telegram.enabled(), &args.job, patch)?;
            println!(
                "已更新 cron 任务 {}（{}），下次运行: {}",
                updated.id,
                updated.name,
                updated.next_run_at.as_deref().unwrap_or("-")
            );
            Ok(())
        }
        CronCmd::Pause { job, reason } => {
            let (jobs, _) = cron_jobs(paths)?;
            let paused = crate::cron::jobs::pause_job(&jobs, &job, reason)?;
            println!("已暂停 cron 任务 {}（{}）", paused.id, paused.name);
            Ok(())
        }
        CronCmd::Resume { job, at, run_now } => {
            let (jobs, _) = cron_jobs(paths)?;
            let resumed = if at.is_some() || run_now {
                let run_at = if run_now { Some("now".to_string()) } else { at };
                crate::cron::jobs::update_job(
                    &jobs,
                    false,
                    &job,
                    crate::cron::jobs::JobPatch {
                        run_at,
                        ..crate::cron::jobs::JobPatch::default()
                    },
                )?
            } else {
                crate::cron::jobs::resume_job(&jobs, &job)?
            };
            println!(
                "已恢复 cron 任务 {}（{}），下次运行: {}",
                resumed.id,
                resumed.name,
                resumed.next_run_at.as_deref().unwrap_or("-")
            );
            Ok(())
        }
        CronCmd::Remove { job } => {
            let (jobs, _) = cron_jobs(paths)?;
            let removed = jobs.resolve(&job)?;
            if let Ok(mut client) = rt.block_on(IpcClient::connect(paths)) {
                let _ =
                    rt.block_on(client.call("cron.cancel", json!({"job_id": removed.id.clone()})));
                // Give an in-flight run up to 5s to record `cancelled` first.
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while std::time::Instant::now() < deadline {
                    let running = rt
                        .block_on(client.call("cron.status", json!({})))
                        .ok()
                        .and_then(|status| {
                            status
                                .get("running_jobs")
                                .and_then(Value::as_array)
                                .map(|rows| {
                                    rows.iter()
                                        .any(|id| id.as_str() == Some(removed.id.as_str()))
                                })
                        })
                        .unwrap_or(false);
                    if !running {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            }
            let removed = crate::cron::jobs::remove_job(&jobs, &removed.id)?;
            if let Ok(store) = rt.block_on(crate::cron::store::CronStore::open(paths)) {
                let _ = rt.block_on(store.delete_notepad(&removed.id));
            }
            println!("已删除 cron 任务 {}（{}）", removed.id, removed.name);
            Ok(())
        }
        CronCmd::Run { job, prompt } => {
            let (jobs, _) = cron_jobs(paths)?;
            let record = jobs.resolve(&job)?;
            let result = daemon_call(
                paths,
                rt,
                "cron.trigger",
                json!({"job_id": record.id, "prompt": prompt, "source": "cli"}),
            )?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(())
        }
        CronCmd::Cancel { job, reason } => {
            let (jobs, _) = cron_jobs(paths)?;
            let record = jobs.resolve(&job)?;
            let result = daemon_call(paths, rt, "cron.cancel", json!({"job_id": record.id}))?;
            let ok = result.get("ok").and_then(Value::as_bool).unwrap_or(false);
            let note = reason
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(|value| format!("（{value}）"))
                .unwrap_or_default();
            if ok {
                println!("已请求取消 cron 任务 {}{note}", record.id);
            } else {
                println!("该任务当前没有运行中的实例: {}{note}", record.id);
            }
            Ok(())
        }
        CronCmd::Status => {
            let status = daemon_call(paths, rt, "cron.status", json!({}))?;
            println!("{}", serde_json::to_string_pretty(&status)?);
            Ok(())
        }
        CronCmd::Runs { job, limit } => {
            let limit = limit.clamp(1, 500);
            let job_id = match job {
                Some(job) => Some(cron_jobs(paths)?.0.resolve(&job)?.id),
                None => None,
            };
            let store = rt.block_on(crate::cron::store::CronStore::open(paths))?;
            let rows = rt.block_on(store.list_executions(job_id.as_deref(), limit))?;
            if rows.is_empty() {
                println!("没有运行记录。");
            } else {
                for row in rows {
                    println!("{}", crate::cron::store::describe_execution(&row));
                }
            }
            Ok(())
        }
        CronCmd::Incidents { state, action, id } => {
            let store = rt.block_on(crate::cron::store::CronStore::open(paths))?;
            match action.as_deref() {
                Some("ack") => {
                    let Some(id) = id else {
                        bail!("--action ack 需要 --id");
                    };
                    let ok = rt.block_on(store.ack_incident(&id))?;
                    println!(
                        "{}",
                        if ok {
                            "已关闭该 incident"
                        } else {
                            "未找到该 incident"
                        }
                    );
                }
                Some(other) => bail!("未知 --action {other}（可用: ack）"),
                None => {
                    if let Some(state) = state.as_deref()
                        && !crate::cron::store::INCIDENT_STATES.contains(&state)
                    {
                        bail!(
                            "未知 incident 状态 {state}（可用: {}）",
                            crate::cron::store::INCIDENT_STATES.join(", ")
                        );
                    }
                    let rows = rt.block_on(store.list_incidents(state.as_deref()))?;
                    if rows.is_empty() {
                        println!("没有 incident。");
                    } else {
                        for row in rows {
                            println!(
                                "{} {} job={} state={} occurrences={} last={}\n  {}",
                                row.id,
                                row.failure_type,
                                row.job_id,
                                row.state,
                                row.occurrences,
                                row.last_at,
                                row.detail.lines().next().unwrap_or("")
                            );
                        }
                    }
                }
            }
            Ok(())
        }
        CronCmd::Notepad {
            job,
            action,
            key,
            value,
        } => {
            let (jobs, _) = cron_jobs(paths)?;
            let record = jobs.resolve(&job)?;
            let store = rt.block_on(crate::cron::store::CronStore::open(paths))?;
            match action.as_deref().unwrap_or("list") {
                "list" => {
                    let rows = rt.block_on(store.notepad_list(&record.id))?;
                    if rows.is_empty() {
                        println!("notepad 为空。");
                    } else {
                        for (key, value) in rows {
                            println!("{key}: {value}");
                        }
                    }
                }
                "get" => {
                    let Some(key) = key else {
                        bail!("--action get 需要 --key");
                    };
                    match rt.block_on(store.notepad_get(&record.id, &key))? {
                        Some(value) => println!("{value}"),
                        None => println!("(没有 {key})"),
                    }
                }
                "set" => {
                    let (Some(key), Some(value)) = (key, value) else {
                        bail!("--action set 需要 --key 与 --value");
                    };
                    rt.block_on(store.notepad_set(&record.id, &key, &value))?;
                    println!("已写入 notepad {key}");
                }
                "delete" => {
                    let Some(key) = key else {
                        bail!("--action delete 需要 --key");
                    };
                    let deleted = rt.block_on(store.notepad_delete(&record.id, &key))?;
                    println!(
                        "{}",
                        if deleted {
                            "已删除"
                        } else {
                            "未找到该 key"
                        }
                    );
                }
                other => bail!("未知 --action {other}（可用: list/get/set/delete）"),
            }
            Ok(())
        }
        CronCmd::Doctor => {
            let (jobs, config) = cron_jobs(paths)?;
            let all = jobs.all()?;
            let issues = crate::cron::scheduler::doctor_report(
                &all,
                &config.cron,
                config.telegram.enabled(),
                jobs.scripts_dir(),
            );
            if issues.is_empty() {
                println!("没有发现问题（{} 个任务）。", all.len());
            } else {
                for issue in issues {
                    println!("- {issue}");
                }
            }
            Ok(())
        }
        CronCmd::Tick => {
            let result = daemon_call(paths, rt, "cron.tick", json!({}))?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(())
        }
    }
}

pub(crate) fn cron_jobs(paths: &PishPaths) -> Result<(crate::cron::jobs::Jobs, Config)> {
    let config = Config::load(paths)?;
    let zone = crate::cron::schedule::JobZone::from_config(config.cron.timezone.as_deref())?;
    Ok((crate::cron::jobs::Jobs::new(paths, zone), config))
}

pub(crate) fn create_cron(paths: &PishPaths, args: CreateArgs) -> Result<()> {
    let (jobs, config) = cron_jobs(paths)?;
    let enabled_toolsets = parse_toolsets(args.enabled_toolsets.as_deref())?;
    let new = crate::cron::jobs::NewJob {
        name: args.name,
        schedule: args.schedule,
        prompt: args.prompt,
        skills: clean_list(args.skills),
        deliver: args.deliver,
        failure_deliver: args.failure_deliver,
        repeat: args.repeat,
        catch_up: parse_switch(args.catch_up.as_deref(), "--catch-up")?,
        wrap_response: parse_switch(args.wrap_response.as_deref(), "--wrap-response")?,
        script: args.script,
        no_agent: args.no_agent,
        monitor: args.monitor,
        context_from: clean_list(args.context_from),
        continuity: args.continuity,
        enabled_toolsets,
        workdir: args.workdir,
        timezone: args.timezone,
        grace_minutes: args.grace_minutes,
        paused: args.paused,
        paused_reason: args.paused_reason,
        interpreter: None,
    };
    let job = crate::cron::jobs::create_job(&jobs, config.telegram.enabled(), new)?;
    println!(
        "已创建 cron 任务 {}（{}），下次运行: {}，投递: {}",
        job.id,
        job.name,
        job.next_run_at.as_deref().unwrap_or("-"),
        job.deliver_target()
    );
    Ok(())
}

pub(crate) fn patch_from_edit(args: &EditArgs) -> Result<crate::cron::jobs::JobPatch> {
    let wrap_response = match args.wrap_response.as_deref() {
        Some(value) => match value.trim().to_ascii_lowercase().as_str() {
            "inherit" | "default" => Some(None),
            "on" | "true" | "yes" => Some(Some(true)),
            "off" | "false" | "no" => Some(Some(false)),
            other => bail!("--wrap-response 只能是 on/off/inherit: {other}"),
        },
        None => None,
    };
    Ok(crate::cron::jobs::JobPatch {
        name: args.name.clone(),
        prompt: args.prompt.clone(),
        schedule: args.schedule.clone(),
        skills: (!args.skills.is_empty()).then(|| clean_list(args.skills.clone())),
        deliver: args.deliver.clone(),
        failure_deliver: args.failure_deliver.clone(),
        repeat: args.repeat,
        catch_up: parse_switch(args.catch_up.as_deref(), "--catch-up")?,
        wrap_response,
        script: args.script.clone(),
        no_agent: args.no_agent,
        monitor: args.monitor.clone(),
        context_from: (!args.context_from.is_empty())
            .then(|| clean_list(args.context_from.clone())),
        continuity: args.continuity,
        enabled_toolsets: parse_toolsets(args.enabled_toolsets.as_deref())?,
        clear_enabled_toolsets: args.clear_enabled_toolsets,
        workdir: args.workdir.clone(),
        timezone: args.timezone.clone(),
        grace_minutes: args.grace_minutes,
        paused: args.paused,
        paused_reason: args.paused_reason.clone(),
        run_at: None,
    })
}

pub(crate) fn clean_list(values: Vec<String>) -> Vec<String> {
    values
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect()
}

pub(crate) fn parse_toolsets(value: Option<&str>) -> Result<Option<Vec<String>>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let names: Vec<String> = value
        .split(',')
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .collect();
    let resolved = crate::tools::toolsets::resolve(&names).map_err(anyhow::Error::msg)?;
    Ok(Some(resolved))
}

pub(crate) fn parse_switch(value: Option<&str>, flag: &str) -> Result<Option<bool>> {
    let Some(value) = value else {
        return Ok(None);
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => Ok(Some(true)),
        "off" | "false" | "no" | "0" => Ok(Some(false)),
        other => bail!("{flag} 只能是 on/off: {other}"),
    }
}
