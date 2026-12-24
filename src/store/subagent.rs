use super::*;
use crate::store::UsageTotals;
use anyhow::Result;

/// Extract the run ids encoded in a subagent notice admission's submission id:
/// `subagent-delivery:{id1,id2}` or `...:try-{attempt}`. Other admissions
/// return None so their completion never touches the subagent ledger.
pub(crate) fn subagent_delivery_ids_from_submission(submission_id: &str) -> Option<Vec<String>> {
    let base = submission_id.strip_prefix("subagent-delivery:")?;
    let base = match base.rsplit_once(":try-") {
        Some((head, attempt))
            if !attempt.is_empty() && attempt.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            head
        }
        _ => base,
    };
    let ids = base
        .split(',')
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    (!ids.is_empty()).then_some(ids)
}

async fn mark_subagent_run_delivered_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    subagent_id: &str,
    timestamp: &str,
) -> Result<()> {
    sqlx::query(
        "UPDATE subagent_runs SET delivered_at = ?, updated_at = ?
         WHERE subagent_id = ? AND delivered_at IS NULL",
    )
    .bind(timestamp)
    .bind(timestamp)
    .bind(subagent_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE subagent_delegations SET delivered_at = ?, updated_at = ?
         WHERE delivered_at IS NULL
           AND delegation_id = (
               SELECT delegation_id FROM subagent_runs WHERE subagent_id = ?
           )
           AND NOT EXISTS (
               SELECT 1 FROM subagent_runs r
               WHERE r.delegation_id = subagent_delegations.delegation_id
                 AND r.delivered_at IS NULL
           )",
    )
    .bind(timestamp)
    .bind(timestamp)
    .bind(subagent_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Mark every run carried by a notice admission as delivered inside the same
/// transaction that inserts the notice into the parent's context or closes its
/// successful turn. Idempotent for retries and repeated notice turns.
pub(crate) async fn mark_subagent_deliveries_for_submission_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    submission_id: &str,
) -> Result<()> {
    let Some(ids) = subagent_delivery_ids_from_submission(submission_id) else {
        return Ok(());
    };
    let timestamp = now();
    for id in ids {
        mark_subagent_run_delivered_tx(tx, &id, &timestamp).await?;
    }
    Ok(())
}

/// One `delegate_task` call: the parent-visible batch whose runs are delivered
/// as individual notices. `delivered_at` closes once every run is delivered.
/// Mirrors `subagent_delegations`; not every column is read by the daemon, but
/// keeping the full row avoids a second struct when one is needed.
#[allow(dead_code)] // Row fields come from one SELECT; not every column is read in production.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SubagentDelegationRow {
    pub delegation_id: String,
    pub parent_session_id: String,
    pub origin: Option<String>,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
    pub delivered_at: Option<String>,
}

/// One child task inside a delegation.
/// Mirrors `subagent_runs`; `result_json` is the replayed result, and
/// `delivered_at` is the run-level delivery ledger used by recovery.
#[allow(dead_code)] // Row fields come from one SELECT; not every column is read in production.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SubagentRunRow {
    pub subagent_id: String,
    pub delegation_id: String,
    pub child_session_id: String,
    pub task_index: i64,
    pub goal: String,
    pub status: String,
    pub result_json: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub delivered_at: Option<String>,
}

impl Store {
    pub async fn create_subagent_delegation(
        &self,
        delegation_id: &str,
        parent_session_id: &str,
        origin: Option<&str>,
    ) -> Result<()> {
        let timestamp = now();
        sqlx::query(
            "INSERT INTO subagent_delegations
             (delegation_id, parent_session_id, origin, status, created_at, updated_at)
             VALUES (?, ?, ?, 'running', ?, ?)",
        )
        .bind(delegation_id)
        .bind(parent_session_id)
        .bind(origin)
        .bind(&timestamp)
        .bind(&timestamp)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn create_subagent_run(
        &self,
        subagent_id: &str,
        delegation_id: &str,
        child_session_id: &str,
        task_index: i64,
        goal: &str,
    ) -> Result<()> {
        let timestamp = now();
        sqlx::query(
            "INSERT INTO subagent_runs
             (subagent_id, delegation_id, child_session_id, task_index, goal, status,
              created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, 'running', ?, ?)",
        )
        .bind(subagent_id)
        .bind(delegation_id)
        .bind(child_session_id)
        .bind(task_index)
        .bind(goal)
        .bind(&timestamp)
        .bind(&timestamp)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn finish_subagent_run(
        &self,
        subagent_id: &str,
        status: &str,
        result_json: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE subagent_runs SET status = ?, result_json = ?, updated_at = ?
             WHERE subagent_id = ?",
        )
        .bind(status)
        .bind(result_json)
        .bind(now())
        .bind(subagent_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn finish_subagent_delegation(
        &self,
        delegation_id: &str,
        status: &str,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE subagent_delegations SET status = ?, updated_at = ? WHERE delegation_id = ?",
        )
        .bind(status)
        .bind(now())
        .bind(delegation_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Mark one run's completion notice as delivered. The delegation closes in
    /// the same transaction once no run of the batch is left undelivered, so a
    /// restart can tell exactly which incremental notices still need replay.
    pub async fn mark_subagent_run_delivered(&self, subagent_id: &str) -> Result<()> {
        let timestamp = now();
        let mut tx = self.pool.begin().await?;
        mark_subagent_run_delivered_tx(&mut tx, subagent_id, &timestamp).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn delete_subagent_delegation(&self, delegation_id: &str) -> Result<()> {
        sqlx::query("DELETE FROM subagent_delegations WHERE delegation_id = ?")
            .bind(delegation_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn list_subagent_delegations(
        &self,
        parent_session_id: &str,
    ) -> Result<Vec<SubagentDelegationRow>> {
        let rows = sqlx::query_as::<_, SubagentDelegationRow>(
            "SELECT delegation_id, parent_session_id, origin, status, created_at, updated_at,
                    delivered_at
             FROM subagent_delegations
             WHERE parent_session_id = ?
             ORDER BY created_at DESC, delegation_id DESC",
        )
        .bind(parent_session_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    pub async fn list_subagent_runs(&self, delegation_id: &str) -> Result<Vec<SubagentRunRow>> {
        let rows = sqlx::query_as::<_, SubagentRunRow>(
            "SELECT subagent_id, delegation_id, child_session_id, task_index, goal, status,
                    result_json, created_at, updated_at, delivered_at
             FROM subagent_runs WHERE delegation_id = ? ORDER BY task_index",
        )
        .bind(delegation_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    pub async fn list_subagent_runs_for_parent(
        &self,
        parent_session_id: &str,
    ) -> Result<Vec<SubagentRunRow>> {
        let rows = sqlx::query_as::<_, SubagentRunRow>(
            "SELECT r.subagent_id, r.delegation_id, r.child_session_id, r.task_index, r.goal, r.status,
                    r.result_json, r.created_at, r.updated_at, r.delivered_at
             FROM subagent_runs r
             JOIN subagent_delegations d ON d.delegation_id = r.delegation_id
             WHERE d.parent_session_id = ?
             ORDER BY d.created_at DESC, d.delegation_id DESC, r.task_index",
        )
        .bind(parent_session_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    pub async fn subagent_child_cached_tokens_map(
        &self,
        child_session_ids: &[String],
    ) -> Result<std::collections::HashMap<String, u64>> {
        let mut tokens = std::collections::HashMap::with_capacity(child_session_ids.len());
        if child_session_ids.is_empty() {
            return Ok(tokens);
        }
        let placeholders = vec!["?"; child_session_ids.len()].join(", ");
        let sql = format!("SELECT id, cached_tokens FROM sessions WHERE id IN ({placeholders})");
        let mut query = sqlx::query_as::<_, (String, i64)>(sqlx::AssertSqlSafe(sql.as_str()));
        for id in child_session_ids {
            query = query.bind(id);
        }
        for (id, cached) in query.fetch_all(&self.pool).await? {
            tokens.insert(id, cached.max(0) as u64);
        }
        Ok(tokens)
    }

    pub async fn subagent_child_cached_tokens(&self, child_session_id: &str) -> Result<u64> {
        let cached: Option<i64> =
            sqlx::query_scalar("SELECT cached_tokens FROM sessions WHERE id = ?")
                .bind(child_session_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(cached.unwrap_or(0).max(0) as u64)
    }

    pub async fn get_subagent_delegation(
        &self,
        delegation_id: &str,
    ) -> Result<Option<SubagentDelegationRow>> {
        Ok(sqlx::query_as::<_, SubagentDelegationRow>(
            "SELECT delegation_id, parent_session_id, origin, status, created_at, updated_at, delivered_at
             FROM subagent_delegations WHERE delegation_id = ?",
        )
        .bind(delegation_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn get_subagent_run(&self, subagent_id: &str) -> Result<Option<SubagentRunRow>> {
        Ok(sqlx::query_as::<_, SubagentRunRow>(
            "SELECT subagent_id, delegation_id, child_session_id, task_index, goal, status,
                    result_json, created_at, updated_at, delivered_at
             FROM subagent_runs WHERE subagent_id = ?",
        )
        .bind(subagent_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Child sessions a parent owns, read before the parent row is deleted so
    /// the FK cascade cannot orphan their files on disk.
    pub async fn subagent_child_session_ids(&self, parent_session_id: &str) -> Result<Vec<String>> {
        let rows = sqlx::query_scalar::<_, String>(
            "SELECT r.child_session_id FROM subagent_runs r
             JOIN subagent_delegations d ON d.delegation_id = r.delegation_id
             WHERE d.parent_session_id = ?",
        )
        .bind(parent_session_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Owning surface of a subagent child session's parent, when the child was
    /// created through a delegation. Used only by the WebUI attachment gate so
    /// WebUI-created child transcripts stay readable without exposing Telegram
    /// child sessions.
    pub async fn subagent_parent_channel(&self, child_session_id: &str) -> Result<Option<String>> {
        let channel: Option<String> = sqlx::query_scalar(
            "SELECT p.channel
             FROM subagent_runs r
             JOIN subagent_delegations d ON d.delegation_id = r.delegation_id
             JOIN sessions p ON p.id = d.parent_session_id
             WHERE r.child_session_id = ?
             LIMIT 1",
        )
        .bind(child_session_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(channel)
    }

    pub async fn subagent_usage(&self, parent_session_id: &str) -> Result<UsageTotals> {
        let row: (i64, i64, i64, i64, i64, f64) = sqlx::query_as(
            "SELECT COALESCE(SUM(s.prompt_tokens), 0),
                    COALESCE(SUM(s.completion_tokens), 0),
                    COALESCE(SUM(s.total_tokens), 0),
                    COALESCE(SUM(s.cached_tokens), 0),
                    COALESCE(SUM(s.reasoning_tokens), 0),
                    CAST(COALESCE(SUM(s.estimated_cost_usd), 0) AS REAL)
             FROM sessions s
             JOIN subagent_runs r ON r.child_session_id = s.id
             JOIN subagent_delegations d ON d.delegation_id = r.delegation_id
             WHERE d.parent_session_id = ?",
        )
        .bind(parent_session_id)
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

    /// Startup recovery: nothing can still be running in this process, so every
    /// `running` row becomes `unknown`, and every delegation with at least one
    /// undelivered run is returned so only those runs are replayed.
    pub async fn recover_subagent_delegations(&self) -> Result<Vec<SubagentDelegationRow>> {
        let mut tx = self.pool.begin().await?;
        let timestamp = now();
        sqlx::query(
            "UPDATE subagent_runs SET status = 'unknown', updated_at = ? WHERE status = 'running'",
        )
        .bind(&timestamp)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE subagent_delegations SET status = 'unknown', updated_at = ? WHERE status = 'running'",
        )
        .bind(&timestamp)
        .execute(&mut *tx)
        .await?;
        let pending = sqlx::query_as::<_, SubagentDelegationRow>(
            "SELECT delegation_id, parent_session_id, origin, status, created_at, updated_at,
                    delivered_at
             FROM subagent_delegations d
             WHERE EXISTS (
                 SELECT 1 FROM subagent_runs r
                 WHERE r.delegation_id = d.delegation_id AND r.delivered_at IS NULL
             )
             ORDER BY created_at",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(pending)
    }
}
