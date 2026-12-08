use anyhow::{Context, Result};
use chrono::{SecondsFormat, Utc};
use sqlx::{
    FromRow, SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
};
use std::time::Duration;

use crate::paths::PishPaths;
use crate::usage::TokenUsage;

mod search_query;

#[derive(Debug, Clone, FromRow, serde::Serialize)]
pub struct SessionRow {
    pub id: String,
    pub title: String,
    pub model: String,
    pub system_prompt: String,
    /// `user`, `cron` or `ephemeral`; see `migrations/0017_session_kind.sql`.
    pub kind: String,
    pub created_at: String,
    pub updated_at: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub total_tokens: i64,
    pub active_turn: Option<String>,
    pub interrupted_at: Option<String>,
    pub cached_tokens: i64,
    pub reasoning_tokens: i64,
    pub estimated_cost_usd: f64,
    pub last_exit_reason: Option<String>,
    pub last_error: Option<String>,
    pub queue_paused: i64,
    pub compression_failures: i64,
    pub compression_cooldown_until: Option<String>,
    pub compression_ineffective: i64,
    pub compression_verdict_pending: i64,
    pub compression_last_error: Option<String>,
    pub reasoning_effort: Option<String>,
    /// Provider-reported prompt size anchored at a known history position.
    pub usage_anchor_json: Option<String>,
    /// Newest active message sequence, so a caller can record a replay baseline
    /// without fetching the last page of the transcript.
    pub last_seq: i64,
}

#[derive(Debug, Clone, Default, FromRow, serde::Serialize, serde::Deserialize)]
pub struct MessageRow {
    pub id: String,
    pub session_id: String,
    pub role: String,
    pub content: String,
    pub tool_calls: Option<String>,
    pub tool_call_id: Option<String>,
    pub name: Option<String>,
    pub seq: i64,
    pub created_at: String,
    pub finish_reason: Option<String>,
    pub tool_status: Option<String>,
    pub tool_duration_ms: Option<i64>,
    pub attachments_json: Option<String>,
    /// Raw thinking-mode `reasoning_content` returned with this assistant turn.
    /// Replayed verbatim; DeepSeek/Kimi require the field on later requests.
    pub reasoning_content: Option<String>,
    /// Wire field `reasoning_content` arrived on (`reasoning_content` or
    /// `reasoning`); replayed on the same field. `None` on pre-migration rows.
    pub reasoning_carrier: Option<String>,
    /// Rough token count of `role` + `content` + `tool_calls`, filled at write
    /// time so a budget never re-encodes the transcript. `None` on rows written
    /// before the column existed; the backfill fills those.
    pub rough_text_tokens: Option<i64>,
    /// Number of images in `attachments_json`, cached so token accounting never
    /// parses the JSON on the hot path.
    pub image_count: i64,
}

/// Borrow a stored message whether the caller holds rows outright (tests,
/// Kani proofs) or `Arc<MessageRow>` (a session snapshot).
pub trait MessageRef {
    fn message(&self) -> &MessageRow;
}

impl MessageRef for MessageRow {
    fn message(&self) -> &MessageRow {
        self
    }
}

impl MessageRef for std::sync::Arc<MessageRow> {
    fn message(&self) -> &MessageRow {
        self
    }
}

#[derive(Debug, Clone, FromRow, serde::Serialize)]
pub struct SearchRow {
    pub session_id: String,
    pub title: String,
    pub message_id: String,
    pub role: String,
    pub content: String,
    pub snippet: String,
    pub seq: i64,
    pub created_at: String,
}

/// Hit order, mirroring hermes: FTS relevance unless the caller asks for time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchSort {
    #[default]
    Relevance,
    Newest,
    Oldest,
}

/// Scope and paging for [`Store::search_messages`]. `Default` searches every
/// session by relevance from the first hit.
#[derive(Debug, Clone, Copy, Default)]
pub struct SearchOptions<'a> {
    /// Restrict hits to one session before the limit is applied.
    pub session_id: Option<&'a str>,
    pub sort: SearchSort,
    /// Hits to skip; a negative offset is zero.
    pub offset: i64,
}

/// One neighbouring message of a hit: content cut to 1_200 characters and
/// tool-call arguments to 200, with truncation flags so the caller knows what
/// was elided.
#[derive(Debug, Clone)]
pub struct MessagePreview {
    pub id: String,
    pub role: String,
    pub content: String,
    pub content_truncated: bool,
    /// Tool name for tool rows.
    pub name: Option<String>,
    /// Tool-call arguments JSON, cut to 200 characters.
    pub tool_calls: Option<String>,
    pub tool_calls_truncated: bool,
}

/// The messages immediately before and after one hit.
#[derive(Debug, Clone, Default)]
pub struct SearchNeighbors {
    pub before: Option<MessagePreview>,
    pub after: Option<MessagePreview>,
}

/// One queued Telegram delivery. The row is the ledger: a retry after a crash
/// must not send the same final answer twice.
#[derive(Debug, Clone, FromRow, serde::Serialize)]
pub struct TelegramOutboxRow {
    pub id: String,
    pub chat_id: i64,
    pub text: String,
    pub kind: String,
    pub status: String,
    pub attempts: i64,
    pub recovered: i64,
    pub next_attempt_at: String,
    pub last_error: Option<String>,
    pub telegram_message_id: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
    pub delivered_at: Option<String>,
}

#[derive(Debug, Clone, FromRow, serde::Serialize)]
pub struct TodoRow {
    pub id: String,
    pub session_id: String,
    pub content: String,
    pub status: String,
    pub parent: Option<String>,
    pub created_at: String,
}

pub struct NewTodo<'a> {
    pub id: Option<&'a str>,
    pub content: &'a str,
    pub status: &'a str,
    pub parent: Option<&'a str>,
}

pub struct NewMessage<'a> {
    pub role: &'a str,
    pub content: &'a str,
    pub tool_calls: Option<&'a str>,
    pub tool_call_id: Option<&'a str>,
    pub name: Option<&'a str>,
}

/// Extra bookkeeping persisted next to a message.
#[derive(Debug, Clone, Default)]
pub struct MessageMeta {
    pub finish_reason: Option<String>,
    pub tool_status: Option<String>,
    pub tool_duration_ms: Option<i64>,
    pub attachments_json: Option<String>,
    pub reasoning_content: Option<String>,
    pub reasoning_carrier: Option<crate::reasoning::ReasoningCarrier>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionStatus {
    Queued,
    Started,
    Completed,
    Failed,
    Interrupted,
    Cancelled,
    Unknown,
}

impl AdmissionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Started => "started",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
            Self::Cancelled => "cancelled",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, FromRow, serde::Serialize)]
pub struct AdmissionRow {
    pub id: String,
    pub session_id: String,
    pub submission_id: String,
    pub seq: i64,
    pub status: String,
    pub text: String,
    pub origin: Option<String>,
    pub kind: String,
    pub images_json: String,
    pub turn_id: Option<String>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub error: Option<String>,
    pub exit_reason: Option<String>,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub reasoning_tokens: i64,
    pub estimated_cost_usd: f64,
}

pub struct SubmitAdmission<'a> {
    pub id: &'a str,
    pub session_id: &'a str,
    pub submission_id: &'a str,
    pub text: &'a str,
    pub origin: Option<&'a str>,
    pub kind: &'a str,
    pub images_json: &'a str,
}

#[derive(Debug, Clone)]
pub struct SessionLease {
    pub session_id: String,
    pub holder: String,
    pub generation: i64,
    pub expires_at: String,
}

#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub struct UsageTotals {
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub total_tokens: i64,
    pub cached_tokens: i64,
    pub reasoning_tokens: i64,
    pub estimated_cost_usd: f64,
}

#[derive(Debug, Default)]
pub struct RecoveryReport {
    pub paused_sessions: Vec<String>,
    pub queued: Vec<AdmissionRow>,
}

const RECOVERY_NOTICE: &str = "[pish 通知] 上一回合因 daemon 中断结束。未完成的工具调用在回放时会标记为结果未知；请检查当前状态再 /discard。";

fn lease_expiry(ttl: Duration) -> String {
    let millis = ttl.as_millis().min(i64::MAX as u128) as i64;
    (Utc::now() + chrono::Duration::milliseconds(millis))
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
}

/// `(id, role, content, tool_calls, attachments_json)` for the token backfill.
type BackfillRow = (String, String, String, Option<String>, Option<String>);

impl Store {
    pub async fn open(paths: &PishPaths) -> Result<Self> {
        let options = SqliteConnectOptions::new()
            .filename(&paths.db)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5))
            .foreign_keys(true);

        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .with_context(|| format!("打开数据库失败: {}", paths.db.display()))?;

        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .context("运行数据库迁移失败")?;
        crate::paths::restrict_path(&paths.db);

        let store = Self { pool };
        // A stale token cache only costs accuracy, never correctness: a failed
        // backfill falls back to computing the count on demand.
        if let Err(err) = store.backfill_message_token_metadata().await {
            log::warn!("回填消息 token 元数据失败: {err:#}");
        }
        Ok(store)
    }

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
             WHERE (? = 1 OR kind <> 'cron')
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

    pub async fn count_compression_summaries(&self, session_id: &str) -> Result<u64> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM messages WHERE session_id = ? AND role = 'summary'",
        )
        .bind(session_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(count.max(0) as u64)
    }

    pub async fn add_usage(&self, id: &str, usage: &TokenUsage, cost: f64) -> Result<()> {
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
        .bind(now())
        .bind(id)
        .execute(&self.pool)
        .await?;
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
                "INSERT INTO messages (id, session_id, role, content, seq, created_at)
                 VALUES (?, ?, 'user', ?, ?, ?)",
            )
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(session_id)
            .bind(RECOVERY_NOTICE)
            .bind(seq)
            .bind(&timestamp)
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

        let queued = sqlx::query_as::<_, AdmissionRow>(
            "SELECT id, session_id, submission_id, seq, status, text, origin, kind, images_json,
                    turn_id, created_at, started_at, finished_at, error, exit_reason,
                    prompt_tokens, completion_tokens, cached_tokens, reasoning_tokens,
                    estimated_cost_usd
             FROM turn_admissions WHERE status = ? ORDER BY session_id, seq",
        )
        .bind(AdmissionStatus::Queued.as_str())
        .fetch_all(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(RecoveryReport {
            paused_sessions,
            queued,
        })
    }

    pub async fn resolve_unknown(&self, session_id: &str) -> Result<usize> {
        let timestamp = now();
        let result = sqlx::query(
            "UPDATE turn_admissions SET status = 'interrupted', finished_at = ?
             WHERE session_id = ? AND status = 'unknown'",
        )
        .bind(&timestamp)
        .bind(session_id)
        .execute(&self.pool)
        .await?;
        sqlx::query("UPDATE sessions SET queue_paused = 0, updated_at = ? WHERE id = ?")
            .bind(&timestamp)
            .bind(session_id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() as usize)
    }

    pub async fn enqueue_admission(
        &self,
        submit: SubmitAdmission<'_>,
    ) -> Result<(AdmissionRow, bool)> {
        let mut tx = self.pool.begin().await?;
        let existing = sqlx::query_as::<_, AdmissionRow>(
            "SELECT id, session_id, submission_id, seq, status, text, origin, kind, images_json,
                    turn_id, created_at, started_at, finished_at, error, exit_reason,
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
              created_at)
             VALUES (?, ?, ?, ?, 'queued', ?, ?, ?, ?, ?)",
        )
        .bind(submit.id)
        .bind(submit.session_id)
        .bind(submit.submission_id)
        .bind(seq)
        .bind(submit.text)
        .bind(submit.origin)
        .bind(submit.kind)
        .bind(submit.images_json)
        .bind(&timestamp)
        .execute(&mut *tx)
        .await?;
        let row = sqlx::query_as::<_, AdmissionRow>(
            "SELECT id, session_id, submission_id, seq, status, text, origin, kind, images_json,
                    turn_id, created_at, started_at, finished_at, error, exit_reason,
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

    #[allow(dead_code)] // Operational/debug lookup.
    pub async fn get_admission(&self, id: &str) -> Result<Option<AdmissionRow>> {
        let row = sqlx::query_as::<_, AdmissionRow>(
            "SELECT id, session_id, submission_id, seq, status, text, origin, kind, images_json,
                    turn_id, created_at, started_at, finished_at, error, exit_reason,
                    prompt_tokens, completion_tokens, cached_tokens, reasoning_tokens,
                    estimated_cost_usd
             FROM turn_admissions WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    #[allow(dead_code)] // Used by recovery tests and queue inspection.
    pub async fn queued_admissions(&self, session_id: &str) -> Result<Vec<AdmissionRow>> {
        let rows = sqlx::query_as::<_, AdmissionRow>(
            "SELECT id, session_id, submission_id, seq, status, text, origin, kind, images_json,
                    turn_id, created_at, started_at, finished_at, error, exit_reason,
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

    pub async fn acquire_turn_lease(
        &self,
        session_id: &str,
        holder: &str,
        ttl: Duration,
    ) -> Result<Option<SessionLease>> {
        let mut tx = self.pool.begin().await?;
        let existing: Option<(String, i64, String)> = sqlx::query_as(
            "SELECT holder, generation, expires_at FROM session_turn_leases WHERE session_id = ?",
        )
        .bind(session_id)
        .fetch_optional(&mut *tx)
        .await?;
        let timestamp = now();
        let expires_at = lease_expiry(ttl);
        let lease = match existing {
            None => {
                sqlx::query(
                    "INSERT INTO session_turn_leases
                     (session_id, holder, generation, expires_at, acquired_at)
                     VALUES (?, ?, 1, ?, ?)",
                )
                .bind(session_id)
                .bind(holder)
                .bind(&expires_at)
                .bind(&timestamp)
                .execute(&mut *tx)
                .await?;
                SessionLease {
                    session_id: session_id.to_string(),
                    holder: holder.to_string(),
                    generation: 1,
                    expires_at,
                }
            }
            Some((current_holder, generation, _current_expiry)) if current_holder == holder => {
                sqlx::query("UPDATE session_turn_leases SET expires_at = ? WHERE session_id = ?")
                    .bind(&expires_at)
                    .bind(session_id)
                    .execute(&mut *tx)
                    .await?;
                SessionLease {
                    session_id: session_id.to_string(),
                    holder: holder.to_string(),
                    generation,
                    expires_at,
                }
            }
            Some((_, generation, current_expiry)) if current_expiry <= timestamp => {
                let generation = generation + 1;
                sqlx::query(
                    "UPDATE session_turn_leases SET holder = ?, generation = ?, expires_at = ?,
                        acquired_at = ? WHERE session_id = ?",
                )
                .bind(holder)
                .bind(generation)
                .bind(&expires_at)
                .bind(&timestamp)
                .bind(session_id)
                .execute(&mut *tx)
                .await?;
                SessionLease {
                    session_id: session_id.to_string(),
                    holder: holder.to_string(),
                    generation,
                    expires_at,
                }
            }
            Some(_) => {
                tx.commit().await?;
                return Ok(None);
            }
        };
        tx.commit().await?;
        Ok(Some(lease))
    }

    pub async fn refresh_turn_lease(&self, lease: &SessionLease, ttl: Duration) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE session_turn_leases SET expires_at = ?
             WHERE session_id = ? AND holder = ? AND generation = ?",
        )
        .bind(lease_expiry(ttl))
        .bind(&lease.session_id)
        .bind(&lease.holder)
        .bind(lease.generation)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn release_turn_lease(&self, lease: &SessionLease) -> Result<()> {
        sqlx::query(
            "DELETE FROM session_turn_leases
             WHERE session_id = ? AND holder = ? AND generation = ?",
        )
        .bind(&lease.session_id)
        .bind(&lease.holder)
        .bind(lease.generation)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn clear_turn_lease(&self, session_id: &str) -> Result<()> {
        sqlx::query("DELETE FROM session_turn_leases WHERE session_id = ?")
            .bind(session_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn clear_all_turn_leases(&self) -> Result<()> {
        sqlx::query("DELETE FROM session_turn_leases")
            .execute(&self.pool)
            .await?;
        Ok(())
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

    #[allow(dead_code)] // Stable API used by message writers and tests.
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
    pub async fn search_messages(
        &self,
        query: &str,
        limit: i64,
        options: SearchOptions<'_>,
    ) -> Result<Vec<SearchRow>> {
        let compiled = search_query::compile(query);
        if limit <= 0 || compiled.exact.is_empty() {
            return Ok(Vec::new());
        }

        if compiled.cjk {
            if compiled.trigram_route_ok() {
                match self.search_trigram(&compiled.trigram, limit, options).await {
                    // An empty page at offset > 0 means the trigram route is
                    // exhausted; swapping to LIKE there would change ordering
                    // and surface rows the earlier pages never showed.
                    Ok(rows) if !rows.is_empty() || options.offset > 0 => return Ok(rows),
                    Ok(_) => {}
                    Err(err) => log::warn!("trigram 搜索失败，回退 LIKE: {err:#}"),
                }
            }
            return self.search_like(&compiled.units, limit, options).await;
        }

        match self.search_fts(&compiled.exact, limit, options).await {
            Ok(rows) if !rows.is_empty() => return Ok(rows),
            Ok(_) => {}
            Err(err) => {
                log::warn!("FTS 搜索失败，回退 LIKE: {err:#}");
                return self.search_like(&compiled.units, limit, options).await;
            }
        }
        if compiled.trigram_eligible() {
            match self.search_trigram(&compiled.trigram, limit, options).await {
                Ok(rows) if !rows.is_empty() => return Ok(rows),
                Ok(_) => {}
                Err(err) => log::warn!("trigram 搜索失败: {err:#}"),
            }
        }
        if let Some(any_term) = compiled.any_term.as_deref() {
            match self.search_fts(any_term, limit, options).await {
                Ok(rows) if !rows.is_empty() => return Ok(rows),
                Ok(_) => {}
                Err(err) => log::warn!("逐词 OR 搜索失败: {err:#}"),
            }
        }
        Ok(Vec::new())
    }

    /// The message immediately before and after each hit, keyed by hit message
    /// id, in one query: a page of hits never costs a query per hit.
    pub async fn load_search_neighbors(
        &self,
        anchors: &[String],
    ) -> Result<std::collections::HashMap<String, SearchNeighbors>> {
        #[derive(sqlx::FromRow)]
        struct NeighborRow {
            side: String,
            anchor_id: String,
            id: String,
            role: String,
            content: String,
            content_truncated: i64,
            name: Option<String>,
            tool_calls: Option<String>,
            tool_calls_truncated: i64,
        }

        let mut neighbors = std::collections::HashMap::with_capacity(anchors.len());
        if anchors.is_empty() {
            return Ok(neighbors);
        }
        let placeholders = std::iter::repeat_n("(?)", anchors.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "WITH anchors(id) AS (VALUES {placeholders}),
             prev AS (
                 SELECT a.id AS anchor_id, p.id AS id, p.role AS role,
                        substr(p.content, 1, 1200) AS content,
                        length(p.content) > 1200 AS content_truncated,
                        p.name AS name,
                        CASE WHEN p.tool_calls IS NULL THEN NULL
                             ELSE substr(p.tool_calls, 1, 200) END AS tool_calls,
                        CASE WHEN p.tool_calls IS NULL THEN 0
                             ELSE length(p.tool_calls) > 200 END AS tool_calls_truncated
                 FROM anchors
                 JOIN messages a ON a.id = anchors.id
                 JOIN messages p ON p.rowid = (
                     SELECT q.rowid FROM messages q
                     WHERE q.session_id = a.session_id AND q.seq < a.seq
                     ORDER BY q.seq DESC LIMIT 1)
             ),
             nxt AS (
                 SELECT a.id AS anchor_id, n.id AS id, n.role AS role,
                        substr(n.content, 1, 1200) AS content,
                        length(n.content) > 1200 AS content_truncated,
                        n.name AS name,
                        CASE WHEN n.tool_calls IS NULL THEN NULL
                             ELSE substr(n.tool_calls, 1, 200) END AS tool_calls,
                        CASE WHEN n.tool_calls IS NULL THEN 0
                             ELSE length(n.tool_calls) > 200 END AS tool_calls_truncated
                 FROM anchors
                 JOIN messages a ON a.id = anchors.id
                 JOIN messages n ON n.rowid = (
                     SELECT q.rowid FROM messages q
                     WHERE q.session_id = a.session_id AND q.seq > a.seq
                     ORDER BY q.seq ASC LIMIT 1)
             )
             SELECT 'before' AS side, anchor_id, id, role, content,
                    content_truncated, name, tool_calls, tool_calls_truncated FROM prev
             UNION ALL
             SELECT 'after' AS side, anchor_id, id, role, content,
                    content_truncated, name, tool_calls, tool_calls_truncated FROM nxt"
        );
        let mut query = sqlx::query_as::<_, NeighborRow>(sqlx::AssertSqlSafe(sql.as_str()));
        for anchor in anchors {
            query = query.bind(anchor);
        }
        for row in query.fetch_all(&self.pool).await? {
            let entry: &mut SearchNeighbors = neighbors.entry(row.anchor_id).or_default();
            let preview = MessagePreview {
                id: row.id,
                role: row.role,
                content: row.content,
                content_truncated: row.content_truncated != 0,
                name: row.name,
                tool_calls: row.tool_calls,
                tool_calls_truncated: row.tool_calls_truncated != 0,
            };
            match row.side.as_str() {
                "before" => entry.before = Some(preview),
                _ => entry.after = Some(preview),
            }
        }
        Ok(neighbors)
    }

    async fn search_fts(
        &self,
        expression: &str,
        limit: i64,
        options: SearchOptions<'_>,
    ) -> Result<Vec<SearchRow>> {
        self.search_index("messages_fts", expression, limit, options)
            .await
    }

    async fn search_trigram(
        &self,
        expression: &str,
        limit: i64,
        options: SearchOptions<'_>,
    ) -> Result<Vec<SearchRow>> {
        self.search_index("messages_fts_trigram", expression, limit, options)
            .await
    }

    /// One FTS5 index read; only the index name (and therefore its `rank`
    /// column) differs between the word index and the trigram index.
    async fn search_index(
        &self,
        index: &str,
        expression: &str,
        limit: i64,
        options: SearchOptions<'_>,
    ) -> Result<Vec<SearchRow>> {
        let order = match options.sort {
            SearchSort::Relevance => format!("{index}.rank"),
            SearchSort::Newest => format!("m.created_at DESC, m.seq DESC, {index}.rank"),
            SearchSort::Oldest => format!("m.created_at ASC, m.seq ASC, {index}.rank"),
        };
        let sql = format!(
            "SELECT m.session_id, s.title, m.id AS message_id, m.role,
                    substr(m.content, 1, 4001) AS content,
                    snippet({index}, 0, '[', ']', ' … ', 12) AS snippet,
                    m.seq, m.created_at
             FROM {index}
             JOIN messages m ON m.rowid = {index}.rowid
             JOIN sessions s ON s.id = m.session_id
             WHERE {index} MATCH ? AND (? IS NULL OR m.session_id = ?)
             ORDER BY {order}
             LIMIT ? OFFSET ?"
        );
        let rows = sqlx::query_as::<_, SearchRow>(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(expression)
            .bind(options.session_id)
            .bind(options.session_id)
            .bind(limit)
            .bind(options.offset.max(0))
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    async fn search_like(
        &self,
        terms: &[String],
        limit: i64,
        options: SearchOptions<'_>,
    ) -> Result<Vec<SearchRow>> {
        let Some(first) = terms.first() else {
            return Ok(Vec::new());
        };
        let order = match options.sort {
            SearchSort::Oldest => "m.created_at ASC, m.seq ASC",
            _ => "m.created_at DESC, m.seq DESC",
        };
        let mut sql = String::from(
            "SELECT m.session_id, s.title, m.id AS message_id, m.role,
                    substr(m.content, 1, 4001) AS content,
                    substr(m.content, max(1, instr(m.content, ?) - 40), 120) AS snippet,
                    m.seq, m.created_at
             FROM messages m
             JOIN sessions s ON s.id = m.session_id
             WHERE (? IS NULL OR m.session_id = ?) AND (",
        );
        for (index, _) in terms.iter().enumerate() {
            if index > 0 {
                sql.push_str(" OR ");
            }
            sql.push_str("m.content LIKE ? ESCAPE '\\'");
        }
        sql.push_str(&format!(") ORDER BY {order} LIMIT ? OFFSET ?"));

        // 动态部分只有 LIKE 占位符的数量；查询词全部走 bind，不拼接用户输入。
        let mut statement = sqlx::query_as::<_, SearchRow>(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(first.as_str())
            .bind(options.session_id)
            .bind(options.session_id);
        for term in terms {
            statement = statement.bind(like_pattern(term));
        }
        let rows = statement
            .bind(limit)
            .bind(options.offset.max(0))
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    pub async fn update_system_prompt(&self, id: &str, system_prompt: &str) -> Result<()> {
        sqlx::query("UPDATE sessions SET system_prompt = ?, updated_at = ? WHERE id = ?")
            .bind(system_prompt)
            .bind(now())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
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
        loop {
            let rows: Vec<BackfillRow> = sqlx::query_as(
                "SELECT id, role, content, tool_calls, attachments_json
                     FROM messages WHERE rough_text_tokens IS NULL LIMIT 500",
            )
            .fetch_all(&self.pool)
            .await?;
            if rows.is_empty() {
                return Ok(total);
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

    pub async fn delete_session(&self, id: &str) -> Result<()> {
        sqlx::query("DELETE FROM sessions WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn enqueue_telegram_message(
        &self,
        chat_id: i64,
        text: &str,
        kind: &str,
    ) -> Result<TelegramOutboxRow> {
        let id = uuid::Uuid::new_v4().to_string();
        let now = now();
        sqlx::query(
            "INSERT INTO telegram_outbox
             (id, chat_id, text, kind, status, attempts, recovered, next_attempt_at,
              created_at, updated_at)
             VALUES (?, ?, ?, ?, 'pending', 0, 0, ?, ?, ?)",
        )
        .bind(&id)
        .bind(chat_id)
        .bind(text)
        .bind(kind)
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(TelegramOutboxRow {
            id,
            chat_id,
            text: text.to_string(),
            kind: kind.to_string(),
            status: "pending".to_string(),
            attempts: 0,
            recovered: 0,
            next_attempt_at: now.clone(),
            last_error: None,
            telegram_message_id: None,
            created_at: now.clone(),
            updated_at: now,
            delivered_at: None,
        })
    }

    #[cfg(test)] // The send path takes the row it already has.
    pub async fn get_telegram_message(&self, id: &str) -> Result<Option<TelegramOutboxRow>> {
        let row = sqlx::query_as::<_, TelegramOutboxRow>(
            "SELECT id, chat_id, text, kind, status, attempts, recovered, next_attempt_at,
                    last_error, telegram_message_id, created_at, updated_at, delivered_at
             FROM telegram_outbox WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// The body the bot itself delivered as this Telegram message.
    ///
    /// `sendRichMessage` does not echo the text back, so quoting such a message
    /// can only be resolved from the delivery record.
    pub async fn telegram_outbox_text(
        &self,
        chat_id: i64,
        message_id: i64,
    ) -> Result<Option<String>> {
        let text = sqlx::query_scalar(
            "SELECT text FROM telegram_outbox
             WHERE chat_id = ? AND telegram_message_id = ?
             ORDER BY delivered_at DESC LIMIT 1",
        )
        .bind(chat_id)
        .bind(message_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(text)
    }

    /// Take ownership of a pending row. False means another worker already did.
    pub async fn claim_telegram_message(&self, id: &str) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE telegram_outbox SET status = 'sending', updated_at = ?
             WHERE id = ? AND status = 'pending'",
        )
        .bind(now())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn mark_telegram_delivered(
        &self,
        id: &str,
        telegram_message_id: Option<i64>,
    ) -> Result<()> {
        let now = now();
        sqlx::query(
            "UPDATE telegram_outbox
             SET status = 'delivered', telegram_message_id = ?, last_error = NULL,
                 delivered_at = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(telegram_message_id)
        .bind(&now)
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn mark_telegram_retry(
        &self,
        id: &str,
        next_attempt_at: &str,
        error: &str,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE telegram_outbox
             SET status = 'pending', attempts = attempts + 1, next_attempt_at = ?,
                 last_error = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(next_attempt_at)
        .bind(error)
        .bind(now())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn mark_telegram_abandoned(&self, id: &str, error: &str) -> Result<()> {
        sqlx::query(
            "UPDATE telegram_outbox
             SET status = 'abandoned', attempts = attempts + 1, last_error = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(error)
        .bind(now())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn due_telegram_messages(
        &self,
        now: &str,
        limit: usize,
    ) -> Result<Vec<TelegramOutboxRow>> {
        let rows = sqlx::query_as::<_, TelegramOutboxRow>(
            "SELECT id, chat_id, text, kind, status, attempts, recovered, next_attempt_at,
                    last_error, telegram_message_id, created_at, updated_at, delivered_at
             FROM telegram_outbox
             WHERE status = 'pending' AND next_attempt_at <= ?
             ORDER BY next_attempt_at ASC
             LIMIT ?",
        )
        .bind(now)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Rows left in `sending` by a crash go back to the queue, marked so the
    /// redelivery says it may be a duplicate.
    pub async fn recover_sending_telegram_messages(&self, now: &str) -> Result<usize> {
        let result = sqlx::query(
            "UPDATE telegram_outbox
             SET status = 'pending', recovered = 1, updated_at = ?
             WHERE status = 'sending'",
        )
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() as usize)
    }

    pub async fn prune_telegram_outbox(&self, now: &str) -> Result<usize> {
        let current = now
            .parse::<chrono::DateTime<Utc>>()
            .unwrap_or_else(|_| Utc::now());
        let delivered_cutoff =
            (current - chrono::Duration::days(7)).to_rfc3339_opts(SecondsFormat::Millis, true);
        let abandoned_cutoff =
            (current - chrono::Duration::days(30)).to_rfc3339_opts(SecondsFormat::Millis, true);
        let result = sqlx::query(
            "DELETE FROM telegram_outbox
             WHERE (status = 'delivered' AND delivered_at < ?)
                OR (status = 'abandoned' AND updated_at < ?)",
        )
        .bind(delivered_cutoff)
        .bind(abandoned_cutoff)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() as usize)
    }

    pub async fn get_route(&self, route: &str) -> Result<Option<String>> {
        let session_id: Option<String> =
            sqlx::query_scalar("SELECT session_id FROM routes WHERE route = ?")
                .bind(route)
                .fetch_optional(&self.pool)
                .await?;
        Ok(session_id)
    }

    pub async fn delete_route(&self, route: &str) -> Result<()> {
        sqlx::query("DELETE FROM routes WHERE route = ?")
            .bind(route)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn set_route(&self, route: &str, session_id: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO routes (route, session_id, updated_at)
             VALUES (?, ?, ?)
             ON CONFLICT(route) DO UPDATE SET
                 session_id = excluded.session_id,
                 updated_at = excluded.updated_at",
        )
        .bind(route)
        .bind(session_id)
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn list_todos(&self, session_id: &str) -> Result<Vec<TodoRow>> {
        let rows = sqlx::query_as::<_, TodoRow>(
            "SELECT id, session_id, content, status, parent, created_at
             FROM todos WHERE session_id = ?
             ORDER BY position ASC, created_at ASC, id ASC",
        )
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Replace the whole list atomically: the delete and the inserts share one
    /// transaction, so a failed insert leaves the previous list intact.
    pub async fn replace_todos(
        &self,
        session_id: &str,
        items: &[NewTodo<'_>],
    ) -> Result<Vec<TodoRow>> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM todos WHERE session_id = ?")
            .bind(session_id)
            .execute(&mut *tx)
            .await?;
        for (position, item) in items.iter().enumerate() {
            let id = item
                .id
                .map(ToString::to_string)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            sqlx::query(
                "INSERT INTO todos (id, session_id, content, status, parent, position, created_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&id)
            .bind(session_id)
            .bind(item.content)
            .bind(item.status)
            .bind(item.parent)
            .bind(position as i64)
            .bind(now())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        self.list_todos(session_id).await
    }
}

fn like_pattern(term: &str) -> String {
    let mut pattern = String::with_capacity(term.len() + 2);
    pattern.push('%');
    for ch in term.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern.push('%');
    pattern
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    pub(super) fn test_paths(dir: &Path) -> PishPaths {
        PishPaths {
            home: dir.to_path_buf(),
            config: dir.join("config.json"),
            db: dir.join("state.db"),
            lock: dir.join("pish.lock"),
            socket: dir.join("pish.sock"),
            logs: dir.join("logs"),
            memories: dir.join("memories"),
            skills: dir.join("skills"),
            attachments: dir.join("attachments"),
        }
    }

    #[tokio::test]
    async fn archived_messages_stay_searchable_but_leave_active_history() {
        let dir = std::env::temp_dir().join(format!("pish-store-archive-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = test_paths(&dir);
        let store = Store::open(&paths).await.unwrap();
        store
            .create_session("s1", "Archive", "mock", "system")
            .await
            .unwrap();
        for (index, content) in [(0, "old-searchable-token"), (1, "old-second"), (2, "tail")] {
            store
                .insert_message(
                    &format!("m{index}"),
                    "s1",
                    NewMessage {
                        role: if index == 0 { "user" } else { "assistant" },
                        content,
                        tool_calls: None,
                        tool_call_id: None,
                        name: None,
                    },
                )
                .await
                .unwrap();
        }
        store
            .replace_range_with_summary("s1", 1, 3, "summary")
            .await
            .unwrap();

        let active = store.load_messages("s1").await.unwrap();
        assert!(active.iter().any(|message| message.role == "summary"));
        assert_eq!(active.len(), 2, "summary + one tail row");
        let hits = store
            .search_messages("old-searchable-token", 10, SearchOptions::default())
            .await
            .unwrap();
        assert_eq!(hits.len(), 1, "archived rows must remain in FTS");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn session_search_hits_are_readable() {
        let dir = std::env::temp_dir().join(format!("pish-store-scroll-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&test_paths(&dir)).await.unwrap();
        store
            .create_session("s1", "Scroll", "mock", "system")
            .await
            .unwrap();
        for index in 0..150 {
            let content = if index == 0 {
                "old-searchable-token first".to_string()
            } else {
                format!("row {index}")
            };
            store
                .insert_message(
                    &format!("m{index}"),
                    "s1",
                    NewMessage {
                        role: if index % 2 == 0 { "user" } else { "assistant" },
                        content: &content,
                        tool_calls: None,
                        tool_call_id: None,
                        name: None,
                    },
                )
                .await
                .unwrap();
        }

        let hits = store
            .search_messages("old-searchable-token", 10, SearchOptions::default())
            .await
            .unwrap();
        assert_eq!(hits.len(), 1, "the oldest row must stay searchable");
        let hit = &hits[0];
        assert_eq!(hit.message_id, "m0");
        assert_eq!(hit.role, "user");
        assert!(hit.content.contains("old-searchable-token"));

        let around = store
            .load_messages_around("s1", &hit.message_id, 5)
            .await
            .unwrap();
        assert_eq!(around.len(), 6, "anchor plus five neighbours");
        assert_eq!(around[0].id, "m0");
        assert_eq!(around[5].id, "m5");
        assert!(
            store
                .load_messages_around("s1", "missing", 5)
                .await
                .unwrap()
                .is_empty()
        );

        let older = store.load_messages_before("s1", 141, 100).await.unwrap();
        assert_eq!(older.len(), 100);
        assert_eq!(older.first().unwrap().seq, 41);
        assert_eq!(older.last().unwrap().seq, 140);
        assert!(older.windows(2).all(|pair| pair[0].seq < pair[1].seq));

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn telegram_outbox_prunes_old_rows_only() {
        let dir = std::env::temp_dir().join(format!("pish-outbox-prune-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&test_paths(&dir)).await.unwrap();
        let delivered = store
            .enqueue_telegram_message(42, "old delivered", "final")
            .await
            .unwrap();
        let abandoned = store
            .enqueue_telegram_message(42, "old abandoned", "final")
            .await
            .unwrap();
        let pending = store
            .enqueue_telegram_message(42, "still pending", "final")
            .await
            .unwrap();
        store
            .mark_telegram_delivered(&delivered.id, Some(1))
            .await
            .unwrap();
        store
            .mark_telegram_abandoned(&abandoned.id, "boom")
            .await
            .unwrap();

        let current = Utc::now();
        let now = current.to_rfc3339_opts(SecondsFormat::Millis, true);
        assert_eq!(store.prune_telegram_outbox(&now).await.unwrap(), 0);

        let old =
            (current - chrono::Duration::days(40)).to_rfc3339_opts(SecondsFormat::Millis, true);
        sqlx::query("UPDATE telegram_outbox SET delivered_at = ? WHERE id = ?")
            .bind(&old)
            .bind(&delivered.id)
            .execute(&store.pool)
            .await
            .unwrap();
        sqlx::query("UPDATE telegram_outbox SET updated_at = ? WHERE id = ?")
            .bind(&old)
            .bind(&abandoned.id)
            .execute(&store.pool)
            .await
            .unwrap();

        assert_eq!(store.prune_telegram_outbox(&now).await.unwrap(), 2);
        assert!(
            store
                .get_telegram_message(&pending.id)
                .await
                .unwrap()
                .is_some(),
            "pending rows must survive a prune"
        );

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn replace_todos_is_atomic_and_returns_full_list() {
        let dir = std::env::temp_dir().join(format!("pish-todos-v2-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&test_paths(&dir)).await.unwrap();
        store
            .create_session("s1", "todos", "mock", "system")
            .await
            .unwrap();

        let rows = store
            .replace_todos(
                "s1",
                &[
                    NewTodo {
                        id: Some("t1"),
                        content: "设计",
                        status: "in_progress",
                        parent: None,
                    },
                    NewTodo {
                        id: Some("t2"),
                        content: "实现",
                        status: "pending",
                        parent: Some("t1"),
                    },
                ],
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "t1");
        assert_eq!(rows[0].status, "in_progress");
        assert!(rows[0].parent.is_none());
        assert_eq!(rows[1].id, "t2");
        assert_eq!(rows[1].parent.as_deref(), Some("t1"));

        let cleared = store.replace_todos("s1", &[]).await.unwrap();
        assert!(cleared.is_empty());
        assert!(store.list_todos("s1").await.unwrap().is_empty());

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn clear_interrupted_clears_the_marker() {
        let dir = std::env::temp_dir().join(format!("pish-store-clear-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = test_paths(&dir);
        let store = Store::open(&paths).await.unwrap();
        store
            .create_session("s1", "Interrupted", "mock", "system")
            .await
            .unwrap();
        let (admission, _) = store
            .enqueue_admission(SubmitAdmission {
                id: "a1",
                session_id: "s1",
                submission_id: "sub1",
                text: "hello",
                origin: None,
                kind: "user",
                images_json: "[]",
            })
            .await
            .unwrap();
        store
            .mark_admission_started(&admission.id, "turn-1")
            .await
            .unwrap();
        let report = store.recover_turn_runtime().await.unwrap();
        assert_eq!(report.paused_sessions, vec!["s1".to_string()]);
        let row = store.get_session("s1").await.unwrap().unwrap();
        assert!(row.interrupted_at.is_some());
        assert_eq!(row.queue_paused, 1);
        assert_eq!(store.resolve_unknown("s1").await.unwrap(), 1);
        assert_eq!(
            store.get_session("s1").await.unwrap().unwrap().queue_paused,
            0
        );
        store.clear_interrupted("s1").await.unwrap();
        assert!(
            store
                .get_session("s1")
                .await
                .unwrap()
                .unwrap()
                .interrupted_at
                .is_none()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn fts_usage_and_recovery() {
        let dir = std::env::temp_dir().join(format!("pish-store-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = test_paths(&dir);
        let store = Store::open(&paths).await.unwrap();
        store
            .create_session("s1", "Search Test", "mock", "system")
            .await
            .unwrap();
        store
            .insert_message(
                "m1",
                "s1",
                NewMessage {
                    role: "user",
                    content: "unique-token alpha",
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                },
            )
            .await
            .unwrap();

        let hits = store
            .search_messages("unique-token", 10, SearchOptions::default())
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, "s1");
        assert!(hits[0].snippet.contains("unique-token"));

        store
            .add_usage("s1", &TokenUsage::new(3, 4), 0.5)
            .await
            .unwrap();
        let totals = store.usage_totals().await.unwrap();
        assert_eq!(totals.prompt_tokens, 3);
        assert_eq!(totals.completion_tokens, 4);
        assert_eq!(totals.total_tokens, 7);
        assert!((totals.estimated_cost_usd - 0.5).abs() < 1e-9);
        assert_eq!(store.session_count().await.unwrap(), 1);

        let (admission, _) = store
            .enqueue_admission(SubmitAdmission {
                id: "a1",
                session_id: "s1",
                submission_id: "sub1",
                text: "hello",
                origin: None,
                kind: "user",
                images_json: "[]",
            })
            .await
            .unwrap();
        store
            .mark_admission_started(&admission.id, "turn-1")
            .await
            .unwrap();
        let report = store.recover_turn_runtime().await.unwrap();
        assert_eq!(report.paused_sessions, vec!["s1".to_string()]);
        let row = store.get_session("s1").await.unwrap().unwrap();
        assert!(row.active_turn.is_none());
        assert!(row.interrupted_at.is_some());
        let messages = store.load_messages("s1").await.unwrap();
        assert!(
            messages
                .iter()
                .any(|message| message.role == "user" && message.content.contains("中断")),
            "recovery notice should be a visible user message: {messages:?}"
        );

        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn admission_queue_is_idempotent_and_survives_recovery() {
        let dir = std::env::temp_dir().join(format!("pish-admission-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&test_paths(&dir)).await.unwrap();
        store
            .create_session("s1", "admission", "mock", "system")
            .await
            .unwrap();
        let totals = store.usage_totals().await.unwrap();
        assert_eq!(totals.total_tokens, 0);
        assert_eq!(totals.estimated_cost_usd, 0.0);

        let submit =
            |id: &'static str, submission: &'static str, text: &'static str| SubmitAdmission {
                id,
                session_id: "s1",
                submission_id: submission,
                text,
                origin: None,
                kind: "user",
                images_json: "[]",
            };

        let (first, created) = store
            .enqueue_admission(submit("a1", "sub1", "one"))
            .await
            .unwrap();
        assert!(created);
        assert_eq!(first.status, AdmissionStatus::Queued.as_str());
        let (duplicate, created) = store
            .enqueue_admission(submit("a2", "sub1", "dup"))
            .await
            .unwrap();
        assert!(!created, "same submission_id must be idempotent");
        assert_eq!(duplicate.id, "a1");

        store.mark_admission_started("a1", "turn-1").await.unwrap();
        assert_eq!(
            store.get_admission("a1").await.unwrap().unwrap().status,
            AdmissionStatus::Started.as_str()
        );
        store
            .enqueue_admission(submit("a3", "sub2", "two"))
            .await
            .unwrap();
        assert_eq!(store.queued_admissions("s1").await.unwrap().len(), 1);

        let report = store.recover_turn_runtime().await.unwrap();
        assert_eq!(report.paused_sessions, vec!["s1".to_string()]);
        assert_eq!(report.queued.len(), 1, "queued admissions are retained");
        assert_eq!(
            store.get_admission("a1").await.unwrap().unwrap().status,
            AdmissionStatus::Unknown.as_str()
        );
        assert_eq!(store.resolve_unknown("s1").await.unwrap(), 1);
        assert_eq!(
            store.get_admission("a1").await.unwrap().unwrap().status,
            AdmissionStatus::Interrupted.as_str()
        );
        assert_eq!(
            store.get_session("s1").await.unwrap().unwrap().queue_paused,
            0
        );
        assert_eq!(
            store
                .cancel_queued_admissions("s1", "session deleted")
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            store.get_admission("a3").await.unwrap().unwrap().status,
            AdmissionStatus::Cancelled.as_str()
        );
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn turn_lease_is_exclusive_refreshable_and_expires() {
        let dir = std::env::temp_dir().join(format!("pish-lease-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&test_paths(&dir)).await.unwrap();
        store
            .create_session("s1", "lease", "mock", "system")
            .await
            .unwrap();
        let ttl = Duration::from_secs(300);

        let lease_a = store
            .acquire_turn_lease("s1", "a", ttl)
            .await
            .unwrap()
            .expect("first acquire wins");
        assert_eq!(lease_a.generation, 1);
        assert!(!lease_a.expires_at.is_empty());
        assert!(
            store
                .acquire_turn_lease("s1", "b", ttl)
                .await
                .unwrap()
                .is_none(),
            "a live lease blocks another holder"
        );
        assert!(store.refresh_turn_lease(&lease_a, ttl).await.unwrap());
        let mut stale = lease_a.clone();
        stale.generation = 99;
        assert!(!store.refresh_turn_lease(&stale, ttl).await.unwrap());

        let expiring = store
            .acquire_turn_lease("s1", "a", Duration::from_secs(0))
            .await
            .unwrap()
            .expect("same holder re-acquires");
        assert_eq!(expiring.holder, "a");
        let lease_b = store
            .acquire_turn_lease("s1", "b", ttl)
            .await
            .unwrap()
            .expect("an expired lease is stealable");
        assert_eq!(lease_b.generation, 2, "generation advances on takeover");
        store.release_turn_lease(&lease_b).await.unwrap();
        let lease_c = store
            .acquire_turn_lease("s1", "c", ttl)
            .await
            .unwrap()
            .expect("released lease is free");
        assert_eq!(lease_c.generation, 1);
        store.clear_turn_lease("s1").await.unwrap();
        assert!(
            store
                .acquire_turn_lease("s1", "d", ttl)
                .await
                .unwrap()
                .is_some()
        );
        store.clear_all_turn_leases().await.unwrap();
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn concurrent_insert_seq_is_unique() {
        let dir = std::env::temp_dir().join(format!("pish-seq-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&test_paths(&dir)).await.unwrap();
        store
            .create_session("s1", "race", "mock", "system")
            .await
            .unwrap();

        let mut handles = Vec::new();
        for i in 0..100 {
            let store = store.clone();
            handles.push(tokio::spawn(async move {
                store
                    .insert_message(
                        &format!("m{i}"),
                        "s1",
                        NewMessage {
                            role: "user",
                            content: "x",
                            tool_calls: None,
                            tool_call_id: None,
                            name: None,
                        },
                    )
                    .await
                    .unwrap()
                    .seq
            }));
        }
        let mut seqs = Vec::new();
        for handle in handles {
            seqs.push(handle.await.unwrap());
        }
        seqs.sort_unstable();
        assert_eq!(seqs, (1_i64..=100).collect::<Vec<_>>());

        let duplicate = sqlx::query(
            "INSERT INTO messages (id, session_id, role, content, seq, created_at)
             VALUES ('dup', 's1', 'user', 'x', 1, 'now')",
        )
        .execute(&store.pool)
        .await;
        assert!(duplicate.is_err(), "unique(session_id, seq) 未生效");

        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn chinese_search_uses_trigram_and_like() {
        let dir = std::env::temp_dir().join(format!("pish-cjk-search-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&test_paths(&dir)).await.unwrap();
        store
            .create_session("s1", "cn", "mock", "system")
            .await
            .unwrap();
        store
            .insert_message(
                "m1",
                "s1",
                NewMessage {
                    role: "user",
                    content: "今天天气很好，我们出去散步吧",
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                },
            )
            .await
            .unwrap();

        let direct = store
            .search_trigram(
                &search_query::compile("出去散步").trigram,
                10,
                SearchOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(direct.len(), 1, "trigram 索引应命中中文 user 消息");
        assert!(direct[0].snippet.contains("散步"));

        let short = store
            .search_messages("天气", 10, SearchOptions::default())
            .await
            .unwrap();
        assert_eq!(short.len(), 1, "2 字中文应走 LIKE");
        assert!(short[0].snippet.contains("天气"));

        let long = store
            .search_messages("出去散步", 10, SearchOptions::default())
            .await
            .unwrap();
        assert_eq!(long.len(), 1, ">=3 字中文应走 trigram");
        assert!(long[0].snippet.contains("散步"));

        let phrase = store
            .search_messages("天气很好", 10, SearchOptions::default())
            .await
            .unwrap();
        assert_eq!(phrase.len(), 1);

        store
            .insert_message(
                "m2",
                "s1",
                NewMessage {
                    role: "tool",
                    content: "工具输出里有独特中文词",
                    tool_calls: None,
                    tool_call_id: Some("call-1"),
                    name: Some("terminal"),
                },
            )
            .await
            .unwrap();
        let tool_hit = store
            .search_messages("独特中文词", 10, SearchOptions::default())
            .await
            .unwrap();
        assert_eq!(tool_hit.len(), 1, "trigram 排除 tool 行时应回退 LIKE");

        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn compression_summaries_are_counted() {
        let dir =
            std::env::temp_dir().join(format!("pish-store-compression-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&test_paths(&dir)).await.unwrap();
        store
            .create_session("s1", "Compressed", "mock", "system")
            .await
            .unwrap();
        for index in 0..3 {
            let content = format!("row {index}");
            store
                .insert_message(
                    &format!("m{index}"),
                    "s1",
                    NewMessage {
                        role: if index == 0 { "user" } else { "assistant" },
                        content: &content,
                        tool_calls: None,
                        tool_call_id: None,
                        name: None,
                    },
                )
                .await
                .unwrap();
        }
        assert_eq!(store.count_compression_summaries("s1").await.unwrap(), 0);
        store
            .replace_range_with_summary("s1", 1, 3, "first")
            .await
            .unwrap();
        assert_eq!(store.count_compression_summaries("s1").await.unwrap(), 1);
        store
            .replace_range_with_summary("s1", 1, 3, "second")
            .await
            .unwrap();
        assert_eq!(store.count_compression_summaries("s1").await.unwrap(), 2);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod carrier_tests {
    use super::*;
    use crate::reasoning::ReasoningCarrier;
    use std::path::Path;

    fn test_paths(dir: &Path) -> PishPaths {
        PishPaths {
            home: dir.to_path_buf(),
            config: dir.join("config.json"),
            db: dir.join("state.db"),
            lock: dir.join("pish.lock"),
            socket: dir.join("pish.sock"),
            logs: dir.join("logs"),
            memories: dir.join("memories"),
            skills: dir.join("skills"),
            attachments: dir.join("attachments"),
        }
    }

    #[tokio::test]
    async fn reasoning_carrier_round_trips_and_legacy_rows_stay_null() {
        let dir = std::env::temp_dir().join(format!("pish-store-carrier-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = test_paths(&dir);
        let store = Store::open(&paths).await.unwrap();
        store
            .create_session("s1", "Carrier", "mock", "system")
            .await
            .unwrap();

        let insert = |id: &'static str, carrier: Option<ReasoningCarrier>| {
            let store = store.clone();
            async move {
                store
                    .insert_message_with_meta(
                        id,
                        "s1",
                        NewMessage {
                            role: "assistant",
                            content: "answer",
                            tool_calls: None,
                            tool_call_id: None,
                            name: None,
                        },
                        MessageMeta {
                            reasoning_content: Some("because".to_string()),
                            reasoning_carrier: carrier,
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap()
            }
        };
        insert("m1", Some(ReasoningCarrier::Reasoning)).await;
        insert("m2", Some(ReasoningCarrier::Content)).await;
        insert("m3", None).await;

        let rows = store.load_messages("s1").await.unwrap();
        assert_eq!(rows[0].reasoning_carrier.as_deref(), Some("reasoning"));
        assert_eq!(
            rows[1].reasoning_carrier.as_deref(),
            Some("reasoning_content")
        );
        assert_eq!(
            rows[2].reasoning_carrier, None,
            "a pre-migration row keeps the legacy default"
        );

        // The other single-row read paths must carry the column too.
        let by_id = store.load_message_by_id("m1").await.unwrap().unwrap();
        assert_eq!(by_id.reasoning_carrier.as_deref(), Some("reasoning"));
        let around = store.load_messages_around("s1", "m2", 1).await.unwrap();
        assert!(
            around
                .iter()
                .any(|row| row.reasoning_carrier.as_deref() == Some("reasoning_content")),
            "{around:?}"
        );
        let before = store.load_messages_before("s1", 3, 10).await.unwrap();
        assert!(
            before
                .iter()
                .any(|row| row.reasoning_carrier.as_deref() == Some("reasoning")),
            "{before:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod search_tests {
    use super::tests::test_paths;
    use super::*;

    #[tokio::test]
    async fn paraphrased_query_recovers_through_any_term_retry() {
        let dir = std::env::temp_dir().join(format!("pish-search-any-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&test_paths(&dir)).await.unwrap();
        store
            .create_session("s1", "standup", "mock", "system")
            .await
            .unwrap();
        store
            .insert_message(
                "m1",
                "s1",
                NewMessage {
                    role: "user",
                    content: "Sarah prefers the standup meeting scheduled early on Thursday mornings",
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                },
            )
            .await
            .unwrap();

        let exact = store
            .search_messages("standup Thursday", 10, SearchOptions::default())
            .await
            .unwrap();
        assert_eq!(exact.len(), 1);

        let paraphrase = store
            .search_messages(
                "when does Sarah like her standup scheduled",
                10,
                SearchOptions::default(),
            )
            .await
            .unwrap();
        assert!(
            paraphrase.iter().any(|hit| hit.message_id == "m1"),
            "a paraphrased query must relax to any term: {paraphrase:?}"
        );

        let explicit = store
            .search_messages("standup NOT Thursday", 10, SearchOptions::default())
            .await
            .unwrap();
        assert!(
            explicit.is_empty(),
            "explicit NOT must not be relaxed into an OR: {explicit:?}"
        );

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn scoped_search_applies_before_the_limit() {
        let dir = std::env::temp_dir().join(format!("pish-search-scope-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&test_paths(&dir)).await.unwrap();
        store
            .create_session("s1", "target", "mock", "system")
            .await
            .unwrap();
        store
            .create_session("s2", "noise", "mock", "system")
            .await
            .unwrap();
        store
            .insert_message(
                "m1",
                "s1",
                NewMessage {
                    role: "user",
                    content: "scoped-token",
                    tool_calls: None,
                    tool_call_id: None,
                    name: None,
                },
            )
            .await
            .unwrap();
        for index in 0..3 {
            store
                .insert_message(
                    &format!("n{index}"),
                    "s2",
                    NewMessage {
                        role: "user",
                        content: "scoped-token scoped-token scoped-token scoped-token",
                        tool_calls: None,
                        tool_call_id: None,
                        name: None,
                    },
                )
                .await
                .unwrap();
        }

        let hits = store
            .search_messages(
                "scoped-token",
                1,
                SearchOptions {
                    session_id: Some("s1"),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].message_id, "m1");

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn sort_newest_and_oldest_follow_created_at() {
        let dir = std::env::temp_dir().join(format!("pish-search-sort-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&test_paths(&dir)).await.unwrap();
        for session in ["s1", "s2"] {
            store
                .create_session(session, session, "mock", "system")
                .await
                .unwrap();
        }
        for (message, session) in [("m1", "s1"), ("m2", "s2")] {
            store
                .insert_message(
                    message,
                    session,
                    NewMessage {
                        role: "user",
                        content: "sortable-token",
                        tool_calls: None,
                        tool_call_id: None,
                        name: None,
                    },
                )
                .await
                .unwrap();
        }
        sqlx::query("UPDATE messages SET created_at = '2026-01-01T00:00:00Z' WHERE id = 'm1'")
            .execute(&store.pool)
            .await
            .unwrap();
        sqlx::query("UPDATE messages SET created_at = '2026-02-01T00:00:00Z' WHERE id = 'm2'")
            .execute(&store.pool)
            .await
            .unwrap();

        let newest = store
            .search_messages(
                "sortable-token",
                10,
                SearchOptions {
                    sort: SearchSort::Newest,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(
            newest
                .iter()
                .map(|hit| hit.message_id.as_str())
                .collect::<Vec<_>>(),
            vec!["m2", "m1"]
        );

        let oldest = store
            .search_messages(
                "sortable-token",
                10,
                SearchOptions {
                    sort: SearchSort::Oldest,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(
            oldest
                .iter()
                .map(|hit| hit.message_id.as_str())
                .collect::<Vec<_>>(),
            vec!["m1", "m2"]
        );

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn punctuation_queries_reach_the_word_index() {
        let dir = std::env::temp_dir().join(format!("pish-search-punct-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&test_paths(&dir)).await.unwrap();
        store
            .create_session("s1", "punct", "mock", "system")
            .await
            .unwrap();
        for (id, content) in [("m1", "Rust is good"), ("m2", "v1.2 shipped")] {
            store
                .insert_message(
                    id,
                    "s1",
                    NewMessage {
                        role: "user",
                        content,
                        tool_calls: None,
                        tool_call_id: None,
                        name: None,
                    },
                )
                .await
                .unwrap();
        }

        // Trailing punctuation must not send the query through the LIKE scan.
        let rust = store
            .search_messages("Rust.", 10, SearchOptions::default())
            .await
            .unwrap();
        assert_eq!(rust.len(), 1, "{rust:?}");
        assert_eq!(rust[0].message_id, "m1");

        let version = store
            .search_messages("v1.2.", 10, SearchOptions::default())
            .await
            .unwrap();
        assert_eq!(version.len(), 1, "{version:?}");
        assert_eq!(version[0].message_id, "m2");

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn cjk_offset_past_the_trigram_page_stays_empty() {
        let dir =
            std::env::temp_dir().join(format!("pish-search-cjk-offset-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&test_paths(&dir)).await.unwrap();
        store
            .create_session("s1", "cjk", "mock", "system")
            .await
            .unwrap();
        // The trigram index excludes tool rows; the LIKE scan does not.
        for (id, role, name) in [("m1", "user", None), ("m2", "tool", Some("shell"))] {
            store
                .insert_message(
                    id,
                    "s1",
                    NewMessage {
                        role,
                        content: "出去散步",
                        tool_calls: None,
                        tool_call_id: None,
                        name,
                    },
                )
                .await
                .unwrap();
        }

        let first = store
            .search_messages("出去散步", 10, SearchOptions::default())
            .await
            .unwrap();
        assert_eq!(first.len(), 1, "{first:?}");
        assert_eq!(first[0].message_id, "m1");

        // The page is exhausted on the trigram route; falling back to LIKE
        // here would change ordering and re-surface rows already returned.
        let page = store
            .search_messages(
                "出去散步",
                10,
                SearchOptions {
                    offset: 1,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(page.is_empty(), "{page:?}");

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn like_route_applies_scope_sort_and_offset() {
        let dir = std::env::temp_dir().join(format!("pish-search-like-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&test_paths(&dir)).await.unwrap();
        for session in ["s1", "s2"] {
            store
                .create_session(session, session, "mock", "system")
                .await
                .unwrap();
        }
        for (id, session, content) in [
            ("m1", "s1", "今天天气"),
            ("m2", "s1", "天气很好"),
            ("n1", "s2", "天气"),
        ] {
            store
                .insert_message(
                    id,
                    session,
                    NewMessage {
                        role: "user",
                        content,
                        tool_calls: None,
                        tool_call_id: None,
                        name: None,
                    },
                )
                .await
                .unwrap();
        }
        for (id, created_at) in [
            ("m1", "2026-01-01T00:00:00Z"),
            ("m2", "2026-02-01T00:00:00Z"),
            ("n1", "2026-03-01T00:00:00Z"),
        ] {
            sqlx::query("UPDATE messages SET created_at = ? WHERE id = ?")
                .bind(created_at)
                .bind(id)
                .execute(&store.pool)
                .await
                .unwrap();
        }

        // Two CJK characters: the trigram route is ineligible, so this pins
        // search_like's bind order (scope, Oldest, offset).
        let page = store
            .search_messages(
                "天气",
                1,
                SearchOptions {
                    session_id: Some("s1"),
                    sort: SearchSort::Oldest,
                    offset: 1,
                },
            )
            .await
            .unwrap();
        assert_eq!(page.len(), 1, "{page:?}");
        assert_eq!(page[0].message_id, "m2");
        assert_eq!(page[0].session_id, "s1");

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn search_neighbors_come_from_the_same_session() {
        let dir = std::env::temp_dir().join(format!("pish-search-near-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&test_paths(&dir)).await.unwrap();
        for session in ["s1", "s2"] {
            store
                .create_session(session, session, "mock", "system")
                .await
                .unwrap();
        }
        let tool_calls = format!("[{{\"arguments\":\"{}\"}}]", "x".repeat(300));
        let long_content = format!("after-tool {}", "y".repeat(1300));
        for (id, role, content, calls, name) in [
            ("m1", "user", "before", None, None),
            ("m2", "user", "hit", None, None),
            ("m3", "assistant", "", Some(tool_calls.as_str()), None),
            ("m4", "tool", long_content.as_str(), None, Some("shell")),
        ] {
            store
                .insert_message(
                    id,
                    "s1",
                    NewMessage {
                        role,
                        content,
                        tool_calls: calls,
                        tool_call_id: None,
                        name,
                    },
                )
                .await
                .unwrap();
        }
        // Same seq positions in another session: a missing session filter would
        // pick these rows instead of s1's neighbours.
        for (id, content) in [
            ("n1", "noise-before"),
            ("n2", "noise"),
            ("n3", "noise-after"),
        ] {
            store
                .insert_message(
                    id,
                    "s2",
                    NewMessage {
                        role: "user",
                        content,
                        tool_calls: None,
                        tool_call_id: None,
                        name: None,
                    },
                )
                .await
                .unwrap();
        }
        for (id, seq) in [("n1", 10), ("n2", 11), ("n3", 12)] {
            sqlx::query("UPDATE messages SET seq = ? WHERE id = ?")
                .bind(seq)
                .bind(id)
                .execute(&store.pool)
                .await
                .unwrap();
        }

        let neighbors = store
            .load_search_neighbors(&["m2".to_string(), "m3".to_string(), "m4".to_string()])
            .await
            .unwrap();
        let hit = neighbors.get("m2").unwrap();
        assert_eq!(hit.before.as_ref().unwrap().id, "m1");
        assert_eq!(hit.before.as_ref().unwrap().content, "before");
        let after = hit.after.as_ref().unwrap();
        assert_eq!(after.id, "m3");
        assert_eq!(after.role, "assistant");
        assert_eq!(after.content, "");
        assert!(after.tool_calls_truncated);
        assert_eq!(after.tool_calls.as_deref().unwrap().len(), 200);

        let tool = neighbors.get("m3").unwrap().after.as_ref().unwrap();
        assert_eq!(tool.id, "m4");
        assert_eq!(tool.name.as_deref(), Some("shell"));
        assert!(tool.content_truncated);
        assert_eq!(tool.content.len(), 1200);

        // m4 is s1's last message; without the session filter s2's n1 (seq 10)
        // would be its after-neighbour.
        let last = neighbors.get("m4").unwrap();
        assert_eq!(last.before.as_ref().unwrap().id, "m3");
        assert!(last.after.is_none());

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }
}
