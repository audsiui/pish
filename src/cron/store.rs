use anyhow::{Context, Result, bail};
use chrono::Utc;
use regex::Regex;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{
    FromRow, SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
};
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use crate::paths::PishPaths;

pub const EXECUTION_STATES: [&str; 8] = [
    "claimed",
    "running",
    "completed",
    "failed",
    "interrupted",
    "cancelled",
    "missed",
    "unknown",
];

pub const INCIDENT_STATES: [&str; 4] = ["detected", "alerted", "resolved", "closed"];

/// States a run can end in; `prune_executions` keeps their newest 1000 rows.
const TERMINAL_STATES: [&str; 6] = [
    "completed",
    "failed",
    "interrupted",
    "cancelled",
    "missed",
    "unknown",
];

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ExecutionRow {
    pub id: String,
    pub job_id: String,
    pub source: String,
    pub status: String,
    pub scheduled_instant: Option<String>,
    pub claimed_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub error: Option<String>,
    pub detail: Option<String>,
    pub delivery_outcome: Option<String>,
    pub session_id: Option<String>,
    pub files_json: Option<String>,
    /// Final response text of the run, kept even after its session is pruned.
    pub result_text: Option<String>,
    /// True when the run's session was deleted and no transcript remains.
    pub session_cleared: bool,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct IncidentRow {
    pub id: String,
    pub job_id: String,
    pub error_sig: String,
    pub failure_type: String,
    pub state: String,
    pub detail: String,
    pub occurrences: i64,
    pub first_at: String,
    pub last_at: String,
    pub alerted_at: Option<String>,
    pub resolved_at: Option<String>,
    pub closed_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncidentAction {
    Alert,
    Silent,
}

#[derive(Clone)]
pub struct CronStore {
    pool: SqlitePool,
}

impl CronStore {
    pub async fn open(paths: &PishPaths) -> Result<Self> {
        let dir = paths.home.join("cron");
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("创建 cron 目录失败: {}", dir.display()))?;
        crate::paths::restrict_dir(&dir);
        let path = db_path(paths);
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .with_context(|| format!("打开 cron 数据库失败: {}", path.display()))?;
        crate::paths::restrict_path(&path);
        let store = Self { pool };
        store.migrate().await?;
        Ok(store)
    }

    async fn migrate(&self) -> Result<()> {
        for statement in [
            "CREATE TABLE IF NOT EXISTS cron_executions (
                id TEXT PRIMARY KEY,
                job_id TEXT NOT NULL,
                source TEXT NOT NULL,
                status TEXT NOT NULL,
                scheduled_instant TEXT,
                claimed_at TEXT NOT NULL,
                started_at TEXT,
                finished_at TEXT,
                error TEXT,
                detail TEXT,
                delivery_outcome TEXT
            )",
            "CREATE INDEX IF NOT EXISTS idx_cron_exec_job
                ON cron_executions(job_id, claimed_at DESC)",
            "CREATE INDEX IF NOT EXISTS idx_cron_exec_status
                ON cron_executions(status, claimed_at DESC)",
            "CREATE TABLE IF NOT EXISTS cron_incidents (
                id TEXT PRIMARY KEY,
                job_id TEXT NOT NULL,
                error_sig TEXT NOT NULL,
                failure_type TEXT NOT NULL,
                state TEXT NOT NULL,
                detail TEXT NOT NULL,
                occurrences INTEGER NOT NULL DEFAULT 1,
                first_at TEXT NOT NULL,
                last_at TEXT NOT NULL,
                alerted_at TEXT,
                resolved_at TEXT,
                closed_at TEXT,
                UNIQUE(job_id, error_sig)
            )",
            "CREATE INDEX IF NOT EXISTS idx_cron_inc_job ON cron_incidents(job_id)",
            "CREATE INDEX IF NOT EXISTS idx_cron_inc_state ON cron_incidents(state)",
            "CREATE TABLE IF NOT EXISTS cron_notepad (
                job_id TEXT NOT NULL,
                key TEXT NOT NULL,
                value TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (job_id, key)
            )",
        ] {
            sqlx::query(statement).execute(&self.pool).await?;
        }
        let columns: Vec<(i64, String, String, i64, Option<String>, i64)> =
            sqlx::query_as("PRAGMA table_info(cron_executions)")
                .fetch_all(&self.pool)
                .await?;
        let has_column = |name: &str| columns.iter().any(|(_, column, ..)| column == name);
        if !has_column("session_id") {
            sqlx::query("ALTER TABLE cron_executions ADD COLUMN session_id TEXT")
                .execute(&self.pool)
                .await?;
        }
        if !has_column("files_json") {
            sqlx::query("ALTER TABLE cron_executions ADD COLUMN files_json TEXT")
                .execute(&self.pool)
                .await?;
        }
        if !has_column("result_text") {
            sqlx::query("ALTER TABLE cron_executions ADD COLUMN result_text TEXT")
                .execute(&self.pool)
                .await?;
        }
        if !has_column("session_cleared") {
            sqlx::query(
                "ALTER TABLE cron_executions
                 ADD COLUMN session_cleared INTEGER NOT NULL DEFAULT 0",
            )
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }

    pub async fn create_execution(
        &self,
        job_id: &str,
        source: &str,
        scheduled_instant: Option<&str>,
    ) -> Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO cron_executions
             (id, job_id, source, status, scheduled_instant, claimed_at)
             VALUES (?, ?, ?, 'claimed', ?, ?)",
        )
        .bind(&id)
        .bind(job_id)
        .bind(source)
        .bind(scheduled_instant)
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    pub async fn mark_running(&self, id: &str) -> Result<()> {
        sqlx::query("UPDATE cron_executions SET status = 'running', started_at = ? WHERE id = ?")
            .bind(now())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Remove the execution and incident ledger for a deleted job.
    pub async fn delete_job_ledger(&self, job_id: &str) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM cron_executions WHERE job_id = ?")
            .bind(job_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM cron_incidents WHERE job_id = ?")
            .bind(job_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Clear run-session links before a cron session row is deleted. The run's
    /// result text stays so the run detail can still show what it returned.
    pub async fn clear_execution_session(&self, session_id: &str) -> Result<()> {
        sqlx::query(
            "UPDATE cron_executions
             SET session_id = NULL, files_json = NULL, session_cleared = 1
             WHERE session_id = ?",
        )
        .bind(session_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn set_execution_session(&self, id: &str, session_id: &str) -> Result<()> {
        sqlx::query("UPDATE cron_executions SET session_id = ? WHERE id = ?")
            .bind(session_id)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn set_execution_files(&self, id: &str, files_json: Option<&str>) -> Result<()> {
        sqlx::query("UPDATE cron_executions SET files_json = ? WHERE id = ?")
            .bind(files_json)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn get_execution(&self, id: &str) -> Result<Option<ExecutionRow>> {
        Ok(sqlx::query_as::<_, ExecutionRow>(
            "SELECT id, job_id, source, status, scheduled_instant, claimed_at,
                    started_at, finished_at, error, detail, delivery_outcome,
                    session_id, files_json, result_text, session_cleared
             FROM cron_executions WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn finish_execution(
        &self,
        id: &str,
        status: &str,
        error: Option<&str>,
        detail: Option<&str>,
        delivery_outcome: Option<&str>,
        result_text: Option<&str>,
    ) -> Result<()> {
        if !EXECUTION_STATES.contains(&status) {
            bail!("非法执行状态: {status}");
        }
        sqlx::query(
            "UPDATE cron_executions
             SET status = ?, finished_at = ?, error = ?, detail = ?, delivery_outcome = ?,
                 result_text = ?
             WHERE id = ?",
        )
        .bind(status)
        .bind(now())
        .bind(error)
        .bind(detail)
        .bind(delivery_outcome)
        .bind(result_text)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Book `count` missed occurrences as a single ledger row.
    pub async fn record_missed(
        &self,
        job_id: &str,
        count: u32,
        first_instant: Option<&str>,
        detail: &str,
    ) -> Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        let claimed = now();
        let summary = if count <= 1 {
            format!("missed 1 scheduled run: {detail}")
        } else {
            format!("missed {count} scheduled runs: {detail}")
        };
        sqlx::query(
            "INSERT INTO cron_executions
             (id, job_id, source, status, scheduled_instant, claimed_at, finished_at, detail)
             VALUES (?, ?, 'tick', 'missed', ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(job_id)
        .bind(first_instant)
        .bind(&claimed)
        .bind(&claimed)
        .bind(summary)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// Mark runs interrupted by a daemon restart as `unknown` (never retried).
    pub async fn recover_interrupted(&self) -> Result<usize> {
        let result = sqlx::query(
            "UPDATE cron_executions
             SET status = 'unknown',
                 error = 'daemon restarted before the run completed; outcome unknown',
                 finished_at = ?
             WHERE status IN ('claimed', 'running')",
        )
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() as usize)
    }

    pub async fn list_executions(
        &self,
        job_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ExecutionRow>> {
        let limit = limit.clamp(1, 500) as i64;
        let rows = match job_id {
            Some(job_id) => {
                sqlx::query_as::<_, ExecutionRow>(
                    "SELECT id, job_id, source, status, scheduled_instant, claimed_at,
                            started_at, finished_at, error, detail, delivery_outcome,
                            session_id, files_json, result_text, session_cleared
                     FROM cron_executions WHERE job_id = ?
                     ORDER BY claimed_at DESC LIMIT ?",
                )
                .bind(job_id)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query_as::<_, ExecutionRow>(
                    "SELECT id, job_id, source, status, scheduled_instant, claimed_at,
                            started_at, finished_at, error, detail, delivery_outcome,
                            session_id, files_json, result_text, session_cleared
                     FROM cron_executions
                     ORDER BY claimed_at DESC LIMIT ?",
                )
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
            }
        };
        Ok(rows)
    }

    pub async fn list_executions_for_jobs(
        &self,
        job_ids: &[String],
        limit: usize,
    ) -> Result<Vec<ExecutionRow>> {
        if job_ids.is_empty() {
            return Ok(Vec::new());
        }
        let limit = limit.clamp(1, 500) as i64;
        let placeholders = std::iter::repeat_n("?", job_ids.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT id, job_id, source, status, scheduled_instant, claimed_at,
                    started_at, finished_at, error, detail, delivery_outcome,
                    session_id, files_json, result_text, session_cleared
             FROM cron_executions WHERE job_id IN ({placeholders})
             ORDER BY claimed_at DESC LIMIT ?"
        );
        let mut query = sqlx::query_as::<_, ExecutionRow>(sqlx::AssertSqlSafe(sql));
        for job_id in job_ids {
            query = query.bind(job_id);
        }
        let rows = query.bind(limit).fetch_all(&self.pool).await?;
        Ok(rows)
    }

    /// Keep only the newest 1000 terminal executions.
    pub async fn prune_executions(&self) -> Result<usize> {
        // Literal SQL: sqlx 0.9 only accepts `&'static str` or `AssertSqlSafe`.
        let query = sqlx::query(
            "DELETE FROM cron_executions
             WHERE status IN ('completed', 'failed', 'interrupted', 'cancelled', 'missed', 'unknown')
               AND id NOT IN (
                 SELECT id FROM cron_executions
                 WHERE status IN ('completed', 'failed', 'interrupted', 'cancelled', 'missed', 'unknown')
                 ORDER BY claimed_at DESC LIMIT 1000
               )",
        );
        debug_assert!(TERMINAL_STATES.contains(&"completed"));
        let result = query.execute(&self.pool).await?;
        Ok(result.rows_affected() as usize)
    }

    /// Upsert the incident for `error`; returns whether the caller should alert.
    pub async fn upsert_incident(
        &self,
        job_id: &str,
        error: &str,
        repeat_after: Option<Duration>,
        suppress: bool,
    ) -> Result<IncidentAction> {
        let signature = error_signature(error);
        self.upsert_incident_with(
            job_id,
            &signature,
            error,
            "run_failure",
            repeat_after,
            suppress,
        )
        .await
    }

    /// Record a failed result delivery. Uses a stable signature so changing
    /// transport error text does not defeat repeat-alert deduplication.
    pub async fn upsert_delivery_incident(
        &self,
        job_id: &str,
        error: &str,
        repeat_after: Option<Duration>,
    ) -> Result<IncidentAction> {
        let signature = format!(
            "delivery_failed:{}",
            error_signature("result delivery failed")
        );
        self.upsert_incident_with(
            job_id,
            &signature,
            error,
            "delivery_failed",
            repeat_after,
            false,
        )
        .await
    }

    async fn upsert_incident_with(
        &self,
        job_id: &str,
        signature: &str,
        detail: &str,
        failure_type: &str,
        repeat_after: Option<Duration>,
        suppress: bool,
    ) -> Result<IncidentAction> {
        let id = incident_id(job_id, signature);
        let at = now();
        let existing = sqlx::query_as::<_, IncidentRow>(
            "SELECT id, job_id, error_sig, failure_type, state, detail, occurrences,
                    first_at, last_at, alerted_at, resolved_at, closed_at
             FROM cron_incidents WHERE job_id = ? AND error_sig = ?",
        )
        .bind(job_id)
        .bind(signature)
        .fetch_optional(&self.pool)
        .await?;

        let Some(existing) = existing else {
            // A parked retry is not the final failure. Record it as detected
            // with no alert timestamp so the eventual non-parked failure can
            // still alert.
            let state = if suppress { "detected" } else { "alerted" };
            let alerted_at = (!suppress).then_some(at.as_str());
            sqlx::query(
                "INSERT INTO cron_incidents
                 (id, job_id, error_sig, failure_type, state, detail, occurrences,
                  first_at, last_at, alerted_at)
                 VALUES (?, ?, ?, ?, ?, ?, 1, ?, ?, ?)",
            )
            .bind(&id)
            .bind(job_id)
            .bind(signature)
            .bind(failure_type)
            .bind(state)
            .bind(detail.trim())
            .bind(&at)
            .bind(&at)
            .bind(alerted_at)
            .execute(&self.pool)
            .await?;
            return Ok(if suppress {
                IncidentAction::Silent
            } else {
                IncidentAction::Alert
            });
        };

        let reopen = matches!(existing.state.as_str(), "resolved" | "closed");
        let last_alert =
            chrono::DateTime::parse_from_rfc3339(&existing.alerted_at.clone().unwrap_or_default())
                .ok()
                .map(|time| time.with_timezone(&Utc));
        let due_for_alert = reopen
            || last_alert.is_none()
            || repeat_after.is_some_and(|after| {
                last_alert.is_some_and(|last| {
                    Utc::now() - last >= chrono::Duration::from_std(after).unwrap_or_default()
                })
            });
        let action = if suppress {
            IncidentAction::Silent
        } else if due_for_alert {
            IncidentAction::Alert
        } else {
            IncidentAction::Silent
        };
        let state = if action == IncidentAction::Alert {
            "alerted"
        } else {
            existing.state.as_str()
        };
        sqlx::query(
            "UPDATE cron_incidents
             SET occurrences = occurrences + 1,
                 last_at = ?,
                 detail = ?,
                 state = ?,
                 alerted_at = CASE WHEN ? THEN ? ELSE alerted_at END,
                 resolved_at = NULL,
                 closed_at = NULL
             WHERE id = ?",
        )
        .bind(&at)
        .bind(detail.trim())
        .bind(state)
        .bind(action == IncidentAction::Alert)
        .bind(&at)
        .bind(&existing.id)
        .execute(&self.pool)
        .await?;
        Ok(action)
    }

    pub async fn incident_job_id(&self, id: &str) -> Result<Option<String>> {
        let job_id: Option<String> =
            sqlx::query_scalar("SELECT job_id FROM cron_incidents WHERE id = ?")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(job_id)
    }

    pub async fn ack_incident(&self, id: &str) -> Result<bool> {
        let at = now();
        let result =
            sqlx::query("UPDATE cron_incidents SET state = 'closed', closed_at = ? WHERE id = ?")
                .bind(&at)
                .bind(id)
                .execute(&self.pool)
                .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn list_incidents(&self, state: Option<&str>) -> Result<Vec<IncidentRow>> {
        let rows = match state {
            Some(state) => {
                sqlx::query_as::<_, IncidentRow>(
                    "SELECT id, job_id, error_sig, failure_type, state, detail, occurrences,
                            first_at, last_at, alerted_at, resolved_at, closed_at
                     FROM cron_incidents WHERE state = ? ORDER BY last_at DESC",
                )
                .bind(state)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query_as::<_, IncidentRow>(
                    "SELECT id, job_id, error_sig, failure_type, state, detail, occurrences,
                            first_at, last_at, alerted_at, resolved_at, closed_at
                     FROM cron_incidents ORDER BY last_at DESC",
                )
                .fetch_all(&self.pool)
                .await?
            }
        };
        Ok(rows)
    }

    pub async fn close_incidents_for_job(&self, job_id: &str) -> Result<usize> {
        self.close_incidents_for_job_type(job_id, None).await
    }

    /// Resolve incidents for one job, optionally restricted to one failure type.
    pub async fn close_incidents_for_job_type(
        &self,
        job_id: &str,
        failure_type: Option<&str>,
    ) -> Result<usize> {
        let at = now();
        let result = match failure_type {
            Some(failure_type) => {
                sqlx::query(
                    "UPDATE cron_incidents
                 SET state = 'resolved', resolved_at = ?
                 WHERE job_id = ? AND failure_type = ? AND state IN ('detected', 'alerted')",
                )
                .bind(&at)
                .bind(job_id)
                .bind(failure_type)
                .execute(&self.pool)
                .await?
            }
            None => {
                sqlx::query(
                    "UPDATE cron_incidents
                 SET state = 'resolved', resolved_at = ?
                 WHERE job_id = ? AND state IN ('detected', 'alerted')",
                )
                .bind(&at)
                .bind(job_id)
                .execute(&self.pool)
                .await?
            }
        };
        Ok(result.rows_affected() as usize)
    }

    pub async fn notepad_set(&self, job_id: &str, key: &str, value: &str) -> Result<()> {
        let key = key.trim();
        if key.is_empty() {
            bail!("notepad key 不能为空");
        }
        if key.chars().count() > 128 {
            bail!("notepad key 超过 128 字符上限");
        }
        if value.len() > 16 * 1024 {
            bail!("notepad value 超过 16KiB 上限");
        }
        let current = self.notepad_total(job_id).await?;
        let existing = self
            .notepad_get(job_id, key)
            .await?
            .map(|v| v.len())
            .unwrap_or(0);
        let projected = current.saturating_sub(existing).saturating_add(value.len());
        if projected > 64 * 1024 {
            bail!("notepad 总量超过 64KiB 上限");
        }
        sqlx::query(
            "INSERT INTO cron_notepad (job_id, key, value, updated_at)
             VALUES (?, ?, ?, ?)
             ON CONFLICT(job_id, key) DO UPDATE SET value = excluded.value,
                                                    updated_at = excluded.updated_at",
        )
        .bind(job_id)
        .bind(key)
        .bind(value)
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn notepad_get(&self, job_id: &str, key: &str) -> Result<Option<String>> {
        let value = sqlx::query_scalar::<_, String>(
            "SELECT value FROM cron_notepad WHERE job_id = ? AND key = ?",
        )
        .bind(job_id)
        .bind(key)
        .fetch_optional(&self.pool)
        .await?;
        Ok(value)
    }

    pub async fn notepad_delete(&self, job_id: &str, key: &str) -> Result<bool> {
        let result = sqlx::query("DELETE FROM cron_notepad WHERE job_id = ? AND key = ?")
            .bind(job_id)
            .bind(key)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn notepad_list(&self, job_id: &str) -> Result<Vec<(String, String)>> {
        let rows = sqlx::query_as::<_, (String, String)>(
            "SELECT key, value FROM cron_notepad WHERE job_id = ? ORDER BY key",
        )
        .bind(job_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    pub async fn notepad_render(&self, job_id: &str) -> Result<Option<String>> {
        let rows = self.notepad_list(job_id).await?;
        if rows.is_empty() {
            return Ok(None);
        }
        let body = rows
            .into_iter()
            .map(|(key, value)| format!("- {key}: {value}"))
            .collect::<Vec<_>>()
            .join("\n");
        Ok(Some(format!(
            "## Job notepad (persistent across runs)\n{body}\n"
        )))
    }

    pub async fn delete_notepad(&self, job_id: &str) -> Result<()> {
        sqlx::query("DELETE FROM cron_notepad WHERE job_id = ?")
            .bind(job_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn notepad_total(&self, job_id: &str) -> Result<usize> {
        let total: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(LENGTH(value)), 0) FROM cron_notepad WHERE job_id = ?",
        )
        .bind(job_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(total.max(0) as usize)
    }
}

pub fn db_path(paths: &PishPaths) -> std::path::PathBuf {
    paths.home.join("cron").join("cron.db")
}

/// Collapse volatile parts of an error so repeated failures share an incident.
pub fn error_signature(error: &str) -> String {
    static DURATION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\d+(\.\d+)?\s*(ms|secs?|seconds?|s|mins?|minutes?|m|hrs?|hours?|h)\b")
            .expect("static regex is valid")
    });
    static WHITESPACE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\s+").expect("static regex is valid"));
    let collapsed = WHITESPACE.replace_all(error.trim(), " ");
    let normalized = DURATION.replace_all(&collapsed, "<duration>").to_string();
    normalized.chars().take(200).collect()
}

fn incident_id(job_id: &str, signature: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(job_id.as_bytes());
    hasher.update(b"\n");
    hasher.update(signature.as_bytes());
    hex(&hasher.finalize())[..16].to_string()
}

pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn now() -> String {
    Utc::now().to_rfc3339()
}

/// Remove cron output files beyond the retention limit (0 keeps everything).
pub fn prune_output_dir(dir: &Path, retention: usize) -> Result<usize> {
    if retention == 0 {
        return Ok(0);
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err.into()),
    };
    let mut files: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("md"))
        .collect();
    if files.len() <= retention {
        return Ok(0);
    }
    files.sort();
    let remove_count = files.len() - retention;
    let mut removed = 0;
    for path in files.into_iter().take(remove_count) {
        if std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_paths(root: &Path) -> PishPaths {
        PishPaths {
            home: root.to_path_buf(),
            config: root.join("config.json"),
            db: root.join("state.db"),
            lock: root.join("pish.lock"),
            socket: root.join("pish.sock"),
            logs: root.join("logs"),
            memories: root.join("memories"),
            skills: root.join("skills"),
            attachments: root.join("attachments"),
        }
    }

    async fn store() -> (CronStore, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("pish-cron-store-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let paths = test_paths(&root);
        let store = CronStore::open(&paths).await.unwrap();
        (store, root)
    }

    #[tokio::test]
    async fn execution_recovery_marks_unknown() {
        let (store, root) = store().await;
        let running = store
            .create_execution("job-1", "tick", Some("2026-01-01T00:00:00+00:00"))
            .await
            .unwrap();
        store.mark_running(&running).await.unwrap();
        let claimed = store
            .create_execution("job-2", "manual", None)
            .await
            .unwrap();
        let done = store.create_execution("job-3", "tick", None).await.unwrap();
        store
            .finish_execution(&done, "completed", None, None, Some("delivered"), None)
            .await
            .unwrap();

        let recovered = store.recover_interrupted().await.unwrap();
        assert_eq!(recovered, 2);

        let rows = store.list_executions(None, 10).await.unwrap();
        let by_id = |id: &str| rows.iter().find(|row| row.id == id).unwrap();
        assert_eq!(by_id(&running).status, "unknown");
        assert!(
            by_id(&running)
                .error
                .as_deref()
                .unwrap()
                .contains("daemon restarted")
        );
        assert_eq!(by_id(&claimed).status, "unknown");
        assert_eq!(by_id(&done).status, "completed");

        let job_rows = store.list_executions(Some("job-1"), 10).await.unwrap();
        assert_eq!(job_rows.len(), 1);
        assert_eq!(
            job_rows[0].scheduled_instant.as_deref(),
            Some("2026-01-01T00:00:00+00:00")
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn execution_session_and_files_roundtrip() {
        let (store, root) = store().await;
        let id = store.create_execution("job-1", "tick", None).await.unwrap();
        store.set_execution_session(&id, "sess-1").await.unwrap();
        store
            .set_execution_files(&id, Some(r#"[{"id":"f1"}]"#))
            .await
            .unwrap();
        store
            .finish_execution(&id, "completed", None, None, Some("delivered"), Some("ok"))
            .await
            .unwrap();
        let row = store.get_execution(&id).await.unwrap().unwrap();
        assert_eq!(row.session_id.as_deref(), Some("sess-1"));
        assert_eq!(row.files_json.as_deref(), Some(r#"[{"id":"f1"}]"#));
        assert_eq!(row.result_text.as_deref(), Some("ok"));
        assert!(!row.session_cleared);
        let rows = store.list_executions(Some("job-1"), 10).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].session_id.as_deref(), Some("sess-1"));
        assert_eq!(rows[0].files_json.as_deref(), Some(r#"[{"id":"f1"}]"#));
        assert_eq!(rows[0].result_text.as_deref(), Some("ok"));
        store.set_execution_files(&id, None).await.unwrap();
        assert!(
            store
                .get_execution(&id)
                .await
                .unwrap()
                .unwrap()
                .files_json
                .is_none()
        );

        // Pruning the run session clears the transcript link and attachments
        // but keeps the result text readable in the execution ledger.
        store.clear_execution_session("sess-1").await.unwrap();
        let row = store.get_execution(&id).await.unwrap().unwrap();
        assert!(row.session_id.is_none());
        assert!(row.files_json.is_none());
        assert!(row.session_cleared);
        assert_eq!(row.result_text.as_deref(), Some("ok"));
        let rows = store
            .list_executions_for_jobs(&["job-1".to_string()], 10)
            .await
            .unwrap();
        assert_eq!(rows[0].result_text.as_deref(), Some("ok"));
        assert!(rows[0].session_cleared);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn legacy_execution_table_migrates_result_columns() {
        let root = std::env::temp_dir().join(format!("pish-cron-store-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("cron")).unwrap();
        let paths = test_paths(&root);
        let options = SqliteConnectOptions::new()
            .filename(db_path(&paths))
            .create_if_missing(true);
        let pool = SqlitePool::connect_with(options).await.unwrap();
        sqlx::query(
            "CREATE TABLE cron_executions (
                id TEXT PRIMARY KEY,
                job_id TEXT NOT NULL,
                source TEXT NOT NULL,
                status TEXT NOT NULL,
                scheduled_instant TEXT,
                claimed_at TEXT NOT NULL,
                started_at TEXT,
                finished_at TEXT,
                error TEXT,
                detail TEXT,
                delivery_outcome TEXT
            )",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO cron_executions
             (id, job_id, source, status, claimed_at, detail)
             VALUES ('legacy', 'job-1', 'tick', 'completed', '2026-01-01T00:00:00Z', 'legacy run')",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;

        let store = CronStore::open(&paths).await.unwrap();
        let row = store.get_execution("legacy").await.unwrap().unwrap();
        assert_eq!(row.status, "completed");
        assert_eq!(row.detail.as_deref(), Some("legacy run"));
        assert!(row.result_text.is_none());
        assert!(!row.session_cleared);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn missed_runs_are_booked_as_one_row() {
        let (store, root) = store().await;
        store
            .record_missed(
                "job-1",
                3,
                Some("2026-01-01T00:00:00+00:00"),
                "job was down",
            )
            .await
            .unwrap();
        let rows = store.list_executions(Some("job-1"), 10).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, "missed");
        assert!(rows[0].detail.as_deref().unwrap().contains("missed 3"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn parked_retry_does_not_suppress_the_final_alert() {
        let (store, root) = store().await;
        let parked = store
            .upsert_incident("job-2", "provider timeout after 30s", None, true)
            .await
            .unwrap();
        assert_eq!(parked, IncidentAction::Silent);
        let final_failure = store
            .upsert_incident("job-2", "provider timeout after 30s", None, false)
            .await
            .unwrap();
        assert_eq!(final_failure, IncidentAction::Alert);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn delivery_failure_incidents_dedupe_separately_from_run_failures() {
        let (store, root) = store().await;
        let run = store
            .upsert_incident("job-1", "provider timeout after 30s", None, false)
            .await
            .unwrap();
        assert_eq!(run, IncidentAction::Alert);
        let first = store
            .upsert_delivery_incident(
                "job-1",
                "network error for url (redacted)",
                Some(Duration::from_secs(3600)),
            )
            .await
            .unwrap();
        assert_eq!(first, IncidentAction::Alert);
        let second = store
            .upsert_delivery_incident(
                "job-1",
                "different transport failure",
                Some(Duration::from_secs(3600)),
            )
            .await
            .unwrap();
        assert_eq!(second, IncidentAction::Silent, "stable signature dedupes");
        let incidents = store.list_incidents(None).await.unwrap();
        assert_eq!(incidents.len(), 2);
        assert!(
            incidents
                .iter()
                .any(|incident| incident.failure_type == "delivery_failed"),
            "{incidents:?}"
        );

        // Closing only run failures leaves the delivery incident open.
        let closed = store
            .close_incidents_for_job_type("job-1", Some("run_failure"))
            .await
            .unwrap();
        assert_eq!(closed, 1);
        let incidents = store.list_incidents(None).await.unwrap();
        assert_eq!(
            incidents
                .iter()
                .find(|incident| incident.failure_type == "delivery_failed")
                .map(|incident| incident.state.as_str()),
            Some("alerted")
        );
        // A later successful delivery closes everything.
        store.close_incidents_for_job("job-1").await.unwrap();
        let incidents = store.list_incidents(None).await.unwrap();
        assert!(
            incidents
                .iter()
                .all(|incident| incident.state == "resolved"),
            "{incidents:?}"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn incidents_dedupe_and_resolve() {
        let (store, root) = store().await;
        let first = store
            .upsert_incident(
                "job-1",
                "provider timeout after 30s",
                Some(Duration::from_secs(3600)),
                false,
            )
            .await
            .unwrap();
        assert_eq!(first, IncidentAction::Alert);
        let second = store
            .upsert_incident(
                "job-1",
                "provider timeout after 45s",
                Some(Duration::from_secs(3600)),
                false,
            )
            .await
            .unwrap();
        assert_eq!(
            second,
            IncidentAction::Silent,
            "same signature repeats silently"
        );

        let incidents = store.list_incidents(None).await.unwrap();
        assert_eq!(incidents.len(), 1);
        assert_eq!(incidents[0].occurrences, 2);
        assert!(
            incidents[0].error_sig.contains("<duration>"),
            "{:?}",
            incidents[0]
        );

        let resolved = store.close_incidents_for_job("job-1").await.unwrap();
        assert_eq!(resolved, 1);
        let incidents = store.list_incidents(Some("resolved")).await.unwrap();
        assert_eq!(incidents.len(), 1);

        // A resolved incident reopens and alerts again.
        let third = store
            .upsert_incident("job-1", "provider timeout after 60s", None, false)
            .await
            .unwrap();
        assert_eq!(third, IncidentAction::Alert);
        let incidents = store.list_incidents(Some("alerted")).await.unwrap();
        assert_eq!(incidents.len(), 1);
        assert_eq!(incidents[0].occurrences, 3);

        assert!(store.ack_incident(&incidents[0].id).await.unwrap());
        let closed = store.list_incidents(Some("closed")).await.unwrap();
        assert_eq!(closed.len(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn notepad_roundtrip_and_caps() {
        let (store, root) = store().await;
        store
            .notepad_set("job-1", "last_seen", "abc")
            .await
            .unwrap();
        store
            .notepad_set("job-1", "last_seen", "def")
            .await
            .unwrap();
        assert_eq!(
            store
                .notepad_get("job-1", "last_seen")
                .await
                .unwrap()
                .as_deref(),
            Some("def")
        );
        let rendered = store.notepad_render("job-1").await.unwrap().unwrap();
        assert!(rendered.contains("## Job notepad"), "{rendered}");
        assert!(rendered.contains("- last_seen: def"), "{rendered}");

        assert!(
            store
                .notepad_set("job-1", "k", &"x".repeat(16 * 1024 + 1))
                .await
                .is_err()
        );
        assert!(
            store
                .notepad_set("job-1", &"k".repeat(129), "v")
                .await
                .is_err()
        );
        assert!(store.notepad_delete("job-1", "last_seen").await.unwrap());
        assert!(store.notepad_render("job-1").await.unwrap().is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn prune_keeps_newest_terminal_rows() {
        let (store, root) = store().await;
        for index in 0..3 {
            let id = store.create_execution("job", "tick", None).await.unwrap();
            store
                .finish_execution(
                    &id,
                    "completed",
                    None,
                    Some(&format!("run {index}")),
                    None,
                    None,
                )
                .await
                .unwrap();
        }
        let removed = store.prune_executions().await.unwrap();
        assert_eq!(removed, 0, "under the cap nothing is pruned");
        assert_eq!(store.list_executions(None, 10).await.unwrap().len(), 3);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn signatures_collapse_durations_and_whitespace() {
        assert_eq!(
            error_signature("  provider   timeout after 30s  "),
            "provider timeout after <duration>"
        );
        assert_eq!(
            error_signature("retry after 120 seconds failed"),
            "retry after <duration> failed"
        );
        let long = "x".repeat(500);
        assert_eq!(error_signature(&long).chars().count(), 200);
    }

    #[test]
    fn prune_output_keeps_newest_files() {
        let dir = std::env::temp_dir().join(format!("pish-cron-out-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        for index in 0..5 {
            std::fs::write(dir.join(format!("2026010{index}-000000-000.md")), b"x").unwrap();
        }
        let removed = prune_output_dir(&dir, 2).unwrap();
        assert_eq!(removed, 3);
        let remaining = std::fs::read_dir(&dir).unwrap().flatten().count();
        assert_eq!(remaining, 2);
        assert_eq!(prune_output_dir(&dir, 0).unwrap(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }
}
