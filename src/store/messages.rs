use super::*;
use anyhow::Result;

impl Store {
    #[allow(dead_code)] // stable API used by tests and message writers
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
              reasoning_content, reasoning_carrier, rough_text_tokens, image_count)
             VALUES (?, ?, ?, ?, ?, ?, ?,
                     (SELECT COALESCE(MAX(seq), 0) + 1 FROM messages WHERE session_id = ?),
                     ?, ?, ?, ?, ?, ?, ?, ?, ?)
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
        })
    }

    pub async fn load_messages(&self, session_id: &str) -> Result<Vec<MessageRow>> {
        let rows = sqlx::query_as::<_, MessageRow>(
            "SELECT id, session_id, role, content, tool_calls, tool_call_id, name, seq,
                    created_at, finish_reason, tool_status, tool_duration_ms, attachments_json,
                    reasoning_content, reasoning_carrier, rough_text_tokens, image_count
             FROM messages WHERE session_id = ? AND archived = 0
             ORDER BY seq ASC, id ASC",
        )
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Rewrite a message body together with its cached rough token count, so a
    /// request budget never has to fall back to re-encoding the row.
    pub async fn update_message_content(
        &self,
        id: &str,
        content: &str,
        rough_text_tokens: usize,
    ) -> Result<()> {
        sqlx::query("UPDATE messages SET content = ?, rough_text_tokens = ? WHERE id = ?")
            .bind(content)
            .bind(rough_text_tokens as i64)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn load_message_by_id(&self, id: &str) -> Result<Option<MessageRow>> {
        let row = sqlx::query_as::<_, MessageRow>(
            "SELECT id, session_id, role, content, tool_calls, tool_call_id, name, seq,
                    created_at, finish_reason, tool_status, tool_duration_ms, attachments_json,
                    reasoning_content, reasoning_carrier, rough_text_tokens, image_count
             FROM messages WHERE id = ?",
        )
        .bind(id)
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
                    reasoning_content, reasoning_carrier, rough_text_tokens, image_count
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
                    reasoning_content, reasoning_carrier, rough_text_tokens, image_count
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

    pub async fn replace_range_with_summary(
        &self,
        session_id: &str,
        start_seq: i64,
        end_seq: i64,
        summary: &str,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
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

        tx.commit().await?;
        Ok(())
    }
}
