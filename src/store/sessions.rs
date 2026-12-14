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

    pub async fn create_session_with_kind(
        &self,
        id: &str,
        title: &str,
        model: &str,
        system_prompt: &str,
        kind: &str,
    ) -> Result<()> {
        let now = now();
        sqlx::query(
            "INSERT INTO sessions
             (id, title, model, system_prompt, kind, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(title)
        .bind(model)
        .bind(system_prompt)
        .bind(kind)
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
            "SELECT id, title, model, system_prompt, kind, created_at, updated_at,
                    prompt_tokens, completion_tokens, total_tokens, active_turn, interrupted_at,
                    cached_tokens, reasoning_tokens, estimated_cost_usd, last_exit_reason,
                    last_error, queue_paused, compression_failures, compression_cooldown_until,
                    compression_ineffective, compression_verdict_pending, compression_last_error,
                    reasoning_effort, usage_anchor_json,
                    COALESCE((SELECT MAX(seq) FROM messages
                              WHERE session_id = sessions.id AND archived = 0), 0) AS last_seq
             FROM sessions WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// Newest sessions for the picker. `include_cron` is off by default: a
    /// periodic job would otherwise push every real conversation out of the
    /// list. The `system_prompt` column is intentionally not read here — a
    /// summary row never needs it, and it is by far the largest column.
    pub async fn list_sessions(&self, limit: i64, include_cron: bool) -> Result<Vec<SessionRow>> {
        let rows = sqlx::query_as::<_, SessionRow>(
            "SELECT id, title, model, '' AS system_prompt, kind, created_at, updated_at,
                    prompt_tokens, completion_tokens, total_tokens, active_turn, interrupted_at,
                    cached_tokens, reasoning_tokens, estimated_cost_usd, last_exit_reason,
                    last_error, queue_paused, compression_failures, compression_cooldown_until,
                    compression_ineffective, compression_verdict_pending, compression_last_error,
                    reasoning_effort, usage_anchor_json,
                    COALESCE((SELECT MAX(seq) FROM messages
                              WHERE session_id = sessions.id AND archived = 0), 0) AS last_seq
             FROM sessions
             WHERE kind <> 'subagent' AND (? = 1 OR kind <> 'cron')
             ORDER BY updated_at DESC LIMIT ?",
        )
        .bind(i64::from(include_cron))
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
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

    pub async fn touch_session(&self, id: &str) -> Result<()> {
        sqlx::query("UPDATE sessions SET updated_at = ? WHERE id = ?")
            .bind(now())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    #[allow(dead_code)] // stable API used by message writers and tests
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
