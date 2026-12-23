use super::*;
use crate::store::is_synthetic_image_row;
use crate::store::{MessageRow, Store};
use anyhow::Result;

/// Synthetic recovery notice written after a daemon restart interrupted a turn.
/// It is not a human prompt, so retry skips it instead of resending the notice.
fn is_recovery_notice_row(row: &MessageRow) -> bool {
    row.role == "user" && row.content.starts_with("[pish 通知] 上一回合")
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
            return Err("请先清空排队消息和待生效插话".to_string());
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
                .ok_or_else(|| "没有可撤回的用户消息".to_string());
        }
        let boundary = messages.iter().rev().find(|row| {
            row.role == "user"
                && !row.is_preset
                && !is_synthetic_image_row(row)
                && !is_recovery_notice_row(row)
                && !row.content.starts_with("[Steering checkpoint]")
        });
        let Some(row) = boundary else {
            return Err("没有可撤回的用户消息".to_string());
        };
        if !is_rewindable_user_row(row) {
            return Err("当前回合是后台通知，不能撤回或重试".to_string());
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
