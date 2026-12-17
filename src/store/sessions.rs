use super::*;
use anyhow::Result;

impl Store {
    #[cfg(test)]
    pub async fn create_session(
        &self,
        id: &str,
        title: &str,
        model: &str,
        system_prompt: &str,
    ) -> Result<()> {
        self.create_session_with_kind(id, title, model, system_prompt, "user")
            .await
    }

    #[cfg(test)]
    pub async fn create_session_with_kind(
        &self,
        id: &str,
        title: &str,
        model: &str,
        system_prompt: &str,
        kind: &str,
    ) -> Result<()> {
        self.create_session_with_kind_channel(id, title, model, system_prompt, kind, "")
            .await
    }

    pub async fn create_session_with_kind_channel(
        &self,
        id: &str,
        title: &str,
        model: &str,
        system_prompt: &str,
        kind: &str,
        channel: &str,
    ) -> Result<()> {
        let now = now();
        sqlx::query(
            "INSERT INTO sessions
             (id, title, model, system_prompt, kind, channel, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(title)
        .bind(model)
        .bind(system_prompt)
        .bind(kind)
        .bind(channel)
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Persist the workspace and toolset a session was created with. `None`
    /// keeps the column `NULL`, meaning "inherit the manager defaults".
    pub async fn set_session_runtime(
        &self,
        id: &str,
        workspace: Option<&str>,
        toolsets_json: Option<&str>,
    ) -> Result<()> {
        sqlx::query("UPDATE sessions SET workspace = ?, toolsets_json = ? WHERE id = ?")
            .bind(workspace)
            .bind(toolsets_json)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The persisted runtime of one session; `None` when the row is gone.
    pub async fn session_runtime(&self, id: &str) -> Result<Option<SessionRuntimeRow>> {
        let row = sqlx::query_as::<_, SessionRuntimeRow>(
            "SELECT workspace, toolsets_json FROM sessions WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    pub async fn get_session(&self, id: &str) -> Result<Option<SessionRow>> {
        let row = sqlx::query_as::<_, SessionRow>(
            "SELECT id, title, model, system_prompt, kind, channel, created_at, updated_at,
                    prompt_tokens, completion_tokens, total_tokens, active_turn, interrupted_at,
                    cached_tokens, reasoning_tokens, estimated_cost_usd, last_exit_reason,
                    last_error, queue_paused, compression_failures, compression_cooldown_until,
                    compression_ineffective, compression_verdict_pending, compression_last_error,
                    reasoning_effort, usage_anchor_json,
                    COALESCE((SELECT MAX(seq) FROM messages
                              WHERE session_id = sessions.id AND archived = 0), 0) AS last_seq,
                    cron_job_id, cron_run_id, review_last_summary
             FROM sessions WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// Newest sessions for the picker. The `system_prompt` column is
    /// intentionally not read here: a summary row never needs it, and it is by
    /// far the largest column.
    pub async fn list_sessions(
        &self,
        limit: i64,
        scope: SessionListScope,
    ) -> Result<Vec<SessionRow>> {
        let rows = sqlx::query_as::<_, SessionRow>(
            "SELECT id, title, model, '' AS system_prompt, kind, channel, created_at, updated_at,
                    prompt_tokens, completion_tokens, total_tokens, active_turn, interrupted_at,
                    cached_tokens, reasoning_tokens, estimated_cost_usd, last_exit_reason,
                    last_error, queue_paused, compression_failures, compression_cooldown_until,
                    compression_ineffective, compression_verdict_pending, compression_last_error,
                    reasoning_effort, usage_anchor_json,
                    COALESCE((SELECT MAX(seq) FROM messages
                              WHERE session_id = sessions.id AND archived = 0), 0) AS last_seq,
                    cron_job_id, cron_run_id, review_last_summary
             FROM sessions
             WHERE kind <> 'subagent' AND (? = 1 OR kind <> 'cron')
             ORDER BY updated_at DESC LIMIT ?",
        )
        .bind(match scope {
            SessionListScope::HideCron => 0i64,
            SessionListScope::IncludeCron => 1i64,
        })
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// One page of channel conversations with a bounded preview, in a single
    /// SQL query. Callers request `limit + 1` rows to detect `has_more` without
    /// a second `COUNT(*)` query.
    pub async fn list_conversation_summaries(
        &self,
        limit: i64,
        offset: i64,
        channel: &str,
    ) -> Result<Vec<ConversationSummaryRow>> {
        let visible = super::messages::not_synthetic_image_row_sql("m.");
        let sql = format!(
            "SELECT s.id, s.title, s.model, s.created_at, s.updated_at, s.active_turn,
                    COALESCE((
                        SELECT substr(m.content, 1, 1000)
                        FROM messages m
                        WHERE m.session_id = s.id AND m.archived = 0 AND m.is_preset = 0
                          AND m.role IN ('user', 'assistant')
                          AND {visible}
                        ORDER BY m.seq DESC
                        LIMIT 1
                    ), '') AS preview
             FROM sessions s
             WHERE s.kind <> 'subagent' AND s.kind <> 'cron' AND s.channel = ?
             ORDER BY s.updated_at DESC, s.id DESC
             LIMIT ? OFFSET ?"
        );
        let rows = sqlx::query_as::<_, ConversationSummaryRow>(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(channel)
            .bind(limit.max(1))
            .bind(offset.max(0))
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    pub async fn list_sessions_for_channel(
        &self,
        limit: i64,
        scope: SessionListScope,
        channel: &str,
    ) -> Result<Vec<SessionRow>> {
        let rows = sqlx::query_as::<_, SessionRow>(
            "SELECT id, title, model, '' AS system_prompt, kind, channel, created_at, updated_at,
                    prompt_tokens, completion_tokens, total_tokens, active_turn, interrupted_at,
                    cached_tokens, reasoning_tokens, estimated_cost_usd, last_exit_reason,
                    last_error, queue_paused, compression_failures, compression_cooldown_until,
                    compression_ineffective, compression_verdict_pending, compression_last_error,
                    reasoning_effort, usage_anchor_json,
                    COALESCE((SELECT MAX(seq) FROM messages
                              WHERE session_id = sessions.id AND archived = 0), 0) AS last_seq,
                    cron_job_id, cron_run_id, review_last_summary
             FROM sessions
             WHERE kind <> 'subagent' AND (? = 1 OR kind <> 'cron') AND channel = ?
             ORDER BY updated_at DESC LIMIT ?",
        )
        .bind(match scope {
            SessionListScope::HideCron => 0i64,
            SessionListScope::IncludeCron => 1i64,
        })
        .bind(channel)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    pub async fn set_session_cron_meta(
        &self,
        id: &str,
        cron_job_id: &str,
        cron_run_id: &str,
    ) -> Result<()> {
        sqlx::query("UPDATE sessions SET cron_job_id = ?, cron_run_id = ? WHERE id = ?")
            .bind(cron_job_id)
            .bind(cron_run_id)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn session_channel(&self, id: &str) -> Result<Option<String>> {
        let channel: Option<String> =
            sqlx::query_scalar("SELECT channel FROM sessions WHERE id = ?")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(channel)
    }

    pub async fn session_kind(&self, id: &str) -> Result<Option<String>> {
        let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM sessions WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(kind)
    }

    /// Authorization surface check: `(channel, kind)` without reading the
    /// large `system_prompt` column or running the last-seq subquery.
    pub async fn session_surface(&self, id: &str) -> Result<Option<(String, String)>> {
        let row: Option<(String, String)> =
            sqlx::query_as("SELECT channel, kind FROM sessions WHERE id = ?")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row)
    }

    pub async fn last_message_preview(&self, session_id: &str) -> Result<String> {
        let visible = super::messages::not_synthetic_image_row_sql("");
        let sql = format!(
            "SELECT substr(content, 1, 1000) FROM messages
             WHERE session_id = ? AND archived = 0 AND is_preset = 0
               AND role IN ('user', 'assistant')
               AND {visible}
             ORDER BY seq DESC, id DESC LIMIT 1"
        );
        let content: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(session_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(content.unwrap_or_default())
    }

    /// Sessions created by one cron job, oldest first.
    pub async fn cron_session_ids_for_job(&self, job_id: &str) -> Result<Vec<String>> {
        let ids = sqlx::query_scalar(
            "SELECT id FROM sessions
             WHERE kind = 'cron' AND cron_job_id = ?
             ORDER BY created_at ASC, id ASC",
        )
        .bind(job_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(ids)
    }

    /// Cron session ids beyond the retention window, oldest first.
    pub async fn cron_session_ids_beyond(&self, keep: i64) -> Result<Vec<String>> {
        let ids = sqlx::query_scalar(
            "SELECT id FROM sessions WHERE kind = 'cron'
             ORDER BY updated_at DESC, id DESC LIMIT -1 OFFSET ?",
        )
        .bind(keep.max(0))
        .fetch_all(&self.pool)
        .await?;
        Ok(ids)
    }

    pub async fn session_exists(&self, id: &str) -> Result<bool> {
        let found: Option<i64> = sqlx::query_scalar("SELECT 1 FROM sessions WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(found.is_some())
    }

    pub async fn session_count(&self) -> Result<i64> {
        let count = sqlx::query_scalar("SELECT COUNT(*) FROM sessions")
            .fetch_one(&self.pool)
            .await?;
        Ok(count)
    }

    pub async fn set_compression_state(
        &self,
        session_id: &str,
        failures: u32,
        cooldown_until: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE sessions SET compression_failures = ?, compression_cooldown_until = ?,
                updated_at = ? WHERE id = ?",
        )
        .bind(failures as i64)
        .bind(cooldown_until)
        .bind(now())
        .bind(session_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn set_compression_quality(
        &self,
        session_id: &str,
        ineffective: u32,
        verdict_pending: bool,
        last_error: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE sessions SET compression_ineffective = ?, compression_verdict_pending = ?,
                compression_last_error = ?, updated_at = ? WHERE id = ?",
        )
        .bind(ineffective as i64)
        .bind(if verdict_pending { 1i64 } else { 0i64 })
        .bind(last_error)
        .bind(now())
        .bind(session_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn set_session_exit(
        &self,
        session_id: &str,
        exit_reason: &str,
        error: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE sessions SET last_exit_reason = ?, last_error = ?, updated_at = ? WHERE id = ?",
        )
        .bind(exit_reason)
        .bind(error)
        .bind(now())
        .bind(session_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn update_title(&self, id: &str, title: &str) -> Result<()> {
        sqlx::query("UPDATE sessions SET title = ?, updated_at = ? WHERE id = ?")
            .bind(title)
            .bind(now())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn update_reasoning_effort(&self, id: &str, level: Option<&str>) -> Result<()> {
        sqlx::query("UPDATE sessions SET reasoning_effort = ?, updated_at = ? WHERE id = ?")
            .bind(level)
            .bind(now())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn update_model(&self, id: &str, model: &str) -> Result<()> {
        sqlx::query("UPDATE sessions SET model = ?, updated_at = ? WHERE id = ?")
            .bind(model)
            .bind(now())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Persist the most recent background-review summary. `updated_at` is
    /// intentionally untouched: a review is not a conversation activity.
    pub async fn set_review_summary(&self, id: &str, summary: &str) -> Result<()> {
        sqlx::query("UPDATE sessions SET review_last_summary = ? WHERE id = ?")
            .bind(summary)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn touch_session(&self, id: &str) -> Result<()> {
        sqlx::query("UPDATE sessions SET updated_at = ? WHERE id = ?")
            .bind(now())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn delete_session(&self, id: &str) -> Result<()> {
        sqlx::query("DELETE FROM sessions WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Delete one parent session and its delegated child sessions as one
    /// transaction.
    ///
    /// Children go first so `subagent_runs.child_session_id` cascades while the
    /// delegation still exists; deleting the parent then cascades the
    /// delegation. A failure rolls the whole tree back instead of leaving half
    /// of it behind with a dangling child process.
    pub async fn delete_session_tree(&self, parent_id: &str, child_ids: &[String]) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        for child_id in child_ids {
            sqlx::query("DELETE FROM sessions WHERE id = ?")
                .bind(child_id)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("DELETE FROM sessions WHERE id = ?")
            .bind(parent_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}
