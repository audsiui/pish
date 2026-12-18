//! One temporary "what is happening" message per turn.
//!
//! Telegram has no live status field, so the turn edits a single message it
//! sends on `Started`: a Chinese tool action, never a path, a command or tool
//! output. The user's own task list may ride along as one plan line per item;
//! tool arguments and tool output never do. It is deleted once the answer is
//! confirmed sent or queued; when no send path accepted the text, the bubble
//! keeps a truthful terminal failure.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use teloxide::prelude::*;
use teloxide::types::{ChatId, MessageId};

use crate::store::TodoRow;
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
/// Long enough for a status line plus the rendered plan window, still far
/// below Telegram's 4096-character message limit.
const TEXT_LIMIT: usize = 1200;
/// The plan shows this many items around the focus instead of the whole list.
const PLAN_MAX_CONTENT_LINES: usize = 6;
/// One task longer than this is cut so it cannot crowd out its siblings.
const PLAN_LINE_CHARS: usize = 100;
const PLAN_INDENT: &str = "  ";
/// A real list nests a level or two; deeper parent chains are dirty data (a
/// skipped parent, a cycle), so the walk stops here and the render follows.
const PLAN_MAX_DEPTH: usize = 4;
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
        "memory_search" => "正在搜索记忆",
        "memory_view" => "正在读取记忆",
        "memory_list" => "正在查看记忆列表",
        "memory_manage" => "正在管理记忆库",
        "skill_view" => "正在加载技能",
        "skills_list" => "正在查看技能列表",
        "skill_manage" => "正在更新技能",
        "delegate_task" => "正在交给后台助手处理",
        "cronjob_manage" => "正在管理定时任务",
        _ => "正在使用工具",
    }
}

/// The plan line for one task, in the status message's own vocabulary.
fn plan_marker(status: &str) -> char {
    match status {
        "completed" => '✅',
        "in_progress" => '▸',
        // Pending and any status this version does not know are still work
        // not done, which is what the box says.
        _ => '▢',
    }
}

/// One task's text on a single line. A task the model split across lines must
/// not turn into several plan entries, and a blank one still shows a row so
/// the reader sees the list did not drop it.
fn plan_content(content: &str) -> String {
    let text = content.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return "（空任务）".to_string();
    }
    if text.chars().count() <= PLAN_LINE_CHARS {
        return text;
    }
    let mut cut: String = text.chars().take(PLAN_LINE_CHARS - 1).collect();
    cut.push('…');
    cut
}

/// How deep a task sits under ancestors the status message actually shows.
/// A cancelled ancestor, or one the window cut off, must not indent a line
/// the reader cannot connect to it. The cap and the visited set also keep a
/// parent cycle in dirty data from looping forever.
fn plan_visible_depth(
    row: &TodoRow,
    by_id: &HashMap<&str, &TodoRow>,
    visible: &HashSet<&str>,
) -> usize {
    let mut depth = 0;
    let mut seen: HashSet<&str> = HashSet::new();
    let mut parent = row.parent.as_deref();
    while depth < PLAN_MAX_DEPTH {
        let Some(id) = parent else {
            break;
        };
        if !seen.insert(id) {
            break;
        }
        let Some(above) = by_id.get(id) else {
            break;
        };
        if visible.contains(id) {
            depth += 1;
        }
        parent = above.parent.as_deref();
    }
    depth
}

/// The plan window for the status message: the tasks the robot is working on,
/// never their ids. A long list is shown around the focus item rather than its
/// head, because the head is exactly what the reader already knows.
pub(crate) fn plan_lines(rows: &[TodoRow]) -> Vec<String> {
    let by_id: HashMap<&str, &TodoRow> = rows.iter().map(|row| (row.id.as_str(), row)).collect();
    // Cancelled tasks are not work in either sense the reader cares about, so
    // they neither render nor count toward the window.
    let entries: Vec<(&TodoRow, char, String)> = rows
        .iter()
        .filter(|row| row.status != "cancelled")
        .map(|row| (row, plan_marker(&row.status), plan_content(&row.content)))
        .collect();
    if entries.is_empty() {
        return Vec::new();
    }
    let (start, end) = if entries.len() <= PLAN_MAX_CONTENT_LINES {
        (0, entries.len())
    } else {
        // The first running task is what the reader wants to see, then the first
        // untouched one, then the tail of a finished list.
        let focus = entries
            .iter()
            .position(|entry| entry.1 == '▸')
            .or_else(|| entries.iter().position(|entry| entry.1 == '▢'))
            .unwrap_or(entries.len() - 1);
        let start = focus
            .saturating_sub(1)
            .min(entries.len() - PLAN_MAX_CONTENT_LINES);
        (start, start + PLAN_MAX_CONTENT_LINES)
    };
    let window = &entries[start..end];
    // Indentation follows the visible tree, not the database: a parent outside
    // the window must not leave its child looking orphaned.
    let visible: HashSet<&str> = window.iter().map(|(row, _, _)| row.id.as_str()).collect();
    let render = |entry: &(&TodoRow, char, String)| {
        let depth = plan_visible_depth(entry.0, &by_id, &visible);
        format!("{}{} {}", PLAN_INDENT.repeat(depth), entry.1, entry.2)
    };
    let mut lines = Vec::with_capacity(window.len() + 2);
    if start > 0 {
        lines.push(format!("… 之前 {start} 项"));
    }
    lines.extend(window.iter().map(render));
    if end < entries.len() {
        lines.push(format!("… 还有 {} 项", entries.len() - end));
    }
    lines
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
    plan: &[String],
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
    let mut text = if heartbeat {
        // The stem already ends in an ellipsis; the elapsed suffix replaces it
        // so a heartbeat reads as the same status, now timed.
        let stem = base.strip_suffix('…').unwrap_or(&base);
        let seconds = elapsed.as_secs();
        format!("{stem}（已 {seconds} 秒）…")
    } else {
        base
    };
    // The plan is the reader's text, not the status: a heartbeat rewrites the
    // line above it and leaves these lines exactly as they were.
    if !plan.is_empty() {
        text.push('\n');
        text.push_str(&plan.join("\n"));
    }
    truncated(&text)
}

/// Telegram accepts far more than 1200 characters; the limit only keeps a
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
    plan: Vec<String>,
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
            plan: Vec::new(),
        }
    }

    /// Adopt a freshly read task list and wake the edit clock. The next tick
    /// compares the rendered text, so an unchanged list still costs no edit.
    pub(crate) fn set_plan(&mut self, plan: Vec<String>) {
        self.plan = plan;
        self.touch();
    }

    /// Send the bubble. A refused send disables it: the turn itself must never
    /// depend on a status message.
    pub(crate) async fn start(&mut self, bot: &Bot) {
        // The plan may already be known by now (the turn read the list before
        // the bubble existed), and the first message is the one place it can
        // appear without an edit.
        let text = status_text(&self.active, self.phase, Duration::ZERO, false, &self.plan);
        let request = bot
            .send_message(self.chat_id, text.as_str())
            .reply_parameters(super::sending::reply_parameters(self.trigger));
        match request.await {
            Ok(message) => {
                let now = Instant::now();
                self.id = Some(message.id);
                self.visible_at = now;
                self.last_edit_at = now;
                self.last_heartbeat_at = now;
                self.last_text = text;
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
            let text = status_text(&self.active, self.phase, elapsed, false, &self.plan);
            if text == self.last_text {
                // Nothing the reader has not seen; wait for the next change.
                self.dirty = false;
            } else {
                self.edit(bot, id, text, false).await;
            }
        } else if now.saturating_duration_since(self.last_change_at) >= HEARTBEAT_INTERVAL
            && now.saturating_duration_since(self.last_heartbeat_at) >= HEARTBEAT_INTERVAL
        {
            let text = status_text(&self.active, self.phase, elapsed, true, &self.plan);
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

    fn todo(id: &str, content: &str, status: &str, parent: Option<&str>) -> TodoRow {
        TodoRow {
            id: id.to_string(),
            session_id: "s".to_string(),
            content: content.to_string(),
            status: status.to_string(),
            parent: parent.map(ToString::to_string),
            created_at: "now".to_string(),
        }
    }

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
            ("memory_search", "正在搜索记忆"),
            ("memory_view", "正在读取记忆"),
            ("memory_list", "正在查看记忆列表"),
            ("memory_manage", "正在管理记忆库"),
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
            status_text(&active, Phase::Thinking, Duration::ZERO, false, &[]),
            "正在思考…"
        );

        active.insert("call-1".to_string(), "write_file".to_string());
        assert_eq!(
            status_text(&active, Phase::Thinking, Duration::ZERO, false, &[]),
            "正在写文件…"
        );

        // Two calls of one tool are still two running calls.
        active.insert("call-2".to_string(), "read_file".to_string());
        active.insert("call-3".to_string(), "read_file".to_string());
        assert_eq!(
            status_text(&active, Phase::Thinking, Duration::ZERO, false, &[]),
            "正在同时执行 3 个工具…"
        );

        active.remove("call-2");
        assert_eq!(
            status_text(&active, Phase::Thinking, Duration::ZERO, false, &[]),
            "正在同时执行 2 个工具…"
        );

        active.clear();
        assert_eq!(
            status_text(&active, Phase::Thinking, Duration::ZERO, false, &[]),
            "正在思考…"
        );
    }

    #[test]
    fn status_text_phases_and_heartbeat() {
        let active = BTreeMap::new();
        assert_eq!(
            status_text(&active, Phase::Retrying, Duration::ZERO, false, &[]),
            "模型请求重试中…"
        );
        assert_eq!(
            status_text(&active, Phase::Compacting, Duration::ZERO, false, &[]),
            "正在压缩上下文…"
        );

        let heartbeat = status_text(&active, Phase::Thinking, Duration::from_secs(25), true, &[]);
        assert_eq!(heartbeat, "正在思考（已 25 秒）…");

        let long = "正在同时执行 ".to_string() + &"很多".repeat(TEXT_LIMIT);
        let cut = truncated(&long);
        assert!(cut.chars().count() <= TEXT_LIMIT, "{}", cut.chars().count());
        assert_eq!(cut.chars().count(), TEXT_LIMIT);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn plan_lines_renders_statuses_without_ids() {
        let rows = vec![
            todo("t1", "查文档", "completed", None),
            todo("t2", "跑测试", "in_progress", None),
            todo("t3", "总结", "pending", None),
            todo("t4", "已经不要了", "cancelled", None),
        ];
        assert_eq!(
            plan_lines(&rows),
            vec![
                "✅ 查文档".to_string(),
                "▸ 跑测试".to_string(),
                "▢ 总结".to_string(),
            ]
        );
    }

    #[test]
    fn plan_lines_sanitizes_and_truncates_content() {
        let long = "长".repeat(151);
        let rows = vec![
            todo("t1", "第一行\n第二行", "pending", None),
            todo("t2", &long, "pending", None),
            todo("t3", "   ", "pending", None),
        ];
        let lines = plan_lines(&rows);
        assert_eq!(lines[0], "▢ 第一行 第二行");
        assert_eq!(lines[1].chars().count(), PLAN_LINE_CHARS + 2);
        assert!(lines[1].ends_with('…'), "{}", lines[1]);
        assert_eq!(lines[2], "▢ （空任务）");
    }

    #[test]
    fn plan_lines_indents_nested_items() {
        let rows = vec![
            todo("t1", "父任务", "pending", None),
            todo("t2", "子任务", "pending", Some("t1")),
        ];
        assert_eq!(
            plan_lines(&rows),
            vec!["▢ 父任务".to_string(), "  ▢ 子任务".to_string()]
        );
    }

    #[test]
    fn plan_lines_does_not_indent_under_a_hidden_parent() {
        let rows = vec![
            todo("t1", "已取消的父任务", "cancelled", None),
            todo("t2", "子任务", "pending", Some("t1")),
        ];
        assert_eq!(plan_lines(&rows), vec!["▢ 子任务".to_string()]);
    }

    #[test]
    fn plan_lines_window_does_not_indent_under_a_cut_parent() {
        let rows: Vec<TodoRow> = (0..10)
            .map(|index| {
                let status = if index == 7 { "in_progress" } else { "pending" };
                let parent = (index == 4).then_some("t2");
                todo(
                    &format!("t{index}"),
                    &format!("任务{index}"),
                    status,
                    parent,
                )
            })
            .collect();
        let lines = plan_lines(&rows);
        assert_eq!(lines[0], "… 之前 4 项");
        // t4's parent t2 fell outside the window, so it renders as a root.
        assert_eq!(lines[1], "▢ 任务4");
    }

    #[test]
    fn plan_lines_windows_a_long_list() {
        let rows: Vec<TodoRow> = (0..10)
            .map(|index| {
                let status = if index == 7 { "in_progress" } else { "pending" };
                todo(&format!("t{index}"), &format!("任务{index}"), status, None)
            })
            .collect();
        assert_eq!(
            plan_lines(&rows),
            vec![
                "… 之前 4 项".to_string(),
                "▢ 任务4".to_string(),
                "▢ 任务5".to_string(),
                "▢ 任务6".to_string(),
                "▸ 任务7".to_string(),
                "▢ 任务8".to_string(),
                "▢ 任务9".to_string(),
            ]
        );
    }

    #[test]
    fn plan_lines_all_completed_shows_last_window() {
        let rows: Vec<TodoRow> = (0..8)
            .map(|index| {
                todo(
                    &format!("t{index}"),
                    &format!("任务{index}"),
                    "completed",
                    None,
                )
            })
            .collect();
        let lines = plan_lines(&rows);
        assert_eq!(lines.len(), PLAN_MAX_CONTENT_LINES + 1);
        assert_eq!(lines[0], "… 之前 2 项");
        assert_eq!(lines[1], "✅ 任务2");
        assert_eq!(lines[PLAN_MAX_CONTENT_LINES], "✅ 任务7");
    }

    #[test]
    fn set_plan_adopts_and_marks_dirty() {
        let mut bubble = ProgressBubble::new(ChatId(1), MessageId(2));
        bubble.dirty = false;
        bubble.set_plan(vec!["✅ 查文档".to_string()]);
        assert!(bubble.dirty);
        assert_eq!(bubble.plan, vec!["✅ 查文档".to_string()]);

        // Every adoption wakes the edit clock; `tick` drops a rewrite whose
        // text did not change.
        bubble.dirty = false;
        bubble.set_plan(vec!["✅ 查文档".to_string()]);
        assert!(bubble.dirty);
        bubble.set_plan(vec!["✅ 查文档".to_string(), "▸ 跑测试".to_string()]);
        assert!(bubble.dirty);
        assert_eq!(
            bubble.plan,
            vec!["✅ 查文档".to_string(), "▸ 跑测试".to_string()]
        );
    }

    #[test]
    fn status_text_appends_plan() {
        let active = BTreeMap::new();
        let plan = vec!["✅ 查文档".to_string(), "▸ 跑测试".to_string()];
        assert_eq!(
            status_text(&active, Phase::Thinking, Duration::ZERO, false, &plan),
            "正在思考…\n✅ 查文档\n▸ 跑测试"
        );
    }

    #[test]
    fn status_text_heartbeat_keeps_plan() {
        let active = BTreeMap::new();
        let plan = vec!["✅ 查文档".to_string()];
        assert_eq!(
            status_text(
                &active,
                Phase::Thinking,
                Duration::from_secs(25),
                true,
                &plan,
            ),
            "正在思考（已 25 秒）…\n✅ 查文档"
        );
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
            arguments: "{}".to_string(),
            index: 0,
            total: 2,
        });
        bubble.observe(&TurnEvent::ToolStarted {
            turn_id: "turn-1".to_string(),
            call_id: "call-2".to_string(),
            name: "read_file".to_string(),
            arguments: "{}".to_string(),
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
            output: None,
            image: None,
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
