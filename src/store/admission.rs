use super::*;
use anyhow::Result;

impl Store {
    pub async fn enqueue_admission(
        &self,
        submit: SubmitAdmission<'_>,
    ) -> Result<(AdmissionRow, bool)> {
        // Take the write lock before the read: with more than one pooled
        // connection, a concurrent commit between the SELECT and the INSERT
        // would surface SQLITE_BUSY_SNAPSHOT, which busy_timeout cannot retry.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let existing = sqlx::query_as::<_, AdmissionRow>(
            "SELECT id, session_id, submission_id, seq, status, text, origin, kind, delivery,
                    images_json, files_json, turn_id, created_at, started_at, finished_at, error,
                    exit_reason, prompt_tokens, completion_tokens, cached_tokens, reasoning_tokens,
                    estimated_cost_usd
             FROM turn_admissions WHERE session_id = ? AND submission_id = ?",
        )
        .bind(submit.session_id)
        .bind(submit.submission_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(row) = existing {
            tx.commit().await?;
            return Ok((row, false));
        }

        let timestamp = now();
        let seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM turn_admissions WHERE session_id = ?",
        )
        .bind(submit.session_id)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO turn_admissions
             (id, session_id, submission_id, seq, status, text, origin, kind, delivery,
              images_json, files_json, created_at)
             VALUES (?, ?, ?, ?, 'queued', ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(submit.id)
        .bind(submit.session_id)
        .bind(submit.submission_id)
        .bind(seq)
        .bind(submit.text)
        .bind(submit.origin)
        .bind(submit.kind)
        .bind(submit.delivery)
        .bind(submit.images_json)
        .bind(submit.files_json)
        .bind(&timestamp)
        .execute(&mut *tx)
        .await?;
        let row = sqlx::query_as::<_, AdmissionRow>(
            "SELECT id, session_id, submission_id, seq, status, text, origin, kind, delivery,
                    images_json, files_json, turn_id, created_at, started_at, finished_at, error,
                    exit_reason, prompt_tokens, completion_tokens, cached_tokens, reasoning_tokens,
                    estimated_cost_usd
             FROM turn_admissions WHERE id = ?",
        )
        .bind(submit.id)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((row, true))
    }

    /// Record that a queued admission fell back to the normal turn queue
    /// instead of steering the running turn.
    pub async fn update_admission_delivery(&self, id: &str, delivery: &str) -> Result<()> {
        sqlx::query("UPDATE turn_admissions SET delivery = ? WHERE id = ? AND status = 'queued'")
            .bind(delivery)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Whether any message row (including archived history) references this
    /// content-addressed image.
    pub(crate) async fn image_hash_referenced(
        &self,
        session_id: &str,
        sha256: &str,
    ) -> Result<bool> {
        let pattern = format!("%{sha256}%");
        let found: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM messages
             WHERE session_id = ? AND attachments_json LIKE ? LIMIT 1",
        )
        .bind(session_id)
        .bind(pattern)
        .fetch_optional(&self.pool)
        .await?;
        Ok(found.is_some())
    }

    pub async fn mark_admission_started(&self, id: &str, turn_id: &str) -> Result<()> {
        sqlx::query(
            "UPDATE turn_admissions SET status = 'started', turn_id = ?, started_at = ?
             WHERE id = ? AND status = 'queued'",
        )
        .bind(turn_id)
        .bind(now())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Commit the durable end of a turn in one transaction: admission status,
    /// session exit reason, and the active-turn marker owned by this turn.
    pub async fn finalize_turn_tx(
        &self,
        session_id: &str,
        turn_id: &str,
        admission_id: Option<&str>,
        admission_status: Option<AdmissionStatus>,
        exit_reason: &str,
        error: Option<&str>,
    ) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let timestamp = now();
        if let (Some(id), Some(status)) = (admission_id, admission_status) {
            sqlx::query(
                "UPDATE turn_admissions SET status = ?, finished_at = ?, exit_reason = ?, error = ?
                 WHERE id = ? AND status IN ('queued', 'started')",
            )
            .bind(status.as_str())
            .bind(&timestamp)
            .bind(exit_reason)
            .bind(error)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
        // Admission-backed turns may only write the session exit fields while
        // the session still points at them. A stale finisher arriving after a
        // newer turn took over (or completed) must not overwrite that state.
        // Turns without an admission (subagents) are not tracked by active_turn,
        // so they may only write while the session has no active turn at all.
        let admission_backed = i64::from(admission_id.is_some());
        sqlx::query(
            "UPDATE sessions SET last_exit_reason = ?, last_error = ?, updated_at = ?
             WHERE id = ? AND (active_turn = ? OR (? = 0 AND active_turn IS NULL))",
        )
        .bind(exit_reason)
        .bind(error)
        .bind(&timestamp)
        .bind(session_id)
        .bind(turn_id)
        .bind(admission_backed)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE sessions SET active_turn = NULL, interrupted_at = NULL, updated_at = ?
             WHERE id = ? AND active_turn = ?",
        )
        .bind(&timestamp)
        .bind(session_id)
        .bind(turn_id)
        .execute(&mut *tx)
        .await?;
        if matches!(admission_status, Some(AdmissionStatus::Completed))
            && let Some(admission_id) = admission_id
        {
            let submission_id: Option<String> =
                sqlx::query_scalar("SELECT submission_id FROM turn_admissions WHERE id = ?")
                    .bind(admission_id)
                    .fetch_optional(&mut *tx)
                    .await?;
            if let Some(submission_id) = submission_id.as_deref() {
                super::subagent::mark_subagent_deliveries_for_submission_tx(&mut tx, submission_id)
                    .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn finish_admission(
        &self,
        id: &str,
        status: AdmissionStatus,
        exit_reason: &str,
        error: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE turn_admissions SET status = ?, finished_at = ?, exit_reason = ?, error = ?
             WHERE id = ? AND status IN ('queued', 'started')",
        )
        .bind(status.as_str())
        .bind(now())
        .bind(exit_reason)
        .bind(error)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn admission_by_submission(
        &self,
        session_id: &str,
        submission_id: &str,
    ) -> Result<Option<AdmissionRow>> {
        let row = sqlx::query_as::<_, AdmissionRow>(
            "SELECT id, session_id, submission_id, seq, status, text, origin, kind, delivery,
                    images_json, files_json, turn_id, created_at, started_at, finished_at, error,
                    exit_reason, prompt_tokens, completion_tokens, cached_tokens, reasoning_tokens,
                    estimated_cost_usd
             FROM turn_admissions WHERE session_id = ? AND submission_id = ?",
        )
        .bind(session_id)
        .bind(submission_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    #[cfg(test)]
    pub async fn get_admission(&self, id: &str) -> Result<Option<AdmissionRow>> {
        let row = sqlx::query_as::<_, AdmissionRow>(
            "SELECT id, session_id, submission_id, seq, status, text, origin, kind, delivery,
                    images_json, files_json, turn_id, created_at, started_at, finished_at, error,
                    exit_reason, prompt_tokens, completion_tokens, cached_tokens, reasoning_tokens,
                    estimated_cost_usd
             FROM turn_admissions WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    #[cfg(test)]
    pub async fn queued_admissions(&self, session_id: &str) -> Result<Vec<AdmissionRow>> {
        let rows = sqlx::query_as::<_, AdmissionRow>(
            "SELECT id, session_id, submission_id, seq, status, text, origin, kind, delivery,
                    images_json, files_json, turn_id, created_at, started_at, finished_at, error,
                    exit_reason, prompt_tokens, completion_tokens, cached_tokens, reasoning_tokens,
                    estimated_cost_usd
             FROM turn_admissions
             WHERE session_id = ? AND status = 'queued' ORDER BY seq",
        )
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Insert a steered message row and close its inbox admission in one
    /// transaction, so a crash can neither lose the correction nor deliver it
    /// twice on restart.
    #[expect(
        clippy::too_many_arguments,
        reason = "internal write helper; grouping the ids and message fields into a struct would only rename the same values"
    )]
    pub async fn deliver_steer_message(
        &self,
        id: &str,
        checkpoint_id: Option<&str>,
        admission_id: &str,
        session_id: &str,
        turn_id: &str,
        message: NewMessage<'_>,
        meta: MessageMeta,
    ) -> Result<Option<(Option<MessageRow>, MessageRow)>> {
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
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let mut checkpoint = None;
        if let Some(checkpoint_id) = checkpoint_id {
            let seq: i64 = sqlx::query_scalar(
                "INSERT INTO messages
                 (id, session_id, role, content, seq, created_at, finish_reason,
                  rough_text_tokens, image_count, is_preset)
                 VALUES (?, ?, 'assistant', '[Steering checkpoint]',
                         (SELECT COALESCE(MAX(seq), 0) + 1 FROM messages WHERE session_id = ?),
                         ?, 'steering', ?, 0, 0)
                 RETURNING seq",
            )
            .bind(checkpoint_id)
            .bind(session_id)
            .bind(session_id)
            .bind(&created_at)
            .bind(crate::compress::estimate_message_rough(
                "assistant",
                "[Steering checkpoint]",
                None,
            ) as i64)
            .fetch_one(&mut *tx)
            .await?;
            checkpoint = Some(MessageRow {
                id: checkpoint_id.to_string(),
                session_id: session_id.to_string(),
                role: "assistant".to_string(),
                content: "[Steering checkpoint]".to_string(),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                seq,
                created_at: created_at.clone(),
                finish_reason: Some("steering".to_string()),
                tool_status: None,
                tool_duration_ms: None,
                attachments_json: None,
                reasoning_content: None,
                reasoning_carrier: None,
                rough_text_tokens: Some(crate::compress::estimate_message_rough(
                    "assistant",
                    "[Steering checkpoint]",
                    None,
                ) as i64),
                image_count: 0,
                is_preset: false,
                files_json: None,
            });
        }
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
        .fetch_one(&mut *tx)
        .await?;
        let updated = sqlx::query(
            "UPDATE turn_admissions
             SET status = 'completed', exit_reason = 'steered', turn_id = ?, finished_at = ?,
                 error = NULL
             WHERE id = ? AND session_id = ? AND status = 'queued' AND delivery = 'steer'",
        )
        .bind(turn_id)
        .bind(&created_at)
        .bind(admission_id)
        .bind(session_id)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            // The user cancelled (or another path closed) this admission just
            // before delivery; drop the message row with the rolled-back tx.
            tx.rollback().await?;
            return Ok(None);
        }
        let submission_id: Option<String> =
            sqlx::query_scalar("SELECT submission_id FROM turn_admissions WHERE id = ?")
                .bind(admission_id)
                .fetch_optional(&mut *tx)
                .await?;
        if let Some(submission_id) = submission_id.as_deref() {
            super::subagent::mark_subagent_deliveries_for_submission_tx(&mut tx, submission_id)
                .await?;
        }
        tx.commit().await?;
        Ok(Some((
            checkpoint,
            MessageRow {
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
            },
        )))
    }

    pub async fn cancel_admission(&self, id: &str, error: &str) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE turn_admissions SET status = 'cancelled', finished_at = ?, error = ?
             WHERE id = ? AND status = 'queued'",
        )
        .bind(now())
        .bind(error)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn cancel_queued_admissions(&self, session_id: &str, error: &str) -> Result<usize> {
        let result = sqlx::query(
            "UPDATE turn_admissions SET status = 'cancelled', finished_at = ?, error = ?
             WHERE session_id = ? AND status = 'queued'",
        )
        .bind(now())
        .bind(error)
        .bind(session_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() as usize)
    }
}
