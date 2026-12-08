use super::*;
use anyhow::Result;
use chrono::SecondsFormat;
use chrono::Utc;

impl Store {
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
}
