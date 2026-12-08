use super::*;

pub(crate) async fn dispatch(
    state: &Arc<AppState>,
    id: u64,
    method: &str,
    params: Value,
    tx: UnboundedSender<WireMsg>,
) -> Result<()> {
    match method {
        "runtime.describe" => {
            let report = crate::report::RuntimeReport::collect(state).await?;
            send_result(&tx, id, serde_json::to_value(report)?);
        }
        "runtime.busy" => {
            let sessions = state.sessions.busy_sessions();
            send_result(&tx, id, json!({ "sessions": sessions }));
        }
        "session.usage" => {
            let session_id = required_str(&params, "session_id")?;
            let session = state.sessions.get(session_id).await?;
            let report = crate::report::session_report(state, &session).await?;
            send_result(&tx, id, serde_json::to_value(report)?);
        }
        "session.ack_interrupted" => {
            let session_id = required_str(&params, "session_id")?;
            let session = state.sessions.get(session_id).await?;
            session.clear_interrupted(state.sessions.store()).await?;
            send_result(&tx, id, json!({"ok": true}));
        }
        "runtime.shutdown" => {
            send_result(&tx, id, json!({"ok": true}));
            state.shutdown.cancel();
        }
        "runtime.restart" => {
            let force = params
                .get("force")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !force {
                let busy = state.sessions.busy_sessions();
                if !busy.is_empty() {
                    bail!(
                        "{}；用 /restart force 强制重启",
                        crate::handoff::format_busy(&busy)
                    );
                }
            }
            if !state.begin_handoff() {
                bail!("重启或更新已在进行中，请稍候");
            }
            let launched = crate::handoff::prepare(
                &state.paths,
                &state.config,
                None,
                force,
                crate::handoff::HandoffAction::Restart,
                None,
            )
            .and_then(|request| crate::handoff::launch(&state.paths, request));
            if let Err(err) = launched {
                state.abort_handoff();
                return Err(err);
            }
            send_result(&tx, id, json!({"ok": true, "message": "正在重启 daemon…"}));
            let state = Arc::clone(state);
            tokio::spawn(async move {
                // 让 IPC 响应先 flush；本地 socket 上 250ms 足够。
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                state.shutdown.cancel();
            });
        }
        "session.create" => {
            let model = params
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or(&state.config.model)
                .to_string();
            let system_prompt = build_system_prompt(
                &state.paths,
                &state.config,
                &state.config.workspace,
                &model,
                None,
                None,
            );
            // Only these two are client-selectable; `cron` is reserved for the
            // scheduler so a caller cannot smuggle a session past retention.
            let kind = match params.get("kind").and_then(Value::as_str) {
                Some("ephemeral") => "ephemeral",
                _ => "user",
            };
            let session = state
                .sessions
                .create_kind(&model, system_prompt, kind)
                .await?;
            send_result(&tx, id, json!({"session": session.info()}));
        }
        "session.resume" => {
            let session_id = required_str(&params, "session_id")?;
            let session = state.sessions.resume(session_id).await?;
            send_result(&tx, id, json!({"session": session.info()}));
        }
        "session.messages" => {
            let session_id = required_str(&params, "session_id")?;
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(20)
                .clamp(1, 100) as usize;
            let before_seq = params.get("before_seq").and_then(Value::as_i64);
            let session = state.sessions.get(session_id).await?;
            let (selected, total, filtered_total) = session.page_messages(limit, before_seq);
            let messages: Vec<Value> = selected
                .iter()
                .map(|message| message_payload(message.as_ref()))
                .collect();
            send_result(
                &tx,
                id,
                json!({
                    "messages": messages,
                    "total": total,
                    "filtered_total": filtered_total,
                    "limit": limit,
                }),
            );
        }
        "session.list" => {
            let include_cron = params.get("all").and_then(Value::as_bool).unwrap_or(false);
            let sessions = state.sessions.list(50, include_cron).await?;
            send_result(&tx, id, json!({"sessions": sessions}));
        }
        "session.search" => {
            let query = required_str(&params, "query")?;
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(20)
                .clamp(1, 50) as i64;
            let results = state
                .sessions
                .store()
                .search_messages(query, limit, crate::store::SearchOptions::default())
                .await?;
            send_result(&tx, id, json!({"results": results}));
        }
        "session.read_around" => {
            let message_id = required_str(&params, "message_id")?;
            let window = params
                .get("window")
                .and_then(Value::as_u64)
                .unwrap_or(5)
                .clamp(1, 20) as usize;
            let Some(message) = state
                .sessions
                .store()
                .load_message_by_id(message_id)
                .await?
            else {
                bail!("消息不存在: {message_id}");
            };
            let messages = state
                .sessions
                .store()
                .load_messages_around(&message.session_id, message_id, window)
                .await?;
            if messages.is_empty() {
                bail!("该消息没有可读取的上下文: {message_id}");
            }
            send_result(
                &tx,
                id,
                json!({
                    "session_id": message.session_id,
                    "anchor_id": message_id,
                    "window": window,
                    "messages": messages.iter().map(message_payload).collect::<Vec<_>>(),
                }),
            );
        }
        "session.set_model" => {
            let session_id = required_str(&params, "session_id")?;
            let model = required_str(&params, "model")?;
            let session = state.sessions.get(session_id).await?;
            session.set_model(state.sessions.store(), model).await?;
            // The prompt names the model and carries model-specific guidance.
            // Rebuild it now; the next turn reads the new bytes.
            refresh_system_prompt(state, &session).await?;
            send_result(&tx, id, json!({"ok": true}));
        }
        "session.refresh_prompt" => {
            let session_id = required_str(&params, "session_id")?;
            let session = state.sessions.get(session_id).await?;
            refresh_system_prompt(state, &session).await?;
            send_result(&tx, id, json!({"ok": true}));
        }
        "session.steer" => {
            let session_id = required_str(&params, "session_id")?;
            let text = required_str(&params, "text")?;
            let session = state.sessions.get(session_id).await?;
            if session.active_turn_id().is_none() {
                bail!("当前没有进行中的回合");
            }
            let queued = session.queue_steering(text);
            send_result(&tx, id, json!({"ok": true, "queued": queued}));
        }
        "session.set_reasoning" => {
            let session_id = required_str(&params, "session_id")?;
            let level = required_str(&params, "level")?;
            let session = state.sessions.get(session_id).await?;
            let trimmed = level.trim();
            let level = if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("auto")
                || trimmed.eq_ignore_ascii_case("reset")
            {
                None
            } else {
                Some(
                    crate::reasoning::ReasoningLevel::parse(trimmed)
                        .map_err(|err| anyhow::anyhow!(err))?,
                )
            };
            session
                .set_reasoning_effort(state.sessions.store(), level)
                .await?;
            send_result(&tx, id, json!({"ok": true}));
        }
        "session.set_title" => {
            let session_id = required_str(&params, "session_id")?;
            let title = required_str(&params, "title")?;
            let session = state.sessions.get(session_id).await?;
            session.set_title(state.sessions.store(), title).await?;
            send_result(&tx, id, json!({"ok": true}));
        }
        "session.interrupt" => {
            let session_id = required_str(&params, "session_id")?;
            let session = state.sessions.get(session_id).await?;
            let expected = params.get("turn_id").and_then(Value::as_str);
            let outcome = session.interrupt(expected);
            let killed = state.processes.kill_session(&session.id).await;
            let subagents_cancelled = state.subagents.cancel_session(&session.id).await;
            send_result(
                &tx,
                id,
                json!({
                    "interrupt": outcome,
                    "background_killed": killed,
                    "subagents_cancelled": subagents_cancelled,
                }),
            );
        }
        "session.delete" => {
            let session_id = required_str(&params, "session_id")?;
            state.delete_session(session_id).await?;
            send_result(&tx, id, json!({"ok": true}));
        }
        "session.clarify_respond" => {
            let session_id = required_str(&params, "session_id")?;
            let clarify_id = required_str(&params, "clarify_id")?;
            let values = params
                .get("values")
                .and_then(Value::as_array)
                .map(|values| {
                    values
                        .iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let session = state.sessions.get(session_id).await?;
            if params
                .get("cancel")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                // Abandoned (session switched away): drop the sender so the
                // tool reports `cancelled` instead of a skip it never got.
                session.cancel_clarify(clarify_id);
            } else {
                session
                    .answer_clarify(clarify_id, values)
                    .map_err(anyhow::Error::msg)?;
            }
            send_result(&tx, id, json!({"ok": true}));
        }
        "session.attach_turn" => {
            let session_id = required_str(&params, "session_id")?.to_string();
            let session = state.sessions.get(&session_id).await?;
            // An attaching viewer declares whether it answers clarify
            // questions; only then do the questions reach its stream.
            let interactive = params
                .get("interactive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if interactive {
                session.set_clarify_available(true);
            }
            let clarify = WireClarify::for_client(interactive);
            let current = session.current_turn_events();
            let queued = session.queued_turn_events();
            for (_, events) in current.iter().chain(queued.iter()) {
                let rx = events.subscribe();
                tokio::spawn(wire_forward(session_id.clone(), rx, tx.clone(), clarify));
            }
            let queued_ids = queued
                .iter()
                .map(|(turn_id, _)| turn_id.clone())
                .collect::<Vec<_>>();
            send_result(
                &tx,
                id,
                json!({
                    "attached": current.is_some() || !queued.is_empty(),
                    "turn_id": current.as_ref().map(|(turn_id, _)| turn_id),
                    "queued": queued_ids,
                }),
            );
        }
        "session.watch_notices" => {
            let session_id = required_str(&params, "session_id")?.to_string();
            let session = state.sessions.get(&session_id).await?;
            let rx = session.notice_events().subscribe();
            tokio::spawn(wire_forward_notice(session_id, rx, tx.clone()));
            send_result(&tx, id, json!({"watching": true}));
        }
        "session.pending_clarify" => {
            let session_id = required_str(&params, "session_id")?;
            let session = state.sessions.get(session_id).await?;
            send_result(&tx, id, json!({"pending": session.pending_clarify_info()}));
        }
        "session.queue" => {
            let session_id = required_str(&params, "session_id")?;
            let session = state.sessions.get(session_id).await?;
            send_result(
                &tx,
                id,
                json!({
                    "session_id": session.id,
                    "paused": session.is_queue_paused(),
                    "queued": session.queued_len(),
                    "items": session.queue_snapshot(),
                }),
            );
        }
        "session.queue_cancel" => {
            let session_id = required_str(&params, "session_id")?;
            let admission_id = required_str(&params, "admission_id")?;
            let session = state.sessions.get(session_id).await?;
            match session.remove_queued(admission_id) {
                Some((index, prompt)) => {
                    let cancelled = state
                        .sessions
                        .store()
                        .cancel_admission(&prompt.admission_id, "user cancelled")
                        .await?;
                    if cancelled {
                        turn_loop::admission::delete_queue_images(
                            &state.paths,
                            &session.id,
                            &prompt.admission_id,
                        );
                        if !session.is_queue_paused() && !session.is_busy() {
                            start_next_queued(state, &session);
                        }
                        send_result(&tx, id, json!({"cancelled": true, "reason": "cancelled"}));
                    } else {
                        session.restore_queued_at(index, prompt);
                        if !session.is_queue_paused() && !session.is_busy() {
                            start_next_queued(state, &session);
                        }
                        send_result(
                            &tx,
                            id,
                            json!({"cancelled": false, "reason": "already_started"}),
                        );
                    }
                }
                None => {
                    let status = state
                        .sessions
                        .store()
                        .get_admission(admission_id)
                        .await?
                        .map(|row| row.status)
                        .unwrap_or_else(|| "not_found".to_string());
                    send_result(&tx, id, json!({"cancelled": false, "reason": status}));
                }
            }
        }
        "session.queue_clear" => {
            let session_id = required_str(&params, "session_id")?;
            let session = state.sessions.get(session_id).await?;
            let prompts = session.clear_queue();
            let mut cancelled = 0usize;
            for (index, prompt) in prompts.into_iter().enumerate() {
                match state
                    .sessions
                    .store()
                    .cancel_admission(&prompt.admission_id, "queue cleared")
                    .await
                {
                    Ok(true) => {
                        turn_loop::admission::delete_queue_images(
                            &state.paths,
                            &session.id,
                            &prompt.admission_id,
                        );
                        cancelled += 1;
                    }
                    Ok(false) => session.restore_queued_at(index, prompt),
                    Err(err) => {
                        log::warn!("清空队列时取消失败: {err:#}");
                        session.restore_queued_at(index, prompt);
                    }
                }
            }
            send_result(&tx, id, json!({"cancelled": cancelled}));
        }
        "session.compact" => {
            let session_id = required_str(&params, "session_id")?.to_string();
            let session = state.sessions.get(&session_id).await?;
            let (events, rx) = turn_events();
            tokio::spawn(wire_forward(
                session_id,
                rx,
                tx.clone(),
                WireClarify::Interactive,
            ));
            let turn_id = compression::start_compaction(state.clone(), session, events).await?;
            send_result(&tx, id, json!({"started": true, "turn_id": turn_id}));
        }
        "session.resolve_unknown" => {
            let session_id = required_str(&params, "session_id")?;
            let resolved = state.sessions.resolve_unknown(session_id).await?;
            if let Ok(session) = state.sessions.resume(session_id).await {
                start_next_queued(state, &session);
            }
            send_result(&tx, id, json!({"resolved": resolved}));
        }
        "memory.get" => {
            let memory = memory::read(&state.paths, MemoryTarget::Memory)?;
            let user = memory::read(&state.paths, MemoryTarget::User)?;
            send_result(&tx, id, json!({"memory": memory, "user": user}));
        }
        "memory.append" => {
            let target = MemoryTarget::parse(required_str(&params, "target")?)?;
            let content = required_str(&params, "content")?;
            let text = memory::append(&state.paths, target, content)?;
            send_result(&tx, id, json!({"content": text}));
        }
        "prompt.attach" => {
            let session_id = required_str(&params, "session_id")?.to_string();
            let admission_id = params.get("admission_id").and_then(Value::as_str);
            let turn_id = params.get("turn_id").and_then(Value::as_str);
            // Same contract as `prompt.submit`: the attacher says whether it
            // renders and answers clarify questions.
            let interactive = params
                .get("interactive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if admission_id.is_none() && turn_id.is_none() {
                bail!("需要 admission_id 或 turn_id");
            }
            let session = state.sessions.get(&session_id).await?;
            if interactive {
                session.set_clarify_available(true);
            }
            let attach = match session.attach(admission_id, turn_id) {
                crate::session::AttachResult::NotFound => match admission_id {
                    Some(admission_id) => {
                        match state.sessions.store().get_admission(admission_id).await? {
                            Some(row) => crate::session::AttachResult::Finished {
                                status: row.status,
                                turn_id: row.turn_id,
                            },
                            None if session.is_queue_paused() => {
                                crate::session::AttachResult::Paused
                            }
                            None => crate::session::AttachResult::NotFound,
                        }
                    }
                    None if session.is_queue_paused() => crate::session::AttachResult::Paused,
                    None => crate::session::AttachResult::NotFound,
                },
                other => other,
            };
            match attach {
                crate::session::AttachResult::Attached {
                    events: attach_events,
                    running,
                    turn_id,
                    admission_id,
                    receiver_count,
                } => {
                    let mut count = receiver_count;
                    if count == 0 {
                        let rx = attach_events.subscribe();
                        count = 1;
                        let clarify = WireClarify::for_client(interactive);
                        tokio::spawn(wire_forward(session_id.clone(), rx, tx.clone(), clarify));
                    }
                    send_result(
                        &tx,
                        id,
                        json!({
                            "attached": true,
                            "running": running,
                            "turn_id": turn_id,
                            "admission_id": admission_id,
                            "receiver_count": count,
                        }),
                    );
                }
                crate::session::AttachResult::Finished { status, turn_id } => send_result(
                    &tx,
                    id,
                    json!({"attached": false, "status": status, "turn_id": turn_id}),
                ),
                crate::session::AttachResult::Paused => {
                    send_result(&tx, id, json!({"attached": false, "status": "paused"}))
                }
                crate::session::AttachResult::NotFound => {
                    send_result(&tx, id, json!({"attached": false, "status": "not_found"}))
                }
            }
        }
        "prompt.submit" => {
            let session_id = required_str(&params, "session_id")?.to_string();
            let text = required_str(&params, "text")?.to_string();
            let submission_id = params
                .get("submission_id")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            // The submitting client declares whether its event loop renders
            // and answers clarify questions; a headless `pish "<prompt>"`
            // loop does not, so its turns must not park a question.
            let interactive = params
                .get("interactive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let session = state.sessions.get(&session_id).await?;
            let origin = params
                .get("origin")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let input = TurnInput {
                text,
                images: Vec::new(),
                origin,
                origin_message_id: None,
                clarify: interactive,
            };

            let (events, event_rx) = turn_events();
            tokio::spawn(wire_forward(
                session_id.clone(),
                event_rx,
                tx.clone(),
                WireClarify::for_client(interactive),
            ));

            let outcome = submit_turn(
                state.clone(),
                session.clone(),
                input,
                CancellationToken::new(),
                events,
                PromptKind::User,
                QueuePlacement::Back,
                submission_id,
            )
            .await
            .map_err(anyhow::Error::msg)?;
            let mut attached = outcome.attached;
            let mut already_attached = outcome.already_attached;
            // The interactive client that just attached is the live viewer; let
            // queued turns ask questions from here on.
            if interactive {
                session.set_clarify_available(true);
            }
            if !attached
                && matches!(outcome.status.as_str(), "queued" | "started")
                && let crate::session::AttachResult::Attached {
                    events: attach_events,
                    receiver_count,
                    ..
                } = session.attach(Some(&outcome.admission_id), Some(&outcome.turn_id))
            {
                if receiver_count == 0 {
                    let rx = attach_events.subscribe();
                    // An interactive client needs the stream without the
                    // delivery-only filter; anything else keeps the filter.
                    let clarify = WireClarify::for_client(interactive);
                    tokio::spawn(wire_forward(session_id.clone(), rx, tx.clone(), clarify));
                    attached = true;
                } else {
                    already_attached = true;
                }
            }
            send_result(
                &tx,
                id,
                json!({
                    "accepted": true,
                    "started": outcome.started,
                    "queued": outcome.queued,
                    "paused": outcome.paused,
                    "admission_id": outcome.admission_id,
                    "turn_id": outcome.turn_id,
                    "position": outcome.position,
                    "attached": attached,
                    "already_attached": already_attached,
                    "status": outcome.status,
                }),
            );
        }
        "cron.trigger" => {
            let job_id = required_str(&params, "job_id")?.to_string();
            let prompt = params
                .get("prompt")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let source = params
                .get("source")
                .and_then(Value::as_str)
                .unwrap_or("cli")
                .to_string();
            let trigger = crate::cron::service::CronTrigger {
                job_id,
                prompt,
                source,
                notify_session: None,
            };
            let result = crate::cron::scheduler::dispatch_trigger(state, trigger).await?;
            send_result(&tx, id, result);
        }
        "cron.cancel" => {
            let job_id = required_str(&params, "job_id")?;
            let cancelled = state.cron.cancel(job_id);
            send_result(&tx, id, json!({"ok": cancelled, "job_id": job_id}));
        }
        "cron.tick" => {
            let executed = crate::cron::scheduler::tick(state).await?;
            send_result(&tx, id, json!({"executed": executed}));
        }
        "cron.status" => {
            let status = crate::cron::scheduler::status(state).await?;
            send_result(&tx, id, status);
        }
        _ => bail!("未知方法: {method}"),
    }
    Ok(())
}
