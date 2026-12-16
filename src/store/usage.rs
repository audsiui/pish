use super::model::BackfillRow;
use super::*;
use crate::usage::TokenUsage;
use anyhow::Result;

impl Store {
    pub async fn count_compression_summaries(&self, session_id: &str) -> Result<u64> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM messages WHERE session_id = ? AND role = 'summary'",
        )
        .bind(session_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(count.max(0) as u64)
    }

    #[cfg(test)]
    pub async fn add_usage(&self, id: &str, usage: &TokenUsage, cost: f64) -> Result<()> {
        self.add_usage_with_admission(id, usage, cost, None).await
    }

    /// Accrue usage on the session and, when present, its admission row in one
    /// transaction so `synchronous = FULL` issues a single WAL commit.
    pub async fn add_usage_with_admission(
        &self,
        id: &str,
        usage: &TokenUsage,
        cost: f64,
        admission_id: Option<&str>,
    ) -> Result<()> {
        let now = now();
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE sessions SET
                prompt_tokens = prompt_tokens + ?,
                completion_tokens = completion_tokens + ?,
                total_tokens = total_tokens + ?,
                cached_tokens = cached_tokens + ?,
                reasoning_tokens = reasoning_tokens + ?,
                estimated_cost_usd = estimated_cost_usd + ?,
                updated_at = ?
             WHERE id = ?",
        )
        .bind(usage.prompt_tokens as i64)
        .bind(usage.completion_tokens as i64)
        .bind(usage.total_tokens as i64)
        .bind(usage.cached_tokens as i64)
        .bind(usage.reasoning_tokens as i64)
        .bind(cost)
        .bind(&now)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        if let Some(admission_id) = admission_id {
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
            .bind(admission_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn usage_totals(&self) -> Result<UsageTotals> {
        let row: (i64, i64, i64, i64, i64, f64) = sqlx::query_as(
            "SELECT COALESCE(SUM(prompt_tokens), 0),
                    COALESCE(SUM(completion_tokens), 0),
                    COALESCE(SUM(total_tokens), 0),
                    COALESCE(SUM(cached_tokens), 0),
                    COALESCE(SUM(reasoning_tokens), 0),
                    CAST(COALESCE(SUM(estimated_cost_usd), 0) AS REAL)
             FROM sessions",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(UsageTotals {
            prompt_tokens: row.0,
            completion_tokens: row.1,
            total_tokens: row.2,
            cached_tokens: row.3,
            reasoning_tokens: row.4,
            estimated_cost_usd: row.5,
        })
    }

    /// Persist the provider prompt-size anchor, or clear it.
    pub async fn set_usage_anchor(&self, id: &str, anchor: Option<&str>) -> Result<()> {
        sqlx::query("UPDATE sessions SET usage_anchor_json = ? WHERE id = ?")
            .bind(anchor)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Fill the cached token metadata for rows written before it existed.
    /// Idempotent and cheap enough to run on every start: a fully backfilled
    /// database does one empty scan.
    pub async fn backfill_message_token_metadata(&self) -> Result<usize> {
        let mut total = 0usize;
        let mut last_id = String::new();
        loop {
            let rows: Vec<BackfillRow> = sqlx::query_as(
                "SELECT id, role, content, tool_calls, attachments_json
                     FROM messages
                 WHERE rough_text_tokens IS NULL AND id > ?
                 ORDER BY id LIMIT 500",
            )
            .bind(&last_id)
            .fetch_all(&self.pool)
            .await?;
            if rows.is_empty() {
                return Ok(total);
            }
            if let Some(last) = rows.last() {
                last_id = last.0.clone();
            }
            let mut tx = self.pool.begin().await?;
            for (id, role, content, tool_calls, attachments_json) in &rows {
                let rough =
                    crate::compress::estimate_message_rough(role, content, tool_calls.as_deref())
                        as i64;
                let images = crate::attachments::count_images(attachments_json.as_deref()) as i64;
                sqlx::query(
                    "UPDATE messages SET rough_text_tokens = ?, image_count = ? WHERE id = ?",
                )
                .bind(rough)
                .bind(images)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            total += rows.len();
        }
    }
}
