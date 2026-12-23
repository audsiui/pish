use super::*;
use anyhow::Result;

/// SQL predicate matching synthetic `view_image` user rows. Keep in sync with
/// `is_synthetic_image_row`; `alias` is `""` or a table prefix such as `"m."`.
pub(crate) fn not_synthetic_image_row_sql(alias: &str) -> String {
    format!(
        "NOT ({alias}role = 'user' AND ({alias}finish_reason IS 'view_image' \
         OR ({alias}finish_reason IS NULL AND {alias}attachments_json IS NOT NULL \
         AND {alias}content GLOB '[[]image attached*')))"
    )
}

impl Store {
    #[cfg(test)]
    pub async fn insert_message(
        &self,
        id: &str,
        session_id: &str,
        message: NewMessage<'_>,
    ) -> Result<MessageRow> {
        self.insert_message_with_meta(id, session_id, message, MessageMeta::default())
            .await
    }

    pub async fn insert_message_with_meta(
        &self,
        id: &str,
        session_id: &str,
        message: NewMessage<'_>,
        meta: MessageMeta,
    ) -> Result<MessageRow> {
        let created_at = now();
        let mut rough_text_tokens = crate::compress::estimate_message_rough(
            message.role,
            message.content,
            message.tool_calls,
        ) as i64;
        if let Some(reasoning) = meta.reasoning_content.as_deref() {
            rough_text_tokens = rough_text_tokens
                .saturating_add(crate::compress::estimate_tokens_rough(reasoning) as i64);
        }
        let image_count = crate::attachments::count_images(meta.attachments_json.as_deref()) as i64;
        let seq: i64 = sqlx::query_scalar(
            "INSERT INTO messages
             (id, session_id, role, content, tool_calls, tool_call_id, name, seq, created_at,
              finish_reason, tool_status, tool_duration_ms, attachments_json,
              reasoning_content, reasoning_carrier, rough_text_tokens, image_count, is_preset,
              files_json)
             VALUES (?, ?, ?, ?, ?, ?, ?,
                     (SELECT COALESCE(MAX(seq), 0) + 1 FROM messages WHERE session_id = ?),
                     ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             RETURNING seq",
        )
        .bind(id)
        .bind(session_id)
        .bind(message.role)
        .bind(message.content)
        .bind(message.tool_calls)
        .bind(message.tool_call_id)
        .bind(message.name)
        .bind(session_id)
        .bind(&created_at)
        .bind(meta.finish_reason.as_deref())
        .bind(meta.tool_status.as_deref())
        .bind(meta.tool_duration_ms)
        .bind(meta.attachments_json.as_deref())
        .bind(meta.reasoning_content.as_deref())
        .bind(meta.reasoning_carrier.map(|carrier| carrier.as_str()))
        .bind(rough_text_tokens)
        .bind(image_count)
        .bind(meta.is_preset)
        .bind(meta.files_json.as_deref())
        .fetch_one(&self.pool)
        .await?;

        Ok(MessageRow {
            id: id.to_string(),
            session_id: session_id.to_string(),
            role: message.role.to_string(),
            content: message.content.to_string(),
            tool_calls: message.tool_calls.map(ToString::to_string),
            tool_call_id: message.tool_call_id.map(ToString::to_string),
            name: message.name.map(ToString::to_string),
            seq,
            created_at,
            finish_reason: meta.finish_reason,
            tool_status: meta.tool_status,
            tool_duration_ms: meta.tool_duration_ms,
            attachments_json: meta.attachments_json,
            reasoning_content: meta.reasoning_content,
            reasoning_carrier: meta
                .reasoning_carrier
                .map(|carrier| carrier.as_str().to_string()),
            rough_text_tokens: Some(rough_text_tokens),
            image_count,
            is_preset: meta.is_preset,
            files_json: meta.files_json,
        })
    }

    pub async fn load_messages(&self, session_id: &str) -> Result<Vec<MessageRow>> {
        let rows = sqlx::query_as::<_, MessageRow>(
            "SELECT id, session_id, role, content, tool_calls, tool_call_id, name, seq,
                    created_at, finish_reason, tool_status, tool_duration_ms, attachments_json,
                    reasoning_content, reasoning_carrier, rough_text_tokens, image_count,
                    is_preset, files_json
             FROM messages WHERE session_id = ? AND archived = 0
             ORDER BY seq ASC, id ASC",
        )
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Latest active rows (including presets) for one session, oldest-first.
    pub async fn load_messages_latest(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<MessageRow>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut rows = sqlx::query_as::<_, MessageRow>(
            "SELECT id, session_id, role, content, tool_calls, tool_call_id, name, seq,
                    created_at, finish_reason, tool_status, tool_duration_ms, attachments_json,
                    reasoning_content, reasoning_carrier, rough_text_tokens, image_count,
                    is_preset, files_json
             FROM messages WHERE session_id = ? AND archived = 0
             ORDER BY seq DESC, id DESC LIMIT ?",
        )
        .bind(session_id)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;
        rows.reverse();
        Ok(rows)
    }

    /// Rewrite a message body together with its cached rough token count, so a
    /// request budget never has to fall back to re-encoding the row.
    /// Rough token makeup of active rows for a session that is not loaded in
    /// memory: `(message_count, rough_text_tokens_sum, image_count_sum)`.
    pub async fn active_message_estimates(&self, session_id: &str) -> Result<(i64, i64, i64)> {
        let row = sqlx::query_as::<_, (i64, i64, i64)>(
            "SELECT COUNT(*), COALESCE(SUM(rough_text_tokens), 0), COALESCE(SUM(image_count), 0)
             FROM messages WHERE session_id = ? AND archived = 0",
        )
        .bind(session_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(row)
    }

    /// Rewrite several message bodies in one transaction so a prune pass pays
    /// one durable commit instead of one WAL fsync per pruned tool result.
    pub async fn update_message_contents(&self, updates: &[(String, String, usize)]) -> Result<()> {
        if updates.is_empty() {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        for (id, content, rough_text_tokens) in updates {
            sqlx::query("UPDATE messages SET content = ?, rough_text_tokens = ? WHERE id = ?")
                .bind(content)
                .bind(*rough_text_tokens as i64)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Read one stored message by id, including archived rows (a search hit may
    /// itself be archived). Used to page through a long message body.
    pub async fn load_message(
        &self,
        session_id: &str,
        message_id: &str,
    ) -> Result<Option<MessageRow>> {
        let row = sqlx::query_as::<_, MessageRow>(
            "SELECT id, session_id, role, content, tool_calls, tool_call_id, name, seq,
                    created_at, finish_reason, tool_status, tool_duration_ms, attachments_json,
                    reasoning_content, reasoning_carrier, rough_text_tokens, image_count,
                    is_preset, files_json
             FROM messages
             WHERE id = ? AND session_id = ? AND archived IN (0, 1)",
        )
        .bind(message_id)
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// Read the window of stored rows around one search hit so the model can
    /// see what the match was part of. Archived (compressed-away) rows are
    /// included: the hit may itself be archived.
    pub async fn load_messages_around(
        &self,
        session_id: &str,
        anchor_id: &str,
        window: usize,
    ) -> Result<Vec<MessageRow>> {
        let anchor_seq = sqlx::query_scalar::<_, i64>(
            "SELECT seq FROM messages WHERE id = ? AND session_id = ?",
        )
        .bind(anchor_id)
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(anchor_seq) = anchor_seq else {
            return Ok(Vec::new());
        };
        let window = window.clamp(1, 20) as i64;
        let rows = sqlx::query_as::<_, MessageRow>(
            "SELECT id, session_id, role, content, tool_calls, tool_call_id, name, seq,
                    created_at, finish_reason, tool_status, tool_duration_ms, attachments_json,
                    reasoning_content, reasoning_carrier, rough_text_tokens, image_count,
                    is_preset, files_json
             FROM messages
             WHERE session_id = ? AND seq BETWEEN ? AND ? AND archived IN (0, 1)
             ORDER BY seq ASC, archived ASC, id ASC",
        )
        .bind(session_id)
        .bind(anchor_seq.saturating_sub(window))
        .bind(anchor_seq.saturating_add(window))
        .fetch_all(&self.pool)
        .await?;
        let mut seen = std::collections::HashSet::with_capacity(rows.len());
        Ok(rows
            .into_iter()
            .filter(|row| seen.insert(row.id.clone()))
            .collect())
    }

    /// Sequence numbers of the newest visible history-group starts (user or
    /// summary rows) below `before_seq`, newest first. The WebUI pages by these
    /// groups so a long tool-call chain is never split across pages.
    pub async fn load_history_group_starts(
        &self,
        session_id: &str,
        before_seq: Option<i64>,
        limit: usize,
    ) -> Result<Vec<i64>> {
        let limit = limit.max(1) as i64;
        let visible = not_synthetic_image_row_sql("");
        let rows = match before_seq {
            Some(before) => {
                let sql = format!(
                    "SELECT seq FROM messages
                 WHERE session_id = ? AND archived = 0 AND is_preset = 0
                   AND role IN ('user', 'summary') AND seq < ?
                   AND {visible}
                 ORDER BY seq DESC LIMIT ?"
                );
                sqlx::query_scalar(sqlx::AssertSqlSafe(sql.as_str()))
                    .bind(session_id)
                    .bind(before)
                    .bind(limit)
                    .fetch_all(&self.pool)
                    .await?
            }
            None => {
                let sql = format!(
                    "SELECT seq FROM messages
                 WHERE session_id = ? AND archived = 0 AND is_preset = 0
                   AND role IN ('user', 'summary')
                   AND {visible}
                 ORDER BY seq DESC LIMIT ?"
                );
                sqlx::query_scalar(sqlx::AssertSqlSafe(sql.as_str()))
                    .bind(session_id)
                    .bind(limit)
                    .fetch_all(&self.pool)
                    .await?
            }
        };
        Ok(rows)
    }

    /// Visible active rows in `[min_seq, max_seq)` ordered oldest-first.
    pub async fn load_visible_messages_range(
        &self,
        session_id: &str,
        min_seq: i64,
        max_seq: Option<i64>,
    ) -> Result<Vec<MessageRow>> {
        let rows = match max_seq {
            Some(max) => {
                sqlx::query_as::<_, MessageRow>(
                    "SELECT id, session_id, role, content, tool_calls, tool_call_id, name, seq,
                        created_at, finish_reason, tool_status, tool_duration_ms, attachments_json,
                        reasoning_content, reasoning_carrier, rough_text_tokens, image_count,
                        is_preset, files_json
                 FROM messages
                 WHERE session_id = ? AND archived = 0 AND is_preset = 0
                   AND seq >= ? AND seq < ?
                 ORDER BY seq ASC",
                )
                .bind(session_id)
                .bind(min_seq)
                .bind(max)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query_as::<_, MessageRow>(
                    "SELECT id, session_id, role, content, tool_calls, tool_call_id, name, seq,
                        created_at, finish_reason, tool_status, tool_duration_ms, attachments_json,
                        reasoning_content, reasoning_carrier, rough_text_tokens, image_count,
                        is_preset, files_json
                 FROM messages
                 WHERE session_id = ? AND archived = 0 AND is_preset = 0 AND seq >= ?
                 ORDER BY seq ASC",
                )
                .bind(session_id)
                .bind(min_seq)
                .fetch_all(&self.pool)
                .await?
            }
        };
        Ok(rows)
    }

    /// Latest visible active rows below `before_seq`, returned oldest-first.
    pub async fn load_visible_messages_before(
        &self,
        session_id: &str,
        before_seq: Option<i64>,
        limit: usize,
    ) -> Result<Vec<MessageRow>> {
        let limit = limit.max(1) as i64;
        let mut rows = match before_seq {
            Some(before) => {
                sqlx::query_as::<_, MessageRow>(
                    "SELECT id, session_id, role, content, tool_calls, tool_call_id, name, seq,
                        created_at, finish_reason, tool_status, tool_duration_ms, attachments_json,
                        reasoning_content, reasoning_carrier, rough_text_tokens, image_count,
                        is_preset, files_json
                 FROM messages
                 WHERE session_id = ? AND archived = 0 AND is_preset = 0 AND seq < ?
                 ORDER BY seq DESC LIMIT ?",
                )
                .bind(session_id)
                .bind(before)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query_as::<_, MessageRow>(
                    "SELECT id, session_id, role, content, tool_calls, tool_call_id, name, seq,
                        created_at, finish_reason, tool_status, tool_duration_ms, attachments_json,
                        reasoning_content, reasoning_carrier, rough_text_tokens, image_count,
                        is_preset, files_json
                 FROM messages
                 WHERE session_id = ? AND archived = 0 AND is_preset = 0
                 ORDER BY seq DESC LIMIT ?",
                )
                .bind(session_id)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
            }
        };
        rows.reverse();
        Ok(rows)
    }

    /// Attach files to the latest assistant row created after the current
    /// turn's last user row. Returns false when that row does not exist.
    pub async fn append_files_to_current_assistant(
        &self,
        session_id: &str,
        files_json: &str,
    ) -> Result<bool> {
        let row: Option<(String, Option<String>)> = sqlx::query_as(
            "SELECT id, files_json FROM messages
             WHERE session_id = ? AND role = 'assistant' AND archived = 0
               AND seq > COALESCE((
                   SELECT MAX(seq) FROM messages
                   WHERE session_id = ? AND role = 'user' AND archived = 0
               ), 0)
             ORDER BY seq DESC, id DESC LIMIT 1",
        )
        .bind(session_id)
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some((id, existing)) = row else {
            return Ok(false);
        };
        let merged = crate::attachments::merge_stored_files(existing.as_deref(), Some(files_json));
        sqlx::query("UPDATE messages SET files_json = ? WHERE id = ?")
            .bind(merged)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(true)
    }

    pub async fn has_visible_messages_before(&self, session_id: &str, seq: i64) -> Result<bool> {
        let visible = not_synthetic_image_row_sql("");
        let sql = format!(
            "SELECT 1 FROM messages
             WHERE session_id = ? AND archived = 0 AND is_preset = 0 AND seq < ?
               AND {visible}
             LIMIT 1"
        );
        let found: Option<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(session_id)
            .bind(seq)
            .fetch_optional(&self.pool)
            .await?;
        Ok(found.is_some())
    }

    /// Older active rows for history pagination; returned oldest-first.
    pub async fn load_messages_before(
        &self,
        session_id: &str,
        before_seq: i64,
        limit: usize,
    ) -> Result<Vec<MessageRow>> {
        let mut rows = sqlx::query_as::<_, MessageRow>(
            "SELECT id, session_id, role, content, tool_calls, tool_call_id, name, seq,
                    created_at, finish_reason, tool_status, tool_duration_ms, attachments_json,
                    reasoning_content, reasoning_carrier, rough_text_tokens, image_count,
                    is_preset, files_json
             FROM messages
             WHERE session_id = ? AND archived = 0 AND seq < ?
             ORDER BY seq DESC LIMIT ?",
        )
        .bind(session_id)
        .bind(before_seq)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;
        rows.reverse();
        Ok(rows)
    }

    /// Search stored messages. Exact terms first, then the trigram substring
    /// index for queries with no short tokens, then an any-term retry for a
    /// paraphrased query, and finally the LIKE scan for CJK and FTS failures.
    pub async fn update_system_prompt(&self, id: &str, system_prompt: &str) -> Result<()> {
        sqlx::query("UPDATE sessions SET system_prompt = ?, updated_at = ? WHERE id = ?")
            .bind(system_prompt)
            .bind(now())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    #[cfg(test)]
    pub async fn replace_range_with_summary(
        &self,
        session_id: &str,
        start_seq: i64,
        end_seq: i64,
        summary: &str,
    ) -> Result<()> {
        self.replace_range_with_summary_and_restate(session_id, start_seq, end_seq, summary, None)
            .await
    }

    /// Archive the summarized range, insert the summary, and (optionally)
    /// re-append the active user request in one transaction. Doing all three
    /// together means a failed restate can never archive the user's current
    /// request out of the active prompt.
    pub async fn replace_range_with_summary_and_restate(
        &self,
        session_id: &str,
        start_seq: i64,
        end_seq: i64,
        summary: &str,
        restated_user: Option<(&str, Option<&str>, Option<&str>)>,
    ) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        // Keep the original rows for FTS/session search; they leave only the
        // active prompt. The active-row partial unique index lets the summary
        // share the archived range's first seq.
        sqlx::query(
            "UPDATE messages SET archived = 1
             WHERE session_id = ? AND seq >= ? AND seq < ? AND archived = 0",
        )
        .bind(session_id)
        .bind(start_seq)
        .bind(end_seq)
        .execute(&mut *tx)
        .await?;

        let id = uuid::Uuid::new_v4().to_string();
        let created_at = now();
        let rough_text_tokens =
            crate::compress::estimate_message_rough("summary", summary, None) as i64;
        sqlx::query(
            "INSERT INTO messages
             (id, session_id, role, content, seq, created_at, rough_text_tokens, image_count)
             VALUES (?, ?, 'summary', ?, ?, ?, ?, 0)",
        )
        .bind(&id)
        .bind(session_id)
        .bind(summary)
        .bind(start_seq)
        .bind(&created_at)
        .bind(rough_text_tokens)
        .execute(&mut *tx)
        .await?;

        if let Some((content, attachments_json, files_json)) = restated_user {
            let id = uuid::Uuid::new_v4().to_string();
            let created_at = now();
            let rough_text_tokens =
                crate::compress::estimate_message_rough("user", content, None) as i64;
            let image_count = crate::attachments::count_images(attachments_json) as i64;
            sqlx::query(
                "INSERT INTO messages
                 (id, session_id, role, content, seq, created_at, attachments_json,
                  rough_text_tokens, image_count, files_json)
                 VALUES (?, ?, 'user', ?,
                         (SELECT COALESCE(MAX(seq), 0) + 1 FROM messages WHERE session_id = ?),
                         ?, ?, ?, ?, ?)",
            )
            .bind(&id)
            .bind(session_id)
            .bind(content)
            .bind(session_id)
            .bind(&created_at)
            .bind(attachments_json)
            .bind(rough_text_tokens)
            .bind(image_count)
            .bind(files_json)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok(())
    }

    /// Remove every active row from `from_seq` onward from the prompt while
    /// keeping it for search/audit (`archived = 1`), like a compaction archive.
    /// Returns the archived row ids so a failed re-send can restore them.
    pub async fn archive_active_messages_from(
        &self,
        session_id: &str,
        from_seq: i64,
    ) -> Result<Vec<String>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM messages
             WHERE session_id = ? AND archived = 0 AND seq >= ?
             ORDER BY seq ASC, id ASC",
        )
        .bind(session_id)
        .bind(from_seq)
        .fetch_all(&mut *tx)
        .await?;
        if !ids.is_empty() {
            sqlx::query(
                "UPDATE messages SET archived = 1
                 WHERE session_id = ? AND archived = 0 AND seq >= ?",
            )
            .bind(session_id)
            .bind(from_seq)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(ids)
    }

    /// Undo [`Store::archive_active_messages_from`] when a follow-up send was
    /// refused before any turn row was written.
    pub async fn restore_archived_messages(&self, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        for id in ids {
            sqlx::query("UPDATE messages SET archived = 0 WHERE id = ? AND archived = 1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
