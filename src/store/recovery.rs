use super::*;
use anyhow::Result;

impl Store {
    pub async fn set_active_turn(&self, id: &str, turn: Option<&str>) -> Result<()> {
        sqlx::query(
            "UPDATE sessions SET active_turn = ?, interrupted_at = NULL, updated_at = ?
             WHERE id = ?",
        )
        .bind(turn)
        .bind(now())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Clear the active-turn marker only when it still names `turn_id`, so a
    /// late cleanup cannot erase a newer turn's marker.
    pub async fn clear_active_turn_if_matches(&self, id: &str, turn_id: &str) -> Result<()> {
        sqlx::query(
            "UPDATE sessions SET active_turn = NULL, interrupted_at = NULL, updated_at = ?
             WHERE id = ? AND active_turn = ?",
        )
        .bind(now())
        .bind(id)
        .bind(turn_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn clear_interrupted(&self, id: &str) -> Result<()> {
        sqlx::query("UPDATE sessions SET interrupted_at = NULL, updated_at = ? WHERE id = ?")
            .bind(now())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn recover_turn_runtime(&self) -> Result<RecoveryReport> {
        let mut tx = self.pool.begin().await?;
        let started: Vec<(String, String)> =
            sqlx::query_as("SELECT id, session_id FROM turn_admissions WHERE status = 'started'")
                .fetch_all(&mut *tx)
                .await?;
        let timestamp = now();
        sqlx::query(
            "UPDATE turn_admissions SET status = ?, finished_at = ?, error = ?
             WHERE status = ?",
        )
        .bind(AdmissionStatus::Unknown.as_str())
        .bind(&timestamp)
        .bind("daemon restarted before turn completed")
        .bind(AdmissionStatus::Started.as_str())
        .execute(&mut *tx)
        .await?;

        let mut paused_sessions = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (_, session_id) in &started {
            if !seen.insert(session_id.clone()) {
                continue;
            }
            let seq: i64 = sqlx::query_scalar(
                "SELECT COALESCE(MAX(seq), 0) + 1 FROM messages WHERE session_id = ?",
            )
            .bind(session_id)
            .fetch_one(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO messages
                 (id, session_id, role, content, seq, created_at, finish_reason)
                 VALUES (?, ?, 'user', ?, ?, ?, ?)",
            )
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(session_id)
            .bind(RECOVERY_NOTICE)
            .bind(seq)
            .bind(&timestamp)
            .bind("recovery_notice")
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE sessions SET queue_paused = 1, active_turn = NULL,
                    interrupted_at = ?, updated_at = ?
                 WHERE id = ?",
            )
            .bind(&timestamp)
            .bind(&timestamp)
            .bind(session_id)
            .execute(&mut *tx)
            .await?;
            paused_sessions.push(session_id.clone());
        }

        // A single daemon owns every lease; anything left is from the old process.
        sqlx::query("DELETE FROM session_turn_leases")
            .execute(&mut *tx)
            .await?;

        // Every started turn was paused above. Any remaining active_turn is a
        // leftover from a turn that finalized its admission but crashed before
        // clearing the session marker; it would otherwise show as running
        // forever and block rewind.
        let stale_active = sqlx::query(
            "UPDATE sessions SET active_turn = NULL, updated_at = ? WHERE active_turn IS NOT NULL",
        )
        .bind(&timestamp)
        .execute(&mut *tx)
        .await?
        .rows_affected();

        let queued = sqlx::query_as::<_, AdmissionRow>(
            "SELECT id, session_id, submission_id, seq, status, text, origin, kind, delivery,
                    images_json, files_json, turn_id, created_at, started_at, finished_at, error,
                    exit_reason, prompt_tokens, completion_tokens, cached_tokens, reasoning_tokens,
                    estimated_cost_usd
             FROM turn_admissions WHERE status = ? ORDER BY session_id, seq",
        )
        .bind(AdmissionStatus::Queued.as_str())
        .fetch_all(&mut *tx)
        .await?;

        tx.commit().await?;
        log::info!(
            "回合运行态已恢复: 未知启动={} 暂停会话={} 排队={} 清理残留运行标记={}",
            started.len(),
            paused_sessions.len(),
            queued.len(),
            stale_active,
        );
        Ok(RecoveryReport {
            paused_sessions,
            queued,
        })
    }

    pub async fn resolve_unknown(&self, session_id: &str) -> Result<usize> {
        let timestamp = now();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let result = sqlx::query(
            "UPDATE turn_admissions SET status = 'interrupted', finished_at = ?
             WHERE session_id = ? AND status = 'unknown'",
        )
        .bind(&timestamp)
        .bind(session_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE sessions SET queue_paused = 0, interrupted_at = NULL, updated_at = ?
             WHERE id = ?",
        )
        .bind(&timestamp)
        .bind(session_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(result.rows_affected() as usize)
    }

    /// Unknown admissions that a successful recovery is about to resolve, so a
    /// failed resend can put the session back into the paused state.
    pub async fn unknown_admission_ids(&self, session_id: &str) -> Result<Vec<String>> {
        let ids = sqlx::query_scalar(
            "SELECT id FROM turn_admissions
             WHERE session_id = ? AND status = 'unknown' ORDER BY seq",
        )
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(ids)
    }

    /// The newest interrupted/unknown admission of a session. Recovery retry
    /// uses it to make sure the target prompt belongs to the crashed turn.
    pub async fn latest_recovery_admission(
        &self,
        session_id: &str,
    ) -> Result<Option<AdmissionRow>> {
        let row = sqlx::query_as::<_, AdmissionRow>(
            "SELECT id, session_id, submission_id, seq, status, text, origin, kind, delivery,
                    images_json, files_json, turn_id, created_at, started_at, finished_at, error,
                    exit_reason, prompt_tokens, completion_tokens, cached_tokens, reasoning_tokens,
                    estimated_cost_usd
             FROM turn_admissions
             WHERE session_id = ? AND status IN ('unknown', 'interrupted')
             ORDER BY seq DESC LIMIT 1",
        )
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// Roll back a recovery resolution after the resend failed: reopen the
    /// resolved unknown admissions and restore the pause marker.
    pub async fn restore_recovery_pause(
        &self,
        session_id: &str,
        admission_ids: &[String],
        interrupted_at: Option<&str>,
    ) -> Result<()> {
        let timestamp = now();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        for id in admission_ids {
            sqlx::query(
                "UPDATE turn_admissions SET status = 'unknown', finished_at = NULL
                 WHERE session_id = ? AND id = ? AND status = 'interrupted'",
            )
            .bind(session_id)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "UPDATE sessions
             SET queue_paused = 1, interrupted_at = COALESCE(?, interrupted_at), updated_at = ?
             WHERE id = ?",
        )
        .bind(interrupted_at)
        .bind(&timestamp)
        .bind(session_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}
