use super::*;
use crate::channel::ChannelRoute;

pub(crate) async fn run_queue(state: Arc<AppState>, session: Arc<Session>, first: QueuedPrompt) {
    let mut next = Some(first);
    while let Some(queued) = next {
        // Shutdown: leave this and later queued prompts durable for the next
        // startup instead of starting a new turn while the daemon is exiting.
        // Do not pop the next prompt on the way out.
        if state.shutdown.is_cancelled() {
            session.finish_turn_keep_queue();
            break;
        }
        if queued.from_steer {
            publish_steer_update(&state, &session).await;
            spawn_promoted_surface(&state, &session, &queued);
        }
        let QueuedPrompt {
            admission_id,
            turn_id,
            input,
            cancel,
            events,
            kind,
            ..
        } = queued;
        // Foreground priority: a user turn preempts a review from the previous
        // turn, bounded so a wedged provider call cannot delay the prompt.
        if kind == PromptKind::User {
            session.preempt_review(crate::review::CANCEL_TIMEOUT).await;
        }
        let options = TurnOptions {
            max_iterations: state.config.max_turn_iterations,
            excluded_tools: Vec::new(),
            inactivity_timeout_seconds: None,
        };
        let notice = kind == PromptKind::SubagentNotice;
        let panic_turn_id = turn_id.clone();
        let outcome = AssertUnwindSafe(run_turn_once(
            state.clone(),
            session.clone(),
            input,
            cancel,
            events,
            turn_id,
            Some(admission_id),
            options,
            notice,
        ))
        .catch_unwind()
        .await;
        let interrupted = match &outcome {
            Ok(outcome) => outcome.status == crate::turn_loop::TurnStatus::Interrupted,
            Err(payload) => {
                log::error!(
                    "队列运行 panic，会话 {}: {}",
                    session.id,
                    super::turn::panic_message(payload.as_ref())
                );
                let _ = state
                    .sessions
                    .store()
                    .clear_active_turn_if_matches(&session.id, &panic_turn_id)
                    .await;
                false
            }
        };
        if interrupted {
            // A user stop drops pending corrections but must not lose
            // background notices that finished while the turn was running.
            let pending = session.clear_steers();
            let mut changed = false;
            for item in pending {
                changed = true;
                if item.kind.is_notice() {
                    if let Err(err) = session.requeue_notice_steer(item) {
                        log::warn!("中断时保留通知插话失败: {err}");
                    }
                } else if let Some(admission_id) = item.admission_id.as_deref() {
                    if let Err(err) = state
                        .sessions
                        .store()
                        .cancel_admission(admission_id, "turn interrupted")
                        .await
                    {
                        log::warn!("取消未生效插话失败 {admission_id}: {err:#}");
                    }
                    crate::turn_loop::admission::delete_queue_images(
                        &state.paths,
                        &session.id,
                        admission_id,
                    );
                }
            }
            if changed {
                publish_steer_update(&state, &session).await;
            }
        }
        if state.shutdown.is_cancelled() {
            session.finish_turn_keep_queue();
            next = None;
        } else {
            next = session.finish_turn();
            if next.is_some() {
                // The next queued prompt is already marked Running in memory;
                // publish now so the sidebar never sees an intermediate Idle.
                crate::webui::publish_upsert(&state, &session).await;
            }
        }
    }
    if !state.shutdown.is_cancelled() {
        deliver_pending_notices(state.clone(), session.clone()).await;
    }
    // Authoritative final state after finish_turn()/finish_turn_keep_queue() and
    // any follow-up notice turn have settled the in-memory activity.
    crate::webui::publish_upsert(&state, &session).await;
    // The turn's history is what made this session grow; measure it again now
    // that the last external `Arc` is gone.
    state.sessions.enforce_limits();
}

/// A promoted steer becomes a standalone turn. Its admission had no surface
/// consumer attached, so attach the channel-specific one now.
fn spawn_promoted_surface(state: &Arc<AppState>, session: &Arc<Session>, prompt: &QueuedPrompt) {
    let rx = prompt.events.subscribe();
    let notice = prompt.kind.is_notice();
    match prompt.input.origin.as_ref() {
        Some(ChannelRoute::WebUi { .. }) if state.config.webui.enabled() => {
            crate::webui::spawn_turn_bridge(
                state.clone(),
                session.clone(),
                prompt.input.text.clone(),
                prompt.input.attachments.clone(),
                notice,
                rx,
            );
        }
        Some(ChannelRoute::Telegram { chat_id }) if state.config.telegram.enabled() => {
            if notice {
                tokio::spawn(super::notices::deliver_notice_events(
                    state.clone(),
                    session.clone(),
                    prompt.input.origin.clone(),
                    prompt.input.text.clone(),
                    rx,
                ));
            } else {
                tokio::spawn(super::notices::telegram_queue_delivery(
                    state.clone(),
                    session.clone(),
                    *chat_id,
                    rx,
                ));
            }
        }
        _ => drop(rx),
    }
}

pub(crate) async fn publish_steer_update(state: &Arc<AppState>, session: &Arc<Session>) {
    let info = session.info();
    if crate::channel::is_webui_conversation(&info.channel, &info.kind)
        && state.config.webui.enabled()
    {
        state
            .webui
            .publish_event(
                &session.id,
                crate::webui::protocol::ConversationEvent::SteerUpdated {
                    steers: crate::webui::view::steer_items(session),
                },
            )
            .await;
    }
}

pub(crate) fn spawn_run_queue(state: Arc<AppState>, session: Arc<Session>, prompt: QueuedPrompt) {
    let future: futures::future::BoxFuture<'static, ()> =
        Box::pin(run_queue(state, session, prompt));
    tokio::spawn(future);
}

#[allow(dead_code)] // Queue/turn bookkeeping read by callers and tests.
#[derive(Debug, Clone)]
pub(crate) struct SubmitOutcome {
    pub admission_id: String,
    pub turn_id: String,
    pub started: bool,
    pub queued: bool,
    pub steered: bool,
    pub paused: bool,
    pub position: usize,
    pub attached: bool,
    pub already_attached: bool,
    pub status: String,
    /// False when this submission hit an existing admission with the same
    /// submission id; the caller does not own a fresh event stream then.
    pub created: bool,
}

/// Persist the admission before it enters the in-memory queue, so a crash keeps
/// the prompt and a duplicate `submission_id` is idempotent.
#[expect(
    clippy::too_many_arguments,
    reason = "internal helper; a parameter struct would only rename the same values without a second call site to justify it"
)]
pub(crate) async fn submit_turn(
    state: Arc<AppState>,
    session: Arc<Session>,
    input: TurnInput,
    cancel: CancellationToken,
    events: TurnEvents,
    kind: PromptKind,
    placement: QueuePlacement,
    submission_id: Option<String>,
) -> std::result::Result<SubmitOutcome, String> {
    submit_turn_with_delivery(
        state,
        session,
        input,
        cancel,
        events,
        kind,
        placement,
        submission_id,
        DeliveryMode::Queue,
    )
    .await
}

/// Submit a prompt with an explicit delivery preference. A steer that cannot
/// enter the running turn (idle, compacting, paused) falls back to the normal
/// turn/queue path using the same durable admission.
#[expect(
    clippy::too_many_arguments,
    reason = "internal helper; a parameter struct would only rename the same values without a second call site to justify it"
)]
pub(crate) async fn submit_turn_with_delivery(
    state: Arc<AppState>,
    session: Arc<Session>,
    mut input: TurnInput,
    cancel: CancellationToken,
    events: TurnEvents,
    kind: PromptKind,
    placement: QueuePlacement,
    submission_id: Option<String>,
    delivery: DeliveryMode,
) -> std::result::Result<SubmitOutcome, String> {
    let submission_id = submission_id.unwrap_or_else(|| Uuid::new_v4().to_string());
    let admission_id = Uuid::new_v4().to_string();
    let turn_id = Uuid::new_v4().to_string();
    let images_json = if input.images.is_empty() {
        "[]".to_string()
    } else {
        match turn_loop::admission::persist_queue_images(
            &state.paths,
            &session.id,
            &admission_id,
            &input.images,
        ) {
            Ok(json) => json,
            Err(err) => {
                turn_loop::admission::delete_queue_images(&state.paths, &session.id, &admission_id);
                return Err(format!("{err:#}"));
            }
        }
    };
    let paused = session.is_queue_paused();
    let files_json = crate::attachments::stored_files_json(&input.attachments);
    let origin_wire = input.origin.as_ref().map(ChannelRoute::as_wire);
    let (row, created) = state
        .sessions
        .store()
        .enqueue_admission(SubmitAdmission {
            id: &admission_id,
            session_id: &session.id,
            submission_id: &submission_id,
            text: &input.text,
            origin: origin_wire.as_deref(),
            kind: kind.as_str(),
            delivery: delivery.as_str(),
            images_json: &images_json,
            files_json: files_json.as_deref(),
        })
        .await
        .map_err(|err| {
            if images_json != "[]" {
                turn_loop::admission::delete_queue_images(&state.paths, &session.id, &admission_id);
            }
            format!("{err:#}")
        })?;
    if !created {
        if images_json != "[]" {
            turn_loop::admission::delete_queue_images(&state.paths, &session.id, &admission_id);
        }
        let (already_attached, attached_turn) =
            match session.attach(Some(&row.id), row.turn_id.as_deref()) {
                crate::session::AttachResult::Attached {
                    receiver_count,
                    turn_id,
                    ..
                } => (receiver_count > 0, turn_id),
                _ => (false, row.turn_id.clone().unwrap_or_default()),
            };
        log::info!(
            "重复提交回合: 会话={} admission={} 状态={} 类型={} 来源={} 已附着={already_attached}",
            session.id,
            row.id,
            row.status,
            kind.as_str(),
            origin_wire.as_deref().unwrap_or("-"),
        );
        let steered = row.delivery == "steer"
            && matches!(row.status.as_str(), "queued" | "started" | "completed");
        return Ok(SubmitOutcome {
            admission_id: row.id.clone(),
            turn_id: attached_turn,
            started: row.status == "started",
            queued: row.status == "queued" && !steered,
            steered,
            paused,
            position: session.queued_len(),
            attached: false,
            already_attached,
            status: row.status.clone(),
            created: false,
        });
    }

    if delivery == DeliveryMode::Steer {
        let item = SteerItem::new(Some(row.id.clone()), input, kind, row.created_at.clone());
        match session.try_enqueue_steer(item, state.config.max_queued_prompts) {
            Ok(None) => {
                log::info!(
                    "回合插话: 会话={} admission={} 类型={} 来源={}",
                    session.id,
                    row.id,
                    kind.as_str(),
                    origin_wire.as_deref().unwrap_or("-"),
                );
                publish_steer_update(&state, &session).await;
                return Ok(SubmitOutcome {
                    admission_id: row.id,
                    turn_id: session.active_turn_id().unwrap_or_default(),
                    started: false,
                    queued: false,
                    steered: true,
                    paused,
                    position: 0,
                    attached: false,
                    already_attached: false,
                    status: "steered".to_string(),
                    created: true,
                });
            }
            Ok(Some(returned)) => {
                input = returned.input;
                if let Err(err) = state
                    .sessions
                    .store()
                    .update_admission_delivery(&row.id, DeliveryMode::Queue.as_str())
                    .await
                {
                    log::warn!(
                        "插话回退排队时更新投递方式失败: 会话={} admission={} 错误={err:#}",
                        session.id,
                        row.id,
                    );
                    let _ = state
                        .sessions
                        .store()
                        .finish_admission(
                            &row.id,
                            AdmissionStatus::Cancelled,
                            "enqueue_failed",
                            Some(&format!("{err:#}")),
                        )
                        .await;
                    if images_json != "[]" {
                        turn_loop::admission::delete_queue_images(
                            &state.paths,
                            &session.id,
                            &row.id,
                        );
                    }
                    return Err(format!("{err:#}"));
                }
            }
            Err(err) => {
                log::warn!(
                    "回合插话被拒绝: 会话={} admission={} 类型={} 原因={err}",
                    session.id,
                    row.id,
                    kind.as_str(),
                );
                let _ = state
                    .sessions
                    .store()
                    .finish_admission(
                        &row.id,
                        AdmissionStatus::Cancelled,
                        "steer_failed",
                        Some(&err),
                    )
                    .await;
                if images_json != "[]" {
                    turn_loop::admission::delete_queue_images(&state.paths, &session.id, &row.id);
                }
                return Err(err);
            }
        }
    }

    let prompt = QueuedPrompt {
        admission_id: row.id.clone(),
        turn_id: turn_id.clone(),
        input,
        kind,
        created_at: row.created_at.clone(),
        cancel,
        events,
        from_steer: false,
    };
    match session.begin_or_enqueue(prompt, placement, state.config.max_queued_prompts) {
        Ok(StartOutcome::Started(prompt)) => {
            log::info!(
                "回合提交: 会话={} admission={} 回合={} 结果=已启动 类型={} 来源={}",
                session.id,
                row.id,
                turn_id,
                kind.as_str(),
                origin_wire.as_deref().unwrap_or("-"),
            );
            spawn_run_queue(state, session.clone(), *prompt);
            Ok(SubmitOutcome {
                admission_id: row.id,
                turn_id,
                started: true,
                queued: false,
                steered: false,
                paused,
                position: 0,
                attached: true,
                already_attached: false,
                status: "started".to_string(),
                created: true,
            })
        }
        Ok(StartOutcome::Queued) => {
            log::info!(
                "回合提交: 会话={} admission={} 回合={} 结果=已排队 位置={} 暂停={} 类型={} 来源={}",
                session.id,
                row.id,
                turn_id,
                session.queued_len(),
                paused,
                kind.as_str(),
                origin_wire.as_deref().unwrap_or("-"),
            );
            Ok(SubmitOutcome {
                admission_id: row.id,
                turn_id,
                started: false,
                queued: true,
                steered: false,
                paused,
                position: session.queued_len(),
                attached: true,
                already_attached: false,
                status: "queued".to_string(),
                created: true,
            })
        }
        Err(err) => {
            log::warn!(
                "回合提交被拒绝: 会话={} admission={} 类型={} 原因={err}",
                session.id,
                row.id,
                kind.as_str(),
            );
            let _ = state
                .sessions
                .store()
                .finish_admission(
                    &row.id,
                    AdmissionStatus::Cancelled,
                    "enqueue_failed",
                    Some(&err),
                )
                .await;
            if images_json != "[]" {
                turn_loop::admission::delete_queue_images(&state.paths, &session.id, &row.id);
            }
            Err(err)
        }
    }
}

/// Rebuild the in-memory queue from durable admissions after a restart.
pub(crate) async fn restore_queued_admissions(
    state: Arc<AppState>,
    admissions: Vec<AdmissionRow>,
) -> Result<()> {
    restore_queued_admissions_with(state, admissions, None).await
}

/// `sender` lets tests inject the Telegram transport; production passes `None`
/// and the delivery path uses `BotSender`.
pub(crate) async fn restore_queued_admissions_with(
    state: Arc<AppState>,
    admissions: Vec<AdmissionRow>,
    sender: Option<Arc<dyn outbox::TelegramSender>>,
) -> Result<()> {
    for admission in admissions {
        let session = match state.sessions.resume(&admission.session_id).await {
            Ok(session) => session,
            Err(err) => {
                log::warn!("恢复排队回合失败（会话 {}）: {err:#}", admission.session_id);
                let _ = state
                    .sessions
                    .store()
                    .finish_admission(
                        &admission.id,
                        AdmissionStatus::Failed,
                        "missing_queued_session",
                        Some(&format!("{err:#}")),
                    )
                    .await;
                continue;
            }
        };
        let images = match turn_loop::admission::load_queue_images(
            &state.paths,
            &admission.session_id,
            &admission.images_json,
        ) {
            Ok(images) => images,
            Err(err) => {
                log::warn!("恢复排队图片失败: {err:#}");
                turn_loop::admission::delete_queue_images(
                    &state.paths,
                    &admission.session_id,
                    &admission.id,
                );
                let _ = state
                    .sessions
                    .store()
                    .finish_admission(
                        &admission.id,
                        AdmissionStatus::Failed,
                        "missing_queued_image",
                        Some(&format!("{err:#}")),
                    )
                    .await;
                continue;
            }
        };
        let (events, rx) = turn_events();
        let mut deferred_rx = Some(rx);
        let origin = admission
            .origin
            .as_deref()
            .and_then(ChannelRoute::parse_wire);
        if let Some(ChannelRoute::Telegram { chat_id }) = origin.as_ref()
            && state.config.telegram.enabled()
            && let Some(rx) = deferred_rx.take()
        {
            tokio::spawn(telegram_queue_delivery_owned(
                state.clone(),
                session.clone(),
                *chat_id,
                rx,
                sender.clone(),
            ));
        }
        let session_info = session.info();
        if matches!(origin.as_ref(), Some(ChannelRoute::WebUi { .. }))
            && state.config.webui.enabled()
            && crate::channel::is_webui_conversation(&session_info.channel, &session_info.kind)
            && let Some(rx) = deferred_rx.take()
        {
            let attachments =
                crate::attachments::parse_stored_files(admission.files_json.as_deref());
            let notice = matches!(admission.kind.as_str(), "notice" | "subagent_notice");
            crate::webui::spawn_turn_bridge(
                state.clone(),
                session.clone(),
                admission.text.clone(),
                attachments,
                notice,
                rx,
            );
        }
        let kind = PromptKind::parse(&admission.kind);
        let placement = match kind {
            PromptKind::Notice | PromptKind::SubagentNotice => QueuePlacement::FrontNotice,
            PromptKind::User => QueuePlacement::Back,
        };
        // Restored turns come from a durable queue: a live surface exists only
        // while its channel adapter is enabled.
        let restored_interactive = match origin.as_ref() {
            Some(ChannelRoute::Telegram { .. }) => state.config.telegram.enabled(),
            Some(ChannelRoute::WebUi { .. }) => state.config.webui.enabled(),
            Some(ChannelRoute::Local) | None => false,
        };
        if restored_interactive {
            session.set_clarify_available(true);
        }
        let prompt = QueuedPrompt {
            admission_id: admission.id.clone(),
            turn_id: Uuid::new_v4().to_string(),
            input: TurnInput {
                text: admission.text.clone(),
                images,
                attachments: crate::attachments::parse_stored_files(
                    admission.files_json.as_deref(),
                ),
                background: matches!(kind, PromptKind::Notice | PromptKind::SubagentNotice),
                origin: origin.clone(),
                origin_message_id: None,
                clarify: restored_interactive,
            },
            kind,
            created_at: admission.created_at.clone(),
            cancel: CancellationToken::new(),
            events,
            from_steer: false,
        };
        match session.begin_or_enqueue(prompt, placement, state.config.max_queued_prompts) {
            Ok(StartOutcome::Started(prompt)) => {
                spawn_run_queue(state.clone(), session.clone(), *prompt);
            }
            Ok(StartOutcome::Queued) => {}
            Err(err) => {
                if admission.images_json != "[]" {
                    turn_loop::admission::delete_queue_images(
                        &state.paths,
                        &admission.session_id,
                        &admission.id,
                    );
                }
                let _ = state
                    .sessions
                    .store()
                    .finish_admission(
                        &admission.id,
                        AdmissionStatus::Cancelled,
                        "enqueue_failed",
                        Some(&err),
                    )
                    .await;
            }
        }
    }
    Ok(())
}

pub(crate) fn start_next_queued(state: &Arc<AppState>, session: &Arc<Session>) {
    if session.is_queue_paused() {
        return;
    }
    if let Some(next) = session.take_next_if_idle() {
        spawn_run_queue(state.clone(), session.clone(), next);
    }
}
