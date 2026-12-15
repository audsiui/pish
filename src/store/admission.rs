use super::*;
use crate::usage::TokenUsage;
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
            "SELECT id, session_id, submission_id, seq, status, text, origin, kind, images_json,
                    files_json, turn_id, created_at, started_at, finished_at, error, exit_reason,
                    prompt_tokens, completion_tokens, cached_tokens, reasoning_tokens,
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
             (id, session_id, submission_id, seq, status, text, origin, kind, images_json,
              files_json, created_at)
             VALUES (?, ?, ?, ?, 'queued', ?, ?, ?, ?, ?, ?)",
        )
        .bind(submit.id)
        .bind(submit.session_id)
        .bind(submit.submission_id)
        .bind(seq)
        .bind(submit.text)
        .bind(submit.origin)
        .bind(submit.kind)
        .bind(submit.images_json)
        .bind(submit.files_json)
        .bind(&timestamp)
        .execute(&mut *tx)
        .await?;
        let row = sqlx::query_as::<_, AdmissionRow>(
            "SELECT id, session_id, submission_id, seq, status, text, origin, kind, images_json,
                    files_json, turn_id, created_at, started_at, finished_at, error, exit_reason,
                    prompt_tokens, completion_tokens, cached_tokens, reasoning_tokens,
                    estimated_cost_usd
             FROM turn_admissions WHERE id = ?",
        )
        .bind(submit.id)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((row, true))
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

    pub async fn update_admission_usage(
        &self,
        id: &str,
        usage: TokenUsage,
        cost: f64,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE turn_admissions SET
                prompt_tokens = prompt_tokens + ?,
                completion_tokens = completion_tokens + ?,
                cached_tokens = cached_tokens + ?,
                reasoning_tokens = reasoning_tokens + ?,
                estimated_cost_usd = estimated_cost_usd + ?
             WHERE id = ?",
        )
        .bind(usage.prompt_tokens as i64)
        .bind(usage.completion_tokens as i64)
        .bind(usage.cached_tokens as i64)
        .bind(usage.reasoning_tokens as i64)
        .bind(cost)
        .bind(id)
        .execute(&self.pool)
        .await?;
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

    #[cfg(test)]
    pub async fn get_admission(&self, id: &str) -> Result<Option<AdmissionRow>> {
        let row = sqlx::query_as::<_, AdmissionRow>(
            "SELECT id, session_id, submission_id, seq, status, text, origin, kind, images_json,
                    files_json, turn_id, created_at, started_at, finished_at, error, exit_reason,
                    prompt_tokens, completion_tokens, cached_tokens, reasoning_tokens,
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
            "SELECT id, session_id, submission_id, seq, status, text, origin, kind, images_json,
                    files_json, turn_id, created_at, started_at, finished_at, error, exit_reason,
                    prompt_tokens, completion_tokens, cached_tokens, reasoning_tokens,
                    estimated_cost_usd
             FROM turn_admissions
             WHERE session_id = ? AND status = 'queued' ORDER BY seq",
        )
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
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
