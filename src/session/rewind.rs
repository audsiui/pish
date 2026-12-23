use super::*;
use crate::store::is_synthetic_image_row;
use crate::store::{MessageRow, Store};
use anyhow::Result;

/// Exact prefixes of the recovery notice text written before the explicit
/// `finish_reason` marker existed (and the current text). Keep these tight so
/// a user who happens to send a similar message is not treated as a notice.
const LEGACY_RECOVERY_NOTICE_PREFIX: &str = "[pish 通知] 上一回合因 daemon 中断结束";
const RECOVERY_NOTICE_PREFIX: &str = "[pish 通知] 上一回合因程序重启或中断";

/// Synthetic recovery notice written after a daemon restart interrupted a turn.
/// It is not a human prompt, so retry skips it instead of resending the notice.
fn is_recovery_notice_row(row: &MessageRow) -> bool {
    row.role == "user"
        && (row.finish_reason.as_deref() == Some("recovery_notice")
            || row.content.starts_with(LEGACY_RECOVERY_NOTICE_PREFIX)
            || row.content.starts_with(RECOVERY_NOTICE_PREFIX))
}

/// Rows that represent a real human prompt and can be rewound out of context.
fn is_rewindable_user_row(row: &MessageRow) -> bool {
    row.role == "user"
        && !row.is_preset
        && !is_synthetic_image_row(row)
        && !is_recovery_notice_row(row)
        && !matches!(
            row.finish_reason.as_deref(),
            Some("notice" | "view_image" | "failed_turn" | "files_attached" | "steering")
        )
        && !row.content.starts_with("[Steering checkpoint]")
}

/// Strip the internal steering prefix so a rewound prompt can be edited and
/// resent as an ordinary user message.
pub(crate) fn retryable_text(content: &str) -> &str {
    content
        .strip_prefix("[Steering instruction]\n")
        .unwrap_or(content)
}

impl Session {
    fn ensure_rewindable(&self, allow_paused: bool) -> std::result::Result<(), String> {
        if self.is_busy() {
            return Err("对话正在运行，请先停止或等待完成".to_string());
        }
        if !allow_paused && self.is_queue_paused() {
            return Err(
                "上一回合被程序重启或中断打断，队列已暂停：请先丢弃未知回合，或重试上一轮"
                    .to_string(),
            );
        }
        if self.info().active_turn.is_some() {
            return Err("对话正在运行，请先停止或等待完成".to_string());
        }
        if self.pending_clarify_info().is_some() {
            return Err("请先回答当前 Clarify 问题".to_string());
        }
        if self.queued_len() > 0 || !self.steer_snapshot().is_empty() {
            return Err(
                "请先清空排队消息和待生效插话后再重试（Telegram 用 /queue clear 并取消待生效插话；WebUI 在“排队中”卡片点“清空”并逐条取消“待生效插话”）"
                    .to_string(),
            );
        }
        Ok(())
    }

    /// Pick the user-originated turn to rewind:
    /// - `message_id`: a persisted row id (older web clients / direct API);
    /// - `user_offset`: count rewindable user turns back from the newest
    ///   (works for live WebUI bubbles that still carry a temporary id);
    /// - neither: the newest human prompt, refusing to fall back past a
    ///   background-notice turn.
    fn rewind_target_inner(
        &self,
        message_id: Option<&str>,
        user_offset: Option<u32>,
        allow_paused: bool,
    ) -> std::result::Result<MessageRow, String> {
        self.ensure_rewindable(allow_paused)?;
        let messages = self.messages_snapshot();
        if let Some(id) = message_id {
            let row = messages
                .iter()
                .find(|row| row.id == id)
                .ok_or_else(|| "消息不存在或已被撤回".to_string())?;
            if !is_rewindable_user_row(row) {
                return Err("只能撤回用户发送的消息".to_string());
            }
            return Ok((**row).clone());
        }
        if let Some(offset) = user_offset {
            return messages
                .iter()
                .rev()
                .filter(|row| is_rewindable_user_row(row))
                .nth(offset as usize)
                .map(|row| (**row).clone())
                .ok_or_else(|| {
                    "没有可撤回的用户消息；请改用丢弃未知回合继续（/discard 或 WebUI 横幅“丢弃未知回合”）"
                        .to_string()
                });
        }
        let boundary = messages.iter().rev().find(|row| {
            row.role == "user"
                && !row.is_preset
                && !is_synthetic_image_row(row)
                && !is_recovery_notice_row(row)
                && !row.content.starts_with("[Steering checkpoint]")
        });
        let Some(row) = boundary else {
            return Err(
                "没有可撤回的用户消息；请改用丢弃未知回合继续（/discard 或 WebUI 横幅“丢弃未知回合”）"
                    .to_string(),
            );
        };
        if !is_rewindable_user_row(row) {
            return Err(
                "当前回合是后台通知，不能撤回或重试；请改用丢弃未知回合继续（/discard 或 WebUI 横幅“丢弃未知回合”）"
                    .to_string(),
            );
        }
        Ok((**row).clone())
    }

    pub(crate) fn rewind_target(
        &self,
        message_id: Option<&str>,
        user_offset: Option<u32>,
    ) -> std::result::Result<MessageRow, String> {
        self.rewind_target_inner(message_id, user_offset, false)
    }

    /// Recovery retry may target the interrupted prompt while the queue is
    /// still paused; the caller clears the pause before rewinding.
    pub(crate) fn recovery_retry_target(
        &self,
        message_id: Option<&str>,
    ) -> std::result::Result<MessageRow, String> {
        let allow_paused = self.is_queue_paused();
        self.rewind_target_inner(message_id, None, allow_paused)
    }

    /// While paused after a restart, make sure the newest interrupted
    /// admission is a real user prompt that actually has a persisted row.
    /// A crash between `mark_admission_started` and the prompt write leaves no
    /// row for the new turn; falling back to an older user message would
    /// silently resend the wrong prompt and archive the latest Q&A.
    pub(crate) async fn validate_recovery_retry(
        &self,
        store: &Store,
        target: &MessageRow,
    ) -> std::result::Result<(), String> {
        if !self.is_queue_paused() {
            return Ok(());
        }
        let admission = store
            .latest_recovery_admission(&self.id)
            .await
            .map_err(|err| format!("读取恢复记录失败: {err:#}"))?;
        let Some(admission) = admission else {
            return Ok(());
        };
        if admission.kind != "user" {
            return Err(
                "上一回合是后台通知或系统任务，不能重试；请改用丢弃未知回合继续（/discard 或 WebUI 横幅“丢弃未知回合”）"
                    .to_string(),
            );
        }
        let after_start = admission
            .started_at
            .as_deref()
            .is_none_or(|started| target.created_at.as_str() >= started);
        let matches = target.role == "user"
            && !is_recovery_notice_row(target)
            && retryable_text(&target.content) == admission.text
            && after_start;
        if !matches {
            return Err(
                "上一回合的提问尚未写入会话或与中断记录不一致，无法安全重试；请改用丢弃未知回合继续（/discard 或 WebUI 横幅“丢弃未知回合”）"
                    .to_string(),
            );
        }
        Ok(())
    }

    /// Archive the target user turn and everything after it, then refresh the
    /// in-memory transcript and token anchor so the next request starts clean.
    pub(crate) async fn rewind_to_message(
        &self,
        store: &Store,
        target: &MessageRow,
    ) -> Result<Vec<String>> {
        let archived = store
            .archive_active_messages_from(&self.id, target.seq)
            .await?;
        self.reload_messages(store).await?;
        self.clear_usage_anchor(store).await?;
        Ok(archived)
    }

    /// Restore rows archived by a rewind whose resend request failed.
    pub(crate) async fn restore_rewind(&self, store: &Store, archived: &[String]) -> Result<()> {
        store.restore_archived_messages(archived).await?;
        self.reload_messages(store).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(role: &str, content: &str, finish_reason: Option<&str>) -> MessageRow {
        MessageRow {
            role: role.to_string(),
            content: content.to_string(),
            finish_reason: finish_reason.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn recovery_notice_requires_marker_or_exact_legacy_text() {
        assert!(is_recovery_notice_row(&row(
            "user",
            crate::store::RECOVERY_NOTICE,
            Some("recovery_notice")
        )));
        assert!(is_recovery_notice_row(&row(
            "user",
            "[pish 通知] 上一回合因 daemon 中断结束。未完成的工具调用在回放时会标记为结果未知；请检查当前状态再 /discard。",
            None
        )));
        assert!(is_recovery_notice_row(&row(
            "user",
            crate::store::RECOVERY_NOTICE,
            None
        )));
        // A user message that merely shares the loose prefix is a real prompt.
        assert!(!is_recovery_notice_row(&row(
            "user",
            "[pish 通知] 上一回合我还没写完，请继续",
            None
        )));
        assert!(!is_recovery_notice_row(&row(
            "assistant",
            crate::store::RECOVERY_NOTICE,
            Some("recovery_notice")
        )));
    }
}
