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
        Ok(usage_totals_from_row(row))
    }

    /// Usage grouped by `sessions.kind` (for example `user`, `cron` and
    /// `subagent`). Only buckets with recorded usage are returned, ordered
    /// user, cron, subagent, ephemeral and then any other kind by name.
    pub async fn usage_by_kind(&self) -> Result<Vec<(String, UsageTotals)>> {
        let rows: Vec<(String, i64, i64, i64, i64, i64, f64)> = sqlx::query_as(
            "SELECT kind,
                    COALESCE(SUM(prompt_tokens), 0),
                    COALESCE(SUM(completion_tokens), 0),
                    COALESCE(SUM(total_tokens), 0),
                    COALESCE(SUM(cached_tokens), 0),
                    COALESCE(SUM(reasoning_tokens), 0),
                    CAST(COALESCE(SUM(estimated_cost_usd), 0) AS REAL)
             FROM sessions
             GROUP BY kind",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut groups: Vec<(String, UsageTotals)> = rows
            .into_iter()
            .map(
                |(name, prompt, completion, total, cached, reasoning, cost)| {
                    (
                        name,
                        usage_totals_from_row((prompt, completion, total, cached, reasoning, cost)),
                    )
                },
            )
            .filter(|(_, usage)| usage_has_activity(usage))
            .collect();
        groups.sort_by(|left, right| {
            kind_rank(&left.0)
                .cmp(&kind_rank(&right.0))
                .then_with(|| left.0.cmp(&right.0))
        });
        Ok(groups)
    }

    /// Usage grouped by the session's `model`. Only buckets with recorded
    /// usage are returned, heaviest by total tokens first then model name.
    pub async fn usage_by_model(&self) -> Result<Vec<(String, UsageTotals)>> {
        let rows: Vec<(String, i64, i64, i64, i64, i64, f64)> = sqlx::query_as(
            "SELECT model,
                    COALESCE(SUM(prompt_tokens), 0),
                    COALESCE(SUM(completion_tokens), 0),
                    COALESCE(SUM(total_tokens), 0),
                    COALESCE(SUM(cached_tokens), 0),
                    COALESCE(SUM(reasoning_tokens), 0),
                    CAST(COALESCE(SUM(estimated_cost_usd), 0) AS REAL)
             FROM sessions
             GROUP BY model",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut groups: Vec<(String, UsageTotals)> = rows
            .into_iter()
            .map(
                |(name, prompt, completion, total, cached, reasoning, cost)| {
                    (
                        name,
                        usage_totals_from_row((prompt, completion, total, cached, reasoning, cost)),
                    )
                },
            )
            .filter(|(_, usage)| usage_has_activity(usage))
            .collect();
        groups.sort_by(|left, right| {
            right
                .1
                .total_tokens
                .max(0)
                .cmp(&left.1.total_tokens.max(0))
                .then_with(|| left.0.cmp(&right.0))
        });
        Ok(groups)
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

fn usage_totals_from_row(row: (i64, i64, i64, i64, i64, f64)) -> UsageTotals {
    UsageTotals {
        prompt_tokens: row.0,
        completion_tokens: row.1,
        total_tokens: row.2,
        cached_tokens: row.3,
        reasoning_tokens: row.4,
        estimated_cost_usd: row.5,
    }
}

fn usage_has_activity(usage: &UsageTotals) -> bool {
    usage.prompt_tokens != 0
        || usage.completion_tokens != 0
        || usage.total_tokens != 0
        || usage.cached_tokens != 0
        || usage.reasoning_tokens != 0
        || usage.estimated_cost_usd != 0.0
}

fn kind_rank(kind: &str) -> u8 {
    match kind {
        "user" => 0,
        "cron" => 1,
        "subagent" => 2,
        "ephemeral" => 3,
        _ => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::test_paths;

    fn assert_totals_close(left: &UsageTotals, right: &UsageTotals) {
        assert_eq!(left.prompt_tokens, right.prompt_tokens);
        assert_eq!(left.completion_tokens, right.completion_tokens);
        assert_eq!(left.total_tokens, right.total_tokens);
        assert_eq!(left.cached_tokens, right.cached_tokens);
        assert_eq!(left.reasoning_tokens, right.reasoning_tokens);
        assert!(
            (left.estimated_cost_usd - right.estimated_cost_usd).abs() < 1e-9,
            "cost {} != {}",
            left.estimated_cost_usd,
            right.estimated_cost_usd
        );
    }

    fn sum_buckets(buckets: &[(String, UsageTotals)]) -> UsageTotals {
        let mut total = UsageTotals::default();
        for (_, usage) in buckets {
            total.prompt_tokens += usage.prompt_tokens;
            total.completion_tokens += usage.completion_tokens;
            total.total_tokens += usage.total_tokens;
            total.cached_tokens += usage.cached_tokens;
            total.reasoning_tokens += usage.reasoning_tokens;
            total.estimated_cost_usd += usage.estimated_cost_usd;
        }
        total
    }

    fn usage(prompt: u64, completion: u64, cached: u64, reasoning: u64) -> TokenUsage {
        TokenUsage {
            prompt_tokens: prompt,
            completion_tokens: completion,
            total_tokens: prompt + completion,
            cached_tokens: cached,
            reasoning_tokens: reasoning,
        }
    }

    #[tokio::test]
    async fn usage_breakdowns_are_empty_on_empty_database() {
        let dir = std::env::temp_dir().join(format!("pish-usage-empty-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&test_paths(&dir)).await.unwrap();

        let totals = store.usage_totals().await.unwrap();
        assert_eq!(totals.prompt_tokens, 0);
        assert_eq!(totals.completion_tokens, 0);
        assert_eq!(totals.total_tokens, 0);
        assert_eq!(totals.cached_tokens, 0);
        assert_eq!(totals.reasoning_tokens, 0);
        assert_eq!(totals.estimated_cost_usd, 0.0);
        assert!(store.usage_by_kind().await.unwrap().is_empty());
        assert!(store.usage_by_model().await.unwrap().is_empty());

        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn usage_breakdowns_match_totals_and_accumulate_breakdowns() {
        let dir = std::env::temp_dir().join(format!("pish-usage-groups-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&test_paths(&dir)).await.unwrap();

        for (id, model, kind) in [
            ("user-1", "alpha", "user"),
            ("cron-1", "beta", "cron"),
            ("subagent-1", "alpha", "subagent"),
            ("ephemeral-1", "gamma", "ephemeral"),
            ("unused-1", "unused", "user"),
        ] {
            store
                .create_session_with_kind_channel(id, id, model, "system", kind, "webui")
                .await
                .unwrap();
        }

        store
            .add_usage("user-1", &usage(100, 50, 20, 5), 0.1)
            .await
            .unwrap();
        store
            .add_usage("user-1", &usage(40, 10, 0, 2), 0.03)
            .await
            .unwrap();
        store
            .add_usage("cron-1", &usage(30, 20, 10, 0), 0.05)
            .await
            .unwrap();
        store
            .add_usage("subagent-1", &usage(200, 100, 150, 20), 0.3)
            .await
            .unwrap();
        store
            .add_usage("ephemeral-1", &usage(1, 2, 0, 1), 0.01)
            .await
            .unwrap();

        let totals = store.usage_totals().await.unwrap();
        assert_eq!(totals.prompt_tokens, 371);
        assert_eq!(totals.completion_tokens, 182);
        assert_eq!(totals.total_tokens, 553);
        assert_eq!(totals.cached_tokens, 180);
        assert_eq!(totals.reasoning_tokens, 28);
        assert!((totals.estimated_cost_usd - 0.49).abs() < 1e-9);

        let by_kind = store.usage_by_kind().await.unwrap();
        let kind_names: Vec<&str> = by_kind.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(kind_names, vec!["user", "cron", "subagent", "ephemeral"]);
        assert_totals_close(&sum_buckets(&by_kind), &totals);
        let user = &by_kind[0].1;
        assert_eq!(user.prompt_tokens, 140);
        assert_eq!(user.completion_tokens, 60);
        assert_eq!(user.total_tokens, 200);
        assert_eq!(user.cached_tokens, 20);
        assert_eq!(user.reasoning_tokens, 7);
        assert!((user.estimated_cost_usd - 0.13).abs() < 1e-9);

        let by_model = store.usage_by_model().await.unwrap();
        let model_names: Vec<&str> = by_model.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(model_names, vec!["alpha", "beta", "gamma"]);
        assert_totals_close(&sum_buckets(&by_model), &totals);
        let alpha = &by_model[0].1;
        assert_eq!(alpha.prompt_tokens, 340);
        assert_eq!(alpha.completion_tokens, 160);
        assert_eq!(alpha.total_tokens, 500);
        assert_eq!(alpha.cached_tokens, 170);
        assert_eq!(alpha.reasoning_tokens, 27);
        assert!((alpha.estimated_cost_usd - 0.43).abs() < 1e-9);

        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
