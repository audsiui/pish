//! One temporary "what is happening" message per turn.
//!
//! Telegram has no live status field, so the turn edits a single message it
//! sends on `Started`: a Chinese tool action, never a path, a command or tool
//! output. It is deleted once the answer is confirmed sent or queued; when no
//! send path accepted the text, the bubble keeps a truthful terminal failure.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use teloxide::prelude::*;
use teloxide::types::{ChatId, MessageId};

use crate::turn::TurnEvent;

/// Telegram rate-limits edits per chat; a per-event edit would also race the
/// stream, so the bubble may rewrite itself this often at most.
pub(crate) const EDIT_INTERVAL: Duration = Duration::from_secs(3);
/// A turn with no events still has to look alive: restate the status with the
/// elapsed time after this much silence.
pub(crate) const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);
/// A message that appeared a blink ago and vanished reads as a glitch.
const MIN_VISIBLE: Duration = Duration::from_secs(2);
/// Three refused edits (deleted message, revoked rights) retire the bubble; a
/// status line is never worth retrying against a chat that will not take it.
const MAX_FAILURES: u8 = 3;
const TEXT_LIMIT: usize = 300;
const INITIAL: &str = "正在思考…";

/// The tool's action in Chinese, never its arguments. An unknown name is a
/// new tool, and the reader still learns that *something* is running.
pub(crate) fn tool_label(name: &str) -> &'static str {
    match name {
        "read_file" => "正在读取文件",
        "write_file" => "正在写文件",
        "patch" => "正在编辑文件",
        "list_files" => "正在浏览目录",
        "search_files" => "正在搜索文件内容",
        "session_search" => "正在查找历史对话",
        "session_delete" => "正在删除历史对话",
        "terminal" => "正在执行终端命令",
        "process" => "正在管理后台进程",
        "view_image" => "正在查看图片",
        "send_file" => "正在发送文件",
        "clarify" => "正在等待你的回答",
        "todo_list" => "正在更新任务清单",
        "memory" => "正在整理记忆",
        "skill_view" => "正在加载技能",
        "skills_list" => "正在查看技能列表",
        "skill_manage" => "正在更新技能",
        "delegate_task" => "正在交给后台助手处理",
        "cronjob_manage" => "正在管理定时任务",
        _ => "正在使用工具",
    }
}

/// The turn-wide state that outranks a running tool: a retry and a compaction
/// leave no tool call of their own to report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Thinking,
    Retrying,
    Compacting,
}

/// The status line for this instant. `active` is keyed by call id so two calls
/// of the same tool still count as two, and only the count reaches the chat.
pub(crate) fn status_text(
    active: &BTreeMap<String, String>,
    phase: Phase,
    elapsed: Duration,
    heartbeat: bool,
) -> String {
    let base = match phase {
        Phase::Retrying => "模型请求重试中…".to_string(),
        Phase::Compacting => "正在压缩上下文…".to_string(),
        Phase::Thinking => match active.len() {
            0 => INITIAL.to_string(),
            1 => {
                let label = active
                    .values()
                    .next()
                    .map(|name| tool_label(name))
                    .unwrap_or("正在使用工具");
                format!("{label}…")
            }
            running => format!("正在同时执行 {running} 个工具…"),
        },
    };
    let text = if heartbeat {
        // The stem already ends in an ellipsis; the elapsed suffix replaces it
        // so a heartbeat reads as the same status, now timed.
        let stem = base.strip_suffix('…').unwrap_or(&base);
        let seconds = elapsed.as_secs();
        format!("{stem}（已 {seconds} 秒）…")
    } else {
        base
    };
    truncated(&text)
}

/// Telegram accepts far more than 300 characters; the limit only keeps a
/// pathological status from growing the edit payload.
fn truncated(text: &str) -> String {
    if text.chars().count() <= TEXT_LIMIT {
        return text.to_string();
    }
    let mut out: String = text.chars().take(TEXT_LIMIT - 1).collect();
    out.push('…');
    out
}

/// How a turn ended, from the bubble's point of view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Finish {
    /// The final answer is in the chat: the bubble has nothing left to say.
    Delivered,
    /// The answer is in the outbox but not in the chat yet: the bubble goes
    /// away without promising a live retry.
    Queued,
    /// Neither the outbox nor a direct send accepted the answer: keep a
    /// truthful terminal message.
    DeliveryLost,
    Failed,
    Interrupted,
}

pub(crate) fn finish_text(outcome: Finish) -> &'static str {
    match outcome {
        Finish::Delivered => "已完成",
        Finish::Queued => "最终回复已排队，稍后送达",
        Finish::DeliveryLost => "最终回复发送失败（未入队，无法重试）",
        Finish::Failed => "任务失败",
        Finish::Interrupted => "已中断",
    }
}

/// The one temporary message a turn edits.
pub(crate) struct ProgressBubble {
    chat_id: ChatId,
    trigger: MessageId,
    id: Option<MessageId>,
    disabled: bool,
    failures: u8,
    flood_until: Instant,
    last_edit_at: Instant,
    last_heartbeat_at: Instant,
    last_change_at: Instant,
    started_at: Instant,
    visible_at: Instant,
    last_text: String,
    dirty: bool,
    phase: Phase,
    active: BTreeMap<String, String>,
}

impl ProgressBubble {
    pub(crate) fn new(chat_id: ChatId, trigger: MessageId) -> Self {
        let now = Instant::now();
        Self {
            chat_id,
            trigger,
            id: None,
            disabled: false,
            failures: 0,
            flood_until: now,
            last_edit_at: now,
            last_heartbeat_at: now,
            last_change_at: now,
            started_at: now,
            visible_at: now,
            last_text: INITIAL.to_string(),
            dirty: true,
            phase: Phase::Thinking,
            active: BTreeMap::new(),
        }
    }

    /// Send the bubble. A refused send disables it: the turn itself must never
    /// depend on a status message.
    pub(crate) async fn start(&mut self, bot: &Bot) {
        let request = bot
            .send_message(self.chat_id, INITIAL)
            .reply_parameters(super::sending::reply_parameters(self.trigger));
        match request.await {
            Ok(message) => {
                let now = Instant::now();
                self.id = Some(message.id);
                self.visible_at = now;
                self.last_edit_at = now;
                self.last_heartbeat_at = now;
                self.last_text = INITIAL.to_string();
                self.dirty = false;
            }
            Err(err) => {
                log::warn!("Telegram 进度消息发送失败，本回合不再显示进度: {err}");
                self.disabled = true;
            }
        }
    }

    pub(crate) fn observe(&mut self, event: &TurnEvent) {
        match event {
            TurnEvent::Started { .. } => {
                self.active.clear();
                self.phase = Phase::Thinking;
                self.started_at = Instant::now();
                self.touch();
            }
            TurnEvent::Step { .. } => {
                // A model round begins: no tool of the previous round is running.
                self.active.clear();
                self.phase = Phase::Thinking;
                self.touch();
            }
            TurnEvent::Text { .. } | TurnEvent::Reasoning { .. } => {
                // Output means a retry has succeeded; the retry status is stale.
                if self.phase != Phase::Thinking {
                    self.phase = Phase::Thinking;
                    self.touch();
                }
            }
            TurnEvent::ToolStarted { call_id, name, .. } => {
                self.phase = Phase::Thinking;
                self.active.insert(call_id.clone(), name.clone());
                self.touch();
            }
            TurnEvent::ToolCompleted { call_id, .. } => {
                self.active.remove(call_id);
                self.touch();
            }
            TurnEvent::Retrying { .. } => {
                self.phase = Phase::Retrying;
                self.touch();
            }
            TurnEvent::Compaction { status, .. } => {
                if status == "started" {
                    self.phase = Phase::Compacting;
                    self.touch();
                } else if self.phase == Phase::Compacting {
                    // A terminal compaction leaves no work to report.
                    self.phase = Phase::Thinking;
                    self.touch();
                }
            }
            _ => {}
        }
    }

    /// Called on a timer, never per event. Two jobs: apply a changed status
    /// once the interval allows, or restate the same status with the elapsed
    /// time after a silent stretch.
    pub(crate) async fn tick(&mut self, bot: &Bot) {
        let Some(id) = self.id else {
            return;
        };
        if self.disabled {
            return;
        }
        let now = Instant::now();
        if now < self.flood_until {
            return;
        }
        let elapsed = now.saturating_duration_since(self.started_at);
        if self.dirty && now.saturating_duration_since(self.last_edit_at) >= EDIT_INTERVAL {
            let text = status_text(&self.active, self.phase, elapsed, false);
            if text == self.last_text {
                // Nothing the reader has not seen; wait for the next change.
                self.dirty = false;
            } else {
                self.edit(bot, id, text, false).await;
            }
        } else if now.saturating_duration_since(self.last_change_at) >= HEARTBEAT_INTERVAL
            && now.saturating_duration_since(self.last_heartbeat_at) >= HEARTBEAT_INTERVAL
        {
            let text = status_text(&self.active, self.phase, elapsed, true);
            self.edit(bot, id, text, true).await;
        }
    }

    /// One edit. Every failure is survivable: the turn and its final answer
    /// keep going whatever Telegram says about this message.
    async fn edit(&mut self, bot: &Bot, id: MessageId, text: String, heartbeat: bool) {
        let now = Instant::now();
        match bot.edit_message_text(self.chat_id, id, text.as_str()).await {
            Ok(_) => self.record_edit(text, heartbeat, now),
            Err(err) => {
                let message = err.to_string();
                if message.to_lowercase().contains("not modified") {
                    // Telegram refuses a no-op edit; the text is what we wanted.
                    self.record_edit(text, heartbeat, now);
                } else if let Some(seconds) = crate::turn_loop::retry::retry_after_seconds(&message)
                {
                    let wait = seconds.min(60);
                    self.flood_until = now + Duration::from_secs(wait);
                    log::warn!("Telegram 进度编辑触发限流，{wait}s 内跳过");
                } else {
                    self.failures = self.failures.saturating_add(1);
                    log::warn!("Telegram 进度编辑失败: {message}");
                    if self.failures >= MAX_FAILURES {
                        self.disabled = true;
                    }
                }
            }
        }
    }

    fn record_edit(&mut self, text: String, heartbeat: bool, now: Instant) {
        self.failures = 0;
        self.dirty = false;
        self.last_edit_at = now;
        self.last_text = text;
        if heartbeat {
            self.last_heartbeat_at = now;
        }
    }

    fn touch(&mut self) {
        self.dirty = true;
        self.last_change_at = Instant::now();
    }

    /// Retire the bubble: delete it when the answer is sent or queued, and
    /// leave a terminal edit when no send path accepted it.
    pub(crate) async fn finish(self, bot: &Bot, outcome: Finish) {
        let Some(id) = self.id else {
            log::debug!("Telegram 进度消息未能创建，跳过收尾");
            return;
        };
        if matches!(outcome, Finish::Delivered | Finish::Queued) {
            let visible = self.visible_at.elapsed();
            if visible < MIN_VISIBLE {
                tokio::time::sleep(MIN_VISIBLE - visible).await;
            }
            match bot.delete_message(self.chat_id, id).await {
                Ok(_) => {}
                Err(err) => {
                    // Older than 48 hours or already deleted by the user: fall
                    // back to a final edit so the message stops saying "thinking".
                    log::warn!("Telegram 进度消息删除失败，改为收尾编辑: {err}");
                    if let Err(err) = bot
                        .edit_message_text(self.chat_id, id, finish_text(outcome))
                        .await
                    {
                        log::warn!("Telegram 进度消息收尾编辑失败: {err}");
                    }
                }
            }
            return;
        }
        if let Err(err) = bot
            .edit_message_text(self.chat_id, id, finish_text(outcome))
            .await
        {
            log::warn!("Telegram 进度消息收尾编辑失败: {err}");
        }
    }

    /// The turn blocked on a question: the card replaces the status, and a
    /// deleted message is the only trace that leaves no ambiguity.
    pub(crate) async fn suspend(self, bot: &Bot) {
        let Some(id) = self.id else {
            return;
        };
        if let Err(err) = bot.delete_message(self.chat_id, id).await {
            log::warn!("Telegram 进度消息删除失败: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_labels_cover_every_known_tool() {
        let expectations = [
            ("read_file", "正在读取文件"),
            ("write_file", "正在写文件"),
            ("patch", "正在编辑文件"),
            ("list_files", "正在浏览目录"),
            ("search_files", "正在搜索文件内容"),
            ("session_search", "正在查找历史对话"),
            ("session_delete", "正在删除历史对话"),
            ("terminal", "正在执行终端命令"),
            ("process", "正在管理后台进程"),
            ("view_image", "正在查看图片"),
            ("send_file", "正在发送文件"),
            ("clarify", "正在等待你的回答"),
            ("todo_list", "正在更新任务清单"),
            ("memory", "正在整理记忆"),
            ("skill_view", "正在加载技能"),
            ("skills_list", "正在查看技能列表"),
            ("skill_manage", "正在更新技能"),
            ("delegate_task", "正在交给后台助手处理"),
            ("cronjob_manage", "正在管理定时任务"),
        ];
        for (name, label) in expectations {
            assert_eq!(tool_label(name), label, "{name}");
        }
        assert_eq!(tool_label("new_tool"), "正在使用工具");
    }

    #[test]
    fn status_text_counts_active_tools() {
        let mut active = BTreeMap::new();
        assert_eq!(
            status_text(&active, Phase::Thinking, Duration::ZERO, false),
            "正在思考…"
        );

        active.insert("call-1".to_string(), "write_file".to_string());
        assert_eq!(
            status_text(&active, Phase::Thinking, Duration::ZERO, false),
            "正在写文件…"
        );

        // Two calls of one tool are still two running calls.
        active.insert("call-2".to_string(), "read_file".to_string());
        active.insert("call-3".to_string(), "read_file".to_string());
        assert_eq!(
            status_text(&active, Phase::Thinking, Duration::ZERO, false),
            "正在同时执行 3 个工具…"
        );

        active.remove("call-2");
        assert_eq!(
            status_text(&active, Phase::Thinking, Duration::ZERO, false),
            "正在同时执行 2 个工具…"
        );

        active.clear();
        assert_eq!(
            status_text(&active, Phase::Thinking, Duration::ZERO, false),
            "正在思考…"
        );
    }

    #[test]
    fn status_text_phases_and_heartbeat() {
        let active = BTreeMap::new();
        assert_eq!(
            status_text(&active, Phase::Retrying, Duration::ZERO, false),
            "模型请求重试中…"
        );
        assert_eq!(
            status_text(&active, Phase::Compacting, Duration::ZERO, false),
            "正在压缩上下文…"
        );

        let heartbeat = status_text(&active, Phase::Thinking, Duration::from_secs(25), true);
        assert_eq!(heartbeat, "正在思考（已 25 秒）…");

        let long = "正在同时执行 ".to_string() + &"很多".repeat(TEXT_LIMIT);
        let cut = truncated(&long);
        assert!(cut.chars().count() <= TEXT_LIMIT, "{}", cut.chars().count());
        assert_eq!(cut.chars().count(), TEXT_LIMIT);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn observe_tracks_started_and_completed_calls() {
        let mut bubble = ProgressBubble::new(ChatId(1), MessageId(2));
        bubble.observe(&TurnEvent::Started {
            turn_id: "turn-1".to_string(),
            admission_id: None,
        });
        bubble.observe(&TurnEvent::ToolStarted {
            turn_id: "turn-1".to_string(),
            call_id: "call-1".to_string(),
            name: "read_file".to_string(),
            index: 0,
            total: 2,
        });
        bubble.observe(&TurnEvent::ToolStarted {
            turn_id: "turn-1".to_string(),
            call_id: "call-2".to_string(),
            name: "read_file".to_string(),
            index: 1,
            total: 2,
        });
        assert_eq!(bubble.active.len(), 2);

        bubble.observe(&TurnEvent::ToolCompleted {
            turn_id: "turn-1".to_string(),
            call_id: "call-1".to_string(),
            name: "read_file".to_string(),
            status: "ok".to_string(),
            duration_ms: 5,
            preview: String::new(),
        });
        assert_eq!(bubble.active.len(), 1);

        bubble.observe(&TurnEvent::Retrying {
            turn_id: "turn-1".to_string(),
            attempt: 1,
            max_attempts: 3,
            delay_ms: 500,
            reason: "rate limited".to_string(),
        });
        assert_eq!(bubble.phase, Phase::Retrying);

        bubble.observe(&TurnEvent::Compaction {
            turn_id: "turn-1".to_string(),
            phase: "compact".to_string(),
            status: "started".to_string(),
            before_tokens: 10,
            after_tokens: 5,
            attempt: 1,
            max_attempts: 1,
            error: None,
        });
        assert_eq!(bubble.phase, Phase::Compacting);

        bubble.observe(&TurnEvent::Compaction {
            turn_id: "turn-1".to_string(),
            phase: "compact".to_string(),
            status: "completed".to_string(),
            before_tokens: 10,
            after_tokens: 5,
            attempt: 1,
            max_attempts: 1,
            error: None,
        });
        assert_eq!(bubble.phase, Phase::Thinking);

        // A new model round is thinking again and owns no running tool.
        bubble.observe(&TurnEvent::Step {
            turn_id: "turn-1".to_string(),
            iteration: 2,
            max_iterations: 10,
        });
        assert_eq!(bubble.phase, Phase::Thinking);
        assert!(bubble.active.is_empty());
    }

    #[test]
    fn model_output_ends_the_retry_phase() {
        let mut bubble = ProgressBubble::new(ChatId(1), MessageId(2));
        bubble.observe(&TurnEvent::Retrying {
            turn_id: "turn-1".to_string(),
            attempt: 1,
            max_attempts: 3,
            delay_ms: 500,
            reason: "rate limited".to_string(),
        });
        assert_eq!(bubble.phase, Phase::Retrying);

        bubble.observe(&TurnEvent::Text {
            turn_id: "turn-1".to_string(),
            text: "recovered".to_string(),
        });
        assert_eq!(bubble.phase, Phase::Thinking);
    }

    #[test]
    fn successful_edit_resets_failure_count() {
        let mut bubble = ProgressBubble::new(ChatId(1), MessageId(2));
        bubble.failures = 2;
        bubble.record_edit("正在思考…".to_string(), false, Instant::now());
        assert_eq!(bubble.failures, 0);
    }

    #[test]
    fn finish_texts_are_stable() {
        assert_eq!(finish_text(Finish::Delivered), "已完成");
        assert_eq!(finish_text(Finish::Queued), "最终回复已排队，稍后送达");
        assert_eq!(
            finish_text(Finish::DeliveryLost),
            "最终回复发送失败（未入队，无法重试）"
        );
        assert_eq!(finish_text(Finish::Failed), "任务失败");
        assert_eq!(finish_text(Finish::Interrupted), "已中断");
    }
}
