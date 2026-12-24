use super::*;
use crate::channel::ChannelRoute;
use crate::daemon::queue::SubmitOutcome;

pub(crate) async fn notice_consumer(
    state: Arc<AppState>,
    mut rx: mpsc::UnboundedReceiver<SessionNotice>,
) {
    while let Some(notice) = rx.recv().await {
        let session = match state.sessions.get(&notice.session_id).await {
            Ok(session) => session,
            Err(err) => {
                // The parent is gone: the result can never be delivered, so
                // mark it so recovery does not re-send it forever.
                if let Some(id) = notice.delivery_id.as_deref()
                    && let Err(err) = state.sessions.store().mark_subagent_run_delivered(id).await
                {
                    log::warn!("子代理父会话不存在，标记结果已丢弃失败 {id}: {err:#}");
                }
                log::warn!("后台通知找不到会话 {}: {err:#}", notice.session_id);
                continue;
            }
        };
        // Deletion is in progress (children are already being cancelled): hold
        // the notice instead of starting a notice turn that would make the
        // delete fail as busy. If deletion aborts, the waiter delivers it; if
        // it commits, the session and its runs disappear with it.
        if session.is_deleting() {
            session.push_notice(notice);
            defer_notices_while_deleting(state.clone(), session);
            continue;
        }
        session.push_notice(notice);
        if let Err(err) = start_notice_turn(state.clone(), session.clone()).await {
            log::warn!("启动后台通知回合失败: {err}");
            if session.is_deleting() {
                defer_notices_while_deleting(state.clone(), session);
            }
        }
    }
}

async fn mark_delivery_ids(state: &AppState, delivery_ids: &[String]) {
    for id in delivery_ids {
        if let Err(err) = state.sessions.store().mark_subagent_run_delivered(id).await {
            log::warn!("标记子代理结果已投递失败 {id}: {err:#}");
        }
    }
}

/// Wait out a delete transition for a session that still has a notice held in
/// memory. A committed delete removes the cache entry (the queued notice dies
/// with the session); a failed delete clears the flag and lets the notice run.
fn defer_notices_while_deleting(state: Arc<AppState>, session: Arc<Session>) {
    tokio::spawn(async move {
        loop {
            let still_cached = state
                .sessions
                .peek_cached(&session.id)
                .is_some_and(|cached| Arc::ptr_eq(&cached, &session));
            if !still_cached {
                return;
            }
            if !session.is_deleting() {
                deliver_pending_notices(state, session).await;
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    });
}

/// Deliver whatever notices the session is holding. The ledger is marked later
/// by the path that actually lands the notice: turn completion for a normal
/// notice turn, or the steer-insert transaction for a mid-turn steer.
pub(crate) async fn deliver_pending_notices(state: Arc<AppState>, session: Arc<Session>) {
    if session.is_deleting() {
        if session.pending_notice_count() > 0 {
            defer_notices_while_deleting(state, session);
        }
        return;
    }
    if let Err(err) = start_notice_turn(state.clone(), session.clone()).await {
        log::warn!("启动后台通知回合失败: {err}");
        if session.is_deleting() {
            defer_notices_while_deleting(state, session);
        }
    }
}

/// Start one notice turn for the session's pending notices. Returns the run
/// ids the notice carries; the delivery ledger is marked when the notice
/// actually lands (turn completion or steer insertion), never at admission time.
pub(crate) async fn start_notice_turn(
    state: Arc<AppState>,
    session: Arc<Session>,
) -> Result<Vec<String>, String> {
    if session.is_deleting() {
        return Err("会话正在删除".to_string());
    }
    if session.is_deleted() {
        return Err("会话已删除".to_string());
    }
    let notices = session.take_notices();
    if notices.is_empty() {
        return Ok(Vec::new());
    }
    let mut delivery_ids = notices
        .iter()
        .filter_map(|notice| notice.delivery_id.clone())
        .collect::<Vec<_>>();
    delivery_ids.sort();
    delivery_ids.dedup();
    let origin = notices.iter().find_map(|notice| notice.origin.clone());
    let text = format_notice_batch(&notices);
    // Only a subagent result notice is mirrored to the notice stream; a
    // background process or cron notice stays a history row.
    let kind = if delivery_ids.is_empty() {
        PromptKind::Notice
    } else {
        PromptKind::SubagentNotice
    };
    let input = TurnInput {
        text: text.clone(),
        images: Vec::new(),
        attachments: Vec::new(),
        background: true,
        origin: origin.clone(),
        origin_message_id: None,
        // A notice turn has no viewer that could answer (see PromptKind::Notice).
        clarify: false,
    };
    // A paused session has an unresolved turn: queue the notice durably and
    // skip the steer attempt, because no live frontend is waiting for it.
    let paused = session.is_queue_paused();
    let (outcome, rx) = match submit_notice_attempt(
        state.clone(),
        session.clone(),
        &input,
        kind,
        &delivery_ids,
        !paused,
    )
    .await
    {
        Ok(value) => value,
        Err(err) => {
            for notice in notices {
                session.push_notice(notice);
            }
            return Err(err);
        }
    };
    if outcome.status == "completed" {
        // An idempotent hit on an already completed notice turn (or an older
        // row completed before the atomic finalize mark) still closes the
        // ledger, but never starts another turn. Queued/started admissions are
        // marked only when they actually complete or insert their steer row.
        mark_delivery_ids(&state, &delivery_ids).await;
    }
    if outcome.steered {
        log::info!(
            "后台通知作为插话进入运行回合: 会话={} 类型={} 通知数={}",
            session.id,
            kind.as_str(),
            notices.len(),
        );
        return Ok(delivery_ids);
    }
    if !outcome.created {
        // The admission already exists in a live or finished state. Its
        // original submitter (or startup restore) owns the event stream;
        // opening another consumer here would only observe a closed receiver.
        log::info!(
            "后台通知命中已存在的回合: 会话={} admission={} 状态={}",
            session.id,
            outcome.admission_id,
            outcome.status,
        );
        return Ok(delivery_ids);
    }
    // Start the wire consumer only after the admission is durable; otherwise a
    // cancelled or failed enqueue still sends the fallback to the user.
    let info = session.info();
    if matches!(origin.as_ref(), Some(ChannelRoute::WebUi { .. }))
        && state.config.webui.enabled()
        && crate::channel::is_webui_conversation(&info.channel, &info.kind)
    {
        crate::webui::spawn_turn_bridge(state.clone(), session.clone(), text, Vec::new(), true, rx);
    } else {
        tokio::spawn(deliver_notice_events(
            state.clone(),
            session,
            origin,
            text,
            rx,
        ));
    }
    Ok(delivery_ids)
}

fn notice_submission_id(delivery_ids: &[String], attempt: u32) -> Option<String> {
    if delivery_ids.is_empty() {
        return None;
    }
    let base = format!("subagent-delivery:{}", delivery_ids.join(","));
    (attempt > 1)
        .then(|| format!("{base}:try-{attempt}"))
        .or(Some(base))
}

/// Submit a notice batch, skipping durable admissions that already ended in a
/// failed terminal state. A cancelled/failed/interrupted/unknown admission
/// never delivered anything, so retrying with a fresh submission id must not
/// count as an idempotent hit. Each pass either returns on a live/finished
/// admission or reaches an unused attempt that creates a fresh row (which
/// either succeeds or fails immediately), so walking existing rows always
/// terminates without a fixed retry cap poisoning the batch.
async fn submit_notice_attempt(
    state: Arc<AppState>,
    session: Arc<Session>,
    input: &TurnInput,
    kind: PromptKind,
    delivery_ids: &[String],
    steer: bool,
) -> Result<(SubmitOutcome, tokio::sync::broadcast::Receiver<TurnEvent>), String> {
    let mut attempt = 1u32;
    loop {
        let (events, rx) = turn_events();
        let submission_id = notice_submission_id(delivery_ids, attempt);
        let submitted = if steer {
            submit_turn_with_delivery(
                state.clone(),
                session.clone(),
                input.clone(),
                CancellationToken::new(),
                events,
                kind,
                QueuePlacement::FrontNotice,
                submission_id,
                DeliveryMode::Steer,
            )
            .await
        } else {
            submit_turn(
                state.clone(),
                session.clone(),
                input.clone(),
                CancellationToken::new(),
                events,
                kind,
                QueuePlacement::FrontNotice,
                submission_id,
            )
            .await
        };
        match submitted {
            Ok(outcome) => {
                if matches!(
                    outcome.status.as_str(),
                    "queued" | "started" | "completed" | "steered"
                ) {
                    return Ok((outcome, rx));
                }
                log::warn!(
                    "后台通知命中失败终态，换提交号重试: 会话={} 尝试={attempt} 状态={}",
                    session.id,
                    outcome.status,
                );
                attempt = attempt.saturating_add(1);
            }
            Err(err) => return Err(err),
        }
    }
}

pub(crate) fn format_notice_batch(notices: &[SessionNotice]) -> String {
    let bodies = notices
        .iter()
        .map(|notice| notice.text.as_str())
        .collect::<Vec<_>>();
    if bodies.len() == 1 {
        return bodies[0].to_string();
    }
    format!(
        "[后台任务结果：共 {} 项。逐项核对状态/错误信息与进度，保留关键输出并跟进未完成或失败项。]\n\n{}",
        bodies.len(),
        bodies.join("\n\n")
    )
}

/// A restored queued turn has no live wire consumer. Deliver its final answer
/// through the Telegram outbox exactly once; a lagged delta is fine because the
/// final text is buffered from the same stream the outbox receives.
pub(crate) async fn telegram_queue_delivery(
    state: Arc<AppState>,
    session: Arc<Session>,
    chat_id: i64,
    rx: tokio::sync::broadcast::Receiver<TurnEvent>,
) {
    let client = match state.telegram_client() {
        Ok(client) => client.clone(),
        Err(err) => {
            log::warn!("Telegram 队列投递不可用: {err:#}");
            return;
        }
    };
    let sender = outbox::BotSender {
        client,
        config: state.config.telegram.clone(),
    };
    telegram_queue_delivery_with(state, session, chat_id, rx, &sender).await
}

pub(crate) async fn telegram_queue_delivery_owned(
    state: Arc<AppState>,
    session: Arc<Session>,
    chat_id: i64,
    rx: tokio::sync::broadcast::Receiver<TurnEvent>,
    sender: Option<Arc<dyn outbox::TelegramSender>>,
) {
    match sender {
        Some(sender) => telegram_queue_delivery_with(state, session, chat_id, rx, &*sender).await,
        None => telegram_queue_delivery(state, session, chat_id, rx).await,
    }
}

pub(crate) async fn telegram_queue_delivery_with(
    state: Arc<AppState>,
    session: Arc<Session>,
    chat_id: i64,
    mut rx: tokio::sync::broadcast::Receiver<TurnEvent>,
    sender: &dyn outbox::TelegramSender,
) {
    let base_seq = session
        .messages_snapshot()
        .iter()
        .map(|message| message.seq)
        .max()
        .unwrap_or(0);
    let mut text = String::new();
    let mut lagged = false;
    loop {
        let event = match rx.recv().await {
            Ok(event) => event,
            Err(RecvError::Lagged(missed)) => {
                log::warn!("Telegram 队列投递落后，丢弃 {missed} 条增量；完成时回读完整消息");
                lagged = true;
                text.clear();
                continue;
            }
            Err(RecvError::Closed) => return,
        };
        match event {
            TurnEvent::Text { text: delta, .. } => text.push_str(&delta),
            TurnEvent::Completed { message_id, .. } => {
                if lagged {
                    match crate::telegram::recover_assistant_text(&session, &message_id, base_seq) {
                        Some(full) => text = full,
                        None => log::warn!("Telegram 队列投递落后，无法从消息表恢复完整回复"),
                    }
                }
                let answer = if text.trim().is_empty() {
                    "完成".to_string()
                } else {
                    text.trim().to_string()
                };
                if let Err(err) =
                    outbox::enqueue_and_send_with(&state, chat_id, &answer, None, sender).await
                {
                    log::warn!("Telegram 队列最终答案投递失败: {err:#}");
                }
                return;
            }
            TurnEvent::Interrupted { reason, .. } => {
                if lagged {
                    match crate::telegram::recover_assistant_text(&session, "", base_seq) {
                        Some(full) => {
                            text = crate::telegram::strip_partial_marker(&full);
                        }
                        None => text.clear(),
                    }
                }
                let answer = if text.trim().is_empty() {
                    format!("[已中断: {reason}]")
                } else {
                    format!("{}\n\n[已中断: {reason}]", text.trim())
                };
                if let Err(err) =
                    outbox::enqueue_and_send_with(&state, chat_id, &answer, None, sender).await
                {
                    log::warn!("Telegram 队列中断状态投递失败: {err:#}");
                }
                return;
            }
            TurnEvent::Failed { error, .. } => {
                if lagged {
                    match crate::telegram::recover_assistant_text(&session, "", base_seq) {
                        Some(full) => {
                            text = crate::telegram::strip_partial_marker(&full);
                        }
                        None => text.clear(),
                    }
                }
                let answer = if text.trim().is_empty() {
                    format!("失败: {error}")
                } else {
                    format!("{}\n\n失败: {error}", text.trim())
                };
                if let Err(err) =
                    outbox::enqueue_and_send_with(&state, chat_id, &answer, None, sender).await
                {
                    log::warn!("Telegram 队列失败状态投递失败: {err:#}");
                }
                return;
            }
            _ => {}
        }
    }
}

pub(crate) async fn deliver_notice_events(
    state: Arc<AppState>,
    session: Arc<Session>,
    origin: Option<ChannelRoute>,
    fallback: String,
    mut rx: tokio::sync::broadcast::Receiver<TurnEvent>,
) {
    let Some(chat_id) = origin.as_ref().and_then(ChannelRoute::telegram_chat_id) else {
        while let Ok(_) | Err(RecvError::Lagged(_)) = rx.recv().await {}
        log::info!("后台进程通知（无 Telegram 投递）: {fallback}");
        return;
    };
    let base_seq = session
        .messages_snapshot()
        .iter()
        .map(|message| message.seq)
        .max()
        .unwrap_or(0);

    let mut text = String::new();
    let mut lagged = false;
    loop {
        let event = match rx.recv().await {
            Ok(event) => event,
            Err(RecvError::Lagged(missed)) => {
                log::warn!("通知事件流落后，丢弃 {missed} 条增量；完成时回读完整消息");
                lagged = true;
                text.clear();
                continue;
            }
            Err(RecvError::Closed) => break,
        };
        match event {
            TurnEvent::Text { text: delta, .. } => text.push_str(&delta),
            TurnEvent::Completed { message_id, .. } => {
                if lagged {
                    match crate::telegram::recover_assistant_text(&session, &message_id, base_seq) {
                        Some(full) => text = full,
                        None => {
                            log::warn!("通知事件流落后，无法从消息表恢复完整回复");
                            text.clear();
                        }
                    }
                }
                let answer = if text.trim().is_empty() {
                    fallback.as_str()
                } else {
                    text.trim()
                };
                deliver_notice(&state, chat_id, answer).await;
                return;
            }
            TurnEvent::Failed { error, .. } => {
                let message = format!("{fallback}\n\n[后台通知回合失败] {error}");
                deliver_notice(&state, chat_id, &message).await;
                return;
            }
            TurnEvent::Interrupted { .. } => {
                let message = format!("{fallback}\n\n[后台通知回合被中断]");
                deliver_notice(&state, chat_id, &message).await;
                return;
            }
            _ => {}
        }
    }
    deliver_notice(&state, chat_id, &fallback).await;
}

/// Notices use the same ledger as final replies; a DB failure still tries one
/// direct send so a broken outbox cannot swallow the notification.
pub(crate) async fn deliver_notice(state: &AppState, chat_id: i64, text: &str) {
    if let Err(err) = crate::telegram::outbox::enqueue_and_send(state, chat_id, text, None).await {
        log::warn!("后台通知入队失败，直接发送: {err:#}");
        if let Err(err) = match state.telegram_client() {
            Ok(client) => {
                crate::telegram::send_text_with_id(
                    client,
                    &state.config.telegram,
                    chat_id,
                    text,
                    None,
                )
                .await
            }
            Err(err) => Err(err),
        } {
            log::warn!("发送后台进程通知失败: {err:#}");
        }
    }
}

/// Review summaries are display-only: they use the outbox directly instead of
/// becoming a notice turn (which would spend another model call). Only a
/// Telegram origin has a display channel; other origins go to the log.
pub(crate) async fn deliver_review_summary(
    state: &AppState,
    origin: Option<&ChannelRoute>,
    text: &str,
) {
    if let Some(chat_id) = origin.and_then(ChannelRoute::telegram_chat_id) {
        deliver_notice(state, chat_id, text).await;
    } else {
        log::info!("自审摘要（无投递通道）: {text}");
    }
}
