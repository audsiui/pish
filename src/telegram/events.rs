use std::sync::Arc;
use std::time::Duration;

use teloxide::prelude::*;
use teloxide::types::{ChatAction, ChatId, MessageId};

use crate::daemon::AppState;
use crate::session::{PendingClarifyInfo, Session};
use crate::turn::TurnEvent;

use super::progress::{EDIT_INTERVAL, Finish, ProgressBubble, plan_lines};
use super::reactions::{set_reaction, terminal_reaction};
use super::sending::send_text_with_id;

/// How far one final-reply segment got in this call.
///
/// Ordered from best (`Sent`) to worst (`Lost`); callers use `max` to keep the
/// worst outcome across a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum DeliveryOutcome {
    /// The text reached the chat now.
    Sent,
    /// The text is in the outbox; the worker may still deliver it.
    Queued,
    /// Neither the ledger nor a direct send accepted the text.
    Lost,
}

/// Buffers streamed prose and cuts it into one message per iteration, so a
/// multi-iteration turn does not arrive as one merged blob.
#[derive(Debug, Default)]
pub(crate) struct ReplySegments {
    text: String,
    sent: std::collections::HashSet<String>,
    sent_raw: Vec<String>,
    lagged: bool,
}

impl ReplySegments {
    /// Record that at least one streamed delta was dropped. Anything buffered
    /// now may have a hole in it, so discard it and wait for the persisted row.
    pub(crate) fn set_lagged(&mut self) {
        self.lagged = true;
        self.text.clear();
    }

    pub(crate) fn clear_text(&mut self) {
        self.text.clear();
    }

    pub(crate) fn lagged(&self) -> bool {
        self.lagged
    }

    /// Replace the partial buffer with the authoritative persisted text,
    /// dropping any prefix already delivered at a step boundary.
    pub(crate) fn replace_text(&mut self, text: String) {
        let mut remainder = text.as_str();
        for sent in &self.sent_raw {
            let candidate = remainder.trim_start();
            if let Some(rest) = candidate.strip_prefix(sent.as_str()) {
                remainder = rest;
            }
        }
        self.text = remainder.trim_start().to_string();
        self.lagged = false;
    }
    /// Fold one event, returning the text to deliver now, if any.
    pub(crate) fn apply(&mut self, event: &TurnEvent) -> Option<String> {
        match event {
            TurnEvent::Text { text, .. } => {
                self.text.push_str(text);
                None
            }
            // A new iteration means the prose buffered so far is complete.
            TurnEvent::Step { .. } => self.take_unless_lagged(),
            // A correction or background notice was inserted: close the segment.
            TurnEvent::Steered { .. } => self.take_unless_lagged(),
            // A tool call follows completed prose: same boundary, same rule.
            TurnEvent::ToolStarted { .. } => self.take_unless_lagged(),
            TurnEvent::Completed { .. } => self.on_completed(),
            _ => None,
        }
    }

    /// `None` when nothing is left and a segment already reached the chat;
    /// `Some("")` keeps the old "完成" placeholder for a turn that never
    /// produced prose.
    fn on_completed(&mut self) -> Option<String> {
        match self.take() {
            Some(text) => Some(text),
            None if !self.sent.is_empty() => None,
            None => Some(String::new()),
        }
    }

    /// Boundary take: a lagged buffer is known-corrupt and must be dropped
    /// instead of sent; only the terminal Completed path recovers it.
    pub(crate) fn take_unless_lagged(&mut self) -> Option<String> {
        if self.lagged {
            self.text.clear();
            None
        } else {
            self.take()
        }
    }

    /// Take the buffered prose as one message, unless it is blank or an
    /// identical segment already went out.
    fn take(&mut self) -> Option<String> {
        let buffered = std::mem::take(&mut self.text);
        let trimmed = buffered.trim();
        if trimmed.is_empty() {
            return None;
        }
        let text = trimmed.to_string();
        if !self.sent.insert(normalize_segment(&text)) {
            return None;
        }
        self.sent_raw.push(text.clone());
        Some(text)
    }
}

/// Collapse whitespace so two deliveries of the same prose compare equal
/// regardless of how the stream split it.
pub(crate) fn normalize_segment(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Strip the suffix `persist_partial` appends to an interrupted/failed row.
pub(crate) fn strip_partial_marker(text: &str) -> String {
    for suffix in ["\n\n[failed]", "\n\n[interrupted]"] {
        if let Some(stripped) = text.strip_suffix(suffix) {
            return stripped.to_string();
        }
    }
    text.to_string()
}

/// Recover a persisted assistant reply after dropped deltas. Prefer the exact
/// completed message id; fall back to the newest assistant row created after
/// `base_seq` (partial failure/interruption rows, or an empty completed id).
pub(crate) fn recover_assistant_text(
    session: &Session,
    message_id: &str,
    base_seq: i64,
) -> Option<String> {
    let messages = session.messages_snapshot();
    if !message_id.is_empty()
        && let Some(message) = messages
            .iter()
            .find(|message| message.id == message_id && message.role == "assistant")
    {
        return Some(message.content.clone());
    }
    messages
        .iter()
        .rev()
        .find(|message| message.role == "assistant" && message.seq > base_seq)
        .map(|message| message.content.clone())
}

/// One-line account of a context-compaction event. The boolean marks a warning
/// (blocked, timeout, failure) that must not repeat every round.
pub(crate) fn compaction_notice(
    status: &str,
    before_tokens: u64,
    after_tokens: u64,
    error: Option<&str>,
) -> Option<(String, bool)> {
    match status {
        "completed" => Some((
            format!(
                "已压缩上下文 {} → {} tokens，继续处理",
                crate::report::thousands(before_tokens),
                crate::report::thousands(after_tokens)
            ),
            false,
        )),
        "timeout" => Some(("上下文压缩超时，继续处理".to_string(), true)),
        "failed" => Some((
            format!("上下文压缩失败：{}；继续处理", error.unwrap_or("未知错误")),
            true,
        )),
        "floor" => Some((
            "系统提示与工具定义本身已超过阈值，压缩无法解决".to_string(),
            true,
        )),
        "blocked" | "limit" | "cooldown" | "noop" => Some((
            "上下文接近上限，但当前无法继续压缩；可用 /new 开新会话".to_string(),
            true,
        )),
        _ => None,
    }
}

pub(crate) async fn telegram_events(
    state: Arc<AppState>,
    bot: Bot,
    chat_id: ChatId,
    trigger: MessageId,
    session: Arc<Session>,
    mut rx: tokio::sync::broadcast::Receiver<TurnEvent>,
) {
    let mut segments = ReplySegments::default();
    let mut started = false;
    // Messages appended after this sequence belong to this turn and can be
    // used to recover an interrupted/failed reply after a lagged event stream.
    let turn_base_seq = session
        .messages_snapshot()
        .iter()
        .map(|message| message.seq)
        .max()
        .unwrap_or(0);
    // Cards still on screen, keyed by question id: (message, question text).
    let mut clarify_cards: std::collections::HashMap<String, (MessageId, String)> =
        std::collections::HashMap::new();
    // One warning per turn: the compression gate reports every round, the chat
    // needs the blocked/timeout text once.
    let mut compaction_issue_notified = false;
    let mut typing = tokio::time::interval(Duration::from_secs(4));
    typing.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // One temporary status message per turn, edited on its own slower clock.
    let mut progress: Option<ProgressBubble> = None;
    // The worst outcome of any prose segment delivered this turn. It survives
    // the segments themselves so a later empty completion cannot hide an
    // earlier queued or lost part.
    let mut delivery = DeliveryOutcome::Sent;
    let mut progress_tick = tokio::time::interval(EDIT_INTERVAL);
    progress_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = progress_tick.tick(), if progress.is_some() => {
                if let Some(p) = progress.as_mut() {
                    p.tick(&bot).await;
                }
            }
            _ = typing.tick(), if started => {
                if let Err(err) = bot.send_chat_action(chat_id, ChatAction::Typing).await {
                    log::debug!("Telegram typing 发送失败: {err}");
                }
            }
            event = rx.recv() => {
                let event = match event {
                    Ok(event) => event,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                        log::warn!(
                            "telegram 事件流落后，丢失 {missed} 条增量；完成时回读完整消息"
                        );
                        segments.set_lagged();
                        continue;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        // No terminal event arrived: remove the transient status
                        // rather than leave it claiming work that has stopped.
                        if let Some(p) = progress.take() {
                            p.suspend(&bot).await;
                        }
                        break;
                    }
                };
                // The acknowledgement follows the turn's terminal state, whichever
                // branch below does the delivering.
                if let Some(reaction) = terminal_reaction(&event)
                    && state.config.telegram.reactions
                {
                    let reaction_bot = bot.clone();
                    tokio::spawn(async move {
                        set_reaction(&reaction_bot, chat_id, trigger, reaction).await;
                    });
                }
                // The status line follows every event, including the ones the
                // match below only forwards to the prose buffer.
                if let Some(p) = progress.as_mut() {
                    p.observe(&event);
                }
                match event {
                    TurnEvent::Started { .. } => {
                        started = true;
                        if let Err(err) = bot.send_chat_action(chat_id, ChatAction::Typing).await {
                            log::debug!("Telegram typing 发送失败: {err}");
                        }
                        typing.reset();
                        progress =
                            Some(start_progress(&state, &bot, chat_id, trigger, &session).await);
                    }
                    TurnEvent::Interrupted { reason, .. } => {
                        if segments.lagged() {
                            match recover_assistant_text(&session, "", turn_base_seq) {
                                Some(text) => {
                                    segments.replace_text(strip_partial_marker(&text))
                                }
                                None => segments.clear_text(),
                            }
                        }
                        if let Some(text) = segments.take() {
                            deliver_text(&state, chat_id, &text, trigger).await;
                        }
                        deliver_text(&state, chat_id, &format!("已中断（{reason}）"), trigger).await;
                        // The reason reaches the user first; the bubble then
                        // settles on why the turn stopped.
                        if let Some(p) = progress.take() {
                            p.finish(&bot, Finish::Interrupted).await;
                        }
                        break;
                    }
                    TurnEvent::Failed { error, .. } => {
                        if segments.lagged() {
                            match recover_assistant_text(&session, "", turn_base_seq) {
                                Some(text) => {
                                    segments.replace_text(strip_partial_marker(&text))
                                }
                                None => segments.clear_text(),
                            }
                        }
                        if let Some(text) = segments.take() {
                            deliver_text(&state, chat_id, &text, trigger).await;
                        }
                        deliver_text(&state, chat_id, &format!("失败: {error}"), trigger).await;
                        if let Some(p) = progress.take() {
                            p.finish(&bot, Finish::Failed).await;
                        }
                        break;
                    }
                    TurnEvent::ClarifyRequested {
                        session_id,
                        clarify_id,
                        question,
                        choices,
                        multi_select,
                        index,
                        total,
                        ..
                    } => {
                        // A question replaces the status: the bubble goes away
                        // so nothing claims the turn is still working.
                        if let Some(p) = progress.take() {
                            p.suspend(&bot).await;
                        }
                        if let Some(text) = segments.take() {
                            delivery =
                                delivery.max(deliver_text(&state, chat_id, &text, trigger).await);
                        }
                        // The bot is waiting on a person, not generating.
                        started = false;
                        let pending = PendingClarifyInfo {
                            id: clarify_id.clone(),
                            question: question.clone(),
                            choices,
                            multi_select,
                            index,
                            total,
                            chat_id: Some(chat_id.0),
                            selected: Vec::new(),
                            awaiting_text: false,
                            card_message_id: None,
                        };
                        match crate::telegram::interaction::send_clarify_card(
                            &bot,
                            chat_id,
                            &session_id,
                            &pending,
                            Some(trigger),
                        )
                        .await
                        {
                            Ok(message_id) => {
                                session.set_clarify_card(&clarify_id, message_id.0);
                                clarify_cards.insert(clarify_id, (message_id, question));
                            }
                            Err(err) => {
                                // No buttons is survivable; an invisible
                                // question is not. Re-ask as plain text so the
                                // numbered reply path still works.
                                log::warn!("Telegram clarify 卡片发送失败: {err:#}");
                                let fallback =
                                    crate::telegram::interaction::clarify_card_text(&pending);
                                match crate::telegram::interaction::send_plain_clarify_card(
                                    &bot,
                                    chat_id,
                                    &fallback,
                                    Some(trigger),
                                )
                                .await
                                {
                                    Ok(message_id) => {
                                        session.set_clarify_card(&clarify_id, message_id.0);
                                        clarify_cards
                                            .insert(clarify_id, (message_id, question));
                                    }
                                    Err(err) => {
                                        log::warn!("Telegram clarify 纯文本回退失败: {err:#}")
                                    }
                                }
                            }
                        }
                    }
                    TurnEvent::ClarifySettled {
                        clarify_id,
                        reason,
                        detail,
                    } => {
                        if let Some((message_id, question)) = clarify_cards.remove(&clarify_id) {
                            crate::telegram::interaction::settle_clarify_card(
                                &bot,
                                chat_id,
                                message_id,
                                &question,
                                &reason,
                                detail.as_deref(),
                            )
                            .await;
                        }
                        started = true;
                        typing.reset();
                        // The turn resumes after an answer, skip or timeout.
                        // A cancellation is followed by an interruption, so it
                        // must not leave a fresh "thinking" message behind.
                        if progress.is_none() && reason != "cancelled" {
                            progress = Some(
                                start_progress(&state, &bot, chat_id, trigger, &session).await,
                            );
                        }
                    }
                    TurnEvent::MemoryRecalled { entries, .. } if !entries.is_empty() => {
                        let message = format!(
                            "自动召回记忆\n\n{}",
                            crate::memory_bank::format_recall_entries(&entries)
                        );
                        // Display-only notice: its delivery must not decide the
                        // final reply's DeliveryOutcome.
                        let _ = deliver_text(&state, chat_id, &message, trigger).await;
                    }
                    TurnEvent::Retrying { .. } => {
                        let _ = bot.send_chat_action(chat_id, ChatAction::Typing).await;
                    }
                    TurnEvent::Compaction {
                        status,
                        before_tokens,
                        after_tokens,
                        error,
                        ..
                    } => {
                        let _ = bot.send_chat_action(chat_id, ChatAction::Typing).await;
                        if let Some((message, is_issue)) = compaction_notice(
                            &status,
                            before_tokens,
                            after_tokens,
                            error.as_deref(),
                        ) && (!is_issue || !compaction_issue_notified)
                        {
                            // Flush the prose that preceded the notice so the
                            // chat keeps chronological order.
                            if let Some(text) = segments.take_unless_lagged() {
                                delivery = delivery
                                    .max(deliver_text(&state, chat_id, &text, trigger).await);
                            }
                            deliver_text(&state, chat_id, &message, trigger).await;
                            if is_issue {
                                compaction_issue_notified = true;
                            }
                        }
                    }
                    // The list this call just rewrote is exactly what the
                    // status message should show; one small read here beats
                    // carrying the rows on every event. No `break`: the turn
                    // continues, and the prose buffer ignores this event.
                    TurnEvent::ToolCompleted { name, .. } if name == "todo_list" => {
                        if let Some(plan) = load_plan(&state, &session).await
                            && let Some(bubble) = progress.as_mut()
                        {
                            bubble.set_plan(plan);
                        }
                    }
                    settled => {
                        let completed = matches!(settled, TurnEvent::Completed { .. });
                        if let TurnEvent::Completed { message_id, .. } = &settled
                            && segments.lagged()
                        {
                            match recover_assistant_text(&session, message_id, turn_base_seq) {
                                Some(text) => segments.replace_text(text),
                                None => {
                                    log::warn!("telegram 事件流落后，无法从消息表恢复完整回复");
                                }
                            }
                        }
                        let outcome = match segments.apply(&settled) {
                            Some(text) => deliver_text(&state, chat_id, &text, trigger).await,
                            None => DeliveryOutcome::Sent,
                        };
                        delivery = delivery.max(outcome);
                        if completed {
                            // The bubble retires only after the whole turn's
                            // prose is confirmed, queued, or lost.
                            if let Some(p) = progress.take() {
                                let finish = match delivery {
                                    DeliveryOutcome::Sent => Finish::Delivered,
                                    DeliveryOutcome::Queued => Finish::Queued,
                                    DeliveryOutcome::Lost => Finish::DeliveryLost,
                                };
                                p.finish(&bot, finish).await;
                            }
                            break;
                        }
                    }
                }
            }
        }
    }
}

/// The task list to show in the status message. `None` is a read failure and
/// leaves the previous plan in place; an empty list is a real answer and
/// clears it.
async fn load_plan(state: &AppState, session: &Session) -> Option<Vec<String>> {
    match state.sessions.store().list_todos(&session.id).await {
        Ok(rows) => Some(plan_lines(&rows)),
        Err(err) => {
            log::warn!("读取 todo 清单用于进度显示失败: {err:#}");
            None
        }
    }
}

/// Create the turn's status message with the session's current plan already
/// attached, then send it. A read failure still sends the plain status.
async fn start_progress(
    state: &AppState,
    bot: &Bot,
    chat_id: ChatId,
    trigger: MessageId,
    session: &Session,
) -> ProgressBubble {
    let mut bubble = ProgressBubble::new(chat_id, trigger);
    if let Some(plan) = load_plan(state, session).await {
        bubble.set_plan(plan);
    }
    bubble.start(bot).await;
    bubble
}

/// `/compact` returns before the work finishes; report only its terminal event.
pub(crate) async fn telegram_compaction_events(
    state: Arc<AppState>,
    chat_id: ChatId,
    reply_to: MessageId,
    mut rx: tokio::sync::broadcast::Receiver<TurnEvent>,
) {
    loop {
        let event = match rx.recv().await {
            Ok(event) => event,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                log::warn!("压缩事件流落后，丢弃 {missed} 条增量");
                continue;
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
        };
        let TurnEvent::Compaction {
            status,
            before_tokens,
            after_tokens,
            error,
            ..
        } = event
        else {
            continue;
        };
        let message = match status.as_str() {
            "completed" => format!(
                "压缩完成：{} → {} tokens",
                crate::report::thousands(before_tokens),
                crate::report::thousands(after_tokens)
            ),
            "failed" => format!("压缩失败: {}", error.as_deref().unwrap_or("未知错误")),
            "cancelled" => "压缩已取消".to_string(),
            "timeout" => "压缩超时".to_string(),
            "noop" => "没有可压缩的内容".to_string(),
            "limit" => "已达到压缩次数上限，本次未压缩".to_string(),
            "floor" => "系统提示与工具定义本身已超过阈值，压缩无法解决".to_string(),
            "cooldown" => "压缩冷却中，请稍后再试".to_string(),
            _ => continue,
        };
        if let Err(err) =
            crate::telegram::outbox::enqueue_and_send(&state, chat_id.0, &message, Some(reply_to))
                .await
        {
            log::warn!("发送压缩状态失败: {err:#}");
        }
        return;
    }
}

pub(crate) fn interrupt_message(
    outcome: &crate::session::InterruptOutcome,
    killed: usize,
    subagents: usize,
) -> String {
    let mut text = match outcome {
        crate::session::InterruptOutcome::Interrupted { turn_id } => {
            format!("已中断回合 {turn_id}")
        }
        crate::session::InterruptOutcome::Stale { current_turn_id } => {
            format!("该回合已结束（当前是 {current_turn_id}）")
        }
        crate::session::InterruptOutcome::NotRunning => "没有正在运行的回合".to_string(),
        crate::session::InterruptOutcome::ReviewCancelled { review_id } => {
            format!("已取消后台自审 {review_id}")
        }
        crate::session::InterruptOutcome::Starting => "回合正在启动，请稍后再试".to_string(),
    };
    if killed > 0 {
        text.push_str(&format!("\n已停止 {killed} 个后台进程"));
    }
    if subagents > 0 {
        text.push_str(&format!("\n已停止 {subagents} 个后台子代理"));
    }
    text
}

/// Deliver through the outbox so a crash between generation and send cannot
/// lose the answer; fall back to one direct send when the ledger is unusable.
///
/// Returns how far the text got. `Queued` is in the outbox for the worker;
/// `Lost` means neither the ledger nor the direct fallback accepted it and
/// there is no retry to wait for.
pub(crate) async fn deliver_text(
    state: &AppState,
    chat_id: ChatId,
    text: &str,
    reply_to: MessageId,
) -> DeliveryOutcome {
    let final_text = if text.trim().is_empty() {
        "完成"
    } else {
        text.trim()
    };
    match crate::telegram::outbox::enqueue_and_send(state, chat_id.0, final_text, Some(reply_to))
        .await
    {
        Ok(true) => DeliveryOutcome::Sent,
        Ok(false) => DeliveryOutcome::Queued,
        Err(err) => {
            log::warn!("Telegram outbox 入队失败，使用直接发送回退: {err:#}");
            match state.telegram_client() {
                Ok(client) => {
                    match send_text_with_id(
                        client,
                        &state.config.telegram,
                        chat_id.0,
                        final_text,
                        Some(reply_to),
                    )
                    .await
                    {
                        Ok(Some(_)) => DeliveryOutcome::Sent,
                        Ok(None) => DeliveryOutcome::Lost,
                        Err(err) => {
                            log::warn!("Telegram 直接发送回退失败: {err:#}");
                            DeliveryOutcome::Lost
                        }
                    }
                }
                Err(err) => {
                    log::warn!("Telegram 直接发送回退不可用: {err:#}");
                    DeliveryOutcome::Lost
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn load_plan_reads_session_todos() {
        let fake = crate::turn_loop::test_support::spawn(Vec::new()).await;
        let harness = crate::turn_loop::test_support::harness(fake.port, |_| {}).await;
        let store = harness.state.sessions.store();
        store
            .replace_todos(
                &harness.session.id,
                &[
                    crate::store::NewTodo {
                        id: Some("t1"),
                        content: "查文档",
                        status: "completed",
                        parent: None,
                    },
                    crate::store::NewTodo {
                        id: Some("t2"),
                        content: "跑测试",
                        status: "in_progress",
                        parent: None,
                    },
                    crate::store::NewTodo {
                        id: Some("t3"),
                        content: "总结",
                        status: "pending",
                        parent: None,
                    },
                ],
            )
            .await
            .unwrap();
        assert_eq!(
            load_plan(&harness.state, &harness.session).await,
            Some(vec![
                "✅ 查文档".to_string(),
                "▸ 跑测试".to_string(),
                "▢ 总结".to_string(),
            ])
        );

        store.replace_todos(&harness.session.id, &[]).await.unwrap();
        // A cleared list is a successful read, not a failure: the bubble must
        // stop showing tasks that no longer exist.
        assert_eq!(
            load_plan(&harness.state, &harness.session).await,
            Some(Vec::new())
        );

        harness.cleanup();
    }

    #[test]
    fn lagged_segment_can_be_replaced_by_the_complete_message() {
        let mut segments = ReplySegments::default();
        segments.apply(&TurnEvent::Text {
            turn_id: "t".to_string(),
            text: "partial".to_string(),
        });
        segments.set_lagged();
        segments.replace_text("complete".to_string());
        let delivered = segments.apply(&TurnEvent::Completed {
            turn_id: "t".to_string(),
            message_id: "m".to_string(),
            exit_reason: "completed".to_string(),
            usage: crate::usage::TokenUsage::default(),
            estimated_cost_usd: 0.0,
        });
        assert_eq!(delivered.as_deref(), Some("complete"));
    }

    #[test]
    fn lagged_boundaries_discard_the_dirty_buffer() {
        let mut segments = ReplySegments::default();
        segments.apply(&TurnEvent::Text {
            turn_id: "t".to_string(),
            text: "half".to_string(),
        });
        segments.set_lagged();
        assert!(
            segments
                .apply(&TurnEvent::Step {
                    turn_id: "t".to_string(),
                    iteration: 1,
                    max_iterations: 2,
                })
                .is_none(),
            "a lagged Step must not flush partial text"
        );
        segments.apply(&TurnEvent::Text {
            turn_id: "t".to_string(),
            text: "tail".to_string(),
        });
        assert!(
            segments
                .apply(&TurnEvent::ToolStarted {
                    turn_id: "t".to_string(),
                    call_id: "c".to_string(),
                    name: "read_file".to_string(),
                    arguments: "{}".to_string(),
                    index: 1,
                    total: 1,
                })
                .is_none(),
            "a lagged ToolStarted must not flush partial text"
        );
        segments.replace_text("complete".to_string());
        let delivered = segments.apply(&TurnEvent::Completed {
            turn_id: "t".to_string(),
            message_id: "m".to_string(),
            exit_reason: "completed".to_string(),
            usage: crate::usage::TokenUsage::default(),
            estimated_cost_usd: 0.0,
        });
        assert_eq!(delivered.as_deref(), Some("complete"));
    }

    #[test]
    fn stripped_partial_markers_keep_the_body() {
        assert_eq!(strip_partial_marker("hello\n\n[failed]"), "hello");
        assert_eq!(strip_partial_marker("hello\n\n[interrupted]"), "hello");
        assert_eq!(strip_partial_marker("hello"), "hello");
    }

    #[test]
    fn lagged_replacement_does_not_resend_a_delivered_prefix() {
        let mut segments = ReplySegments::default();
        segments.apply(&TurnEvent::Text {
            turn_id: "t".to_string(),
            text: "first".to_string(),
        });
        assert_eq!(
            segments
                .apply(&TurnEvent::Step {
                    turn_id: "t".to_string(),
                    iteration: 1,
                    max_iterations: 3,
                })
                .as_deref(),
            Some("first")
        );
        segments.set_lagged();
        segments.replace_text("first\n\nsecond".to_string());
        let delivered = segments.apply(&TurnEvent::Completed {
            turn_id: "t".to_string(),
            message_id: "m".to_string(),
            exit_reason: "completed".to_string(),
            usage: crate::usage::TokenUsage::default(),
            estimated_cost_usd: 0.0,
        });
        assert_eq!(delivered.as_deref(), Some("second"));
    }
}
