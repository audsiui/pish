use anyhow::Result;
use uuid::Uuid;

use super::*;
use crate::notifications::NewNotification;

impl Store {
    pub async fn insert_notification(&self, new: NewNotification) -> Result<NotificationRow> {
        let id = Uuid::new_v4().to_string();
        let created_at = now();
        let files_json = crate::attachments::stored_files_json(&new.files);
        sqlx::query(
            "INSERT INTO notifications
             (id, channel, target, kind, title, body, source_session_id, source_job_id,
              source_run_id, files_json, read_at, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, ?)",
        )
        .bind(&id)
        .bind(&new.channel)
        .bind(&new.target)
        .bind(&new.kind)
        .bind(&new.title)
        .bind(&new.body)
        .bind(&new.source_session_id)
        .bind(&new.source_job_id)
        .bind(&new.source_run_id)
        .bind(files_json)
        .bind(&created_at)
        .execute(&self.pool)
        .await?;
        self.get_notification(&id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("通知写入后读取失败: {id}"))
    }

    pub async fn get_notification(&self, id: &str) -> Result<Option<NotificationRow>> {
        Ok(sqlx::query_as::<_, NotificationRow>(
            "SELECT id, channel, target, kind, title, body, source_session_id, source_job_id,
                    source_run_id, files_json, read_at, created_at
             FROM notifications WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn list_notifications(
        &self,
        channel: &str,
        limit: i64,
        offset: i64,
        unread_only: bool,
    ) -> Result<Vec<NotificationRow>> {
        let rows = sqlx::query_as::<_, NotificationRow>(
            "SELECT id, channel, target, kind, title, body, source_session_id, source_job_id,
                    source_run_id, files_json, read_at, created_at
             FROM notifications
             WHERE channel = ? AND (? = 0 OR read_at IS NULL)
             ORDER BY created_at DESC, id DESC
             LIMIT ? OFFSET ?",
        )
        .bind(channel)
        .bind(i64::from(unread_only))
        .bind(limit.max(1))
        .bind(offset.max(0))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    pub async fn unread_notification_count(&self, channel: &str) -> Result<i64> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM notifications WHERE channel = ? AND read_at IS NULL",
        )
        .bind(channel)
        .fetch_one(&self.pool)
        .await?;
        Ok(count.max(0))
    }

    pub async fn mark_notification_read(&self, channel: &str, id: &str) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE notifications SET read_at = COALESCE(read_at, ?)
             WHERE id = ? AND channel = ?",
        )
        .bind(now())
        .bind(id)
        .bind(channel)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn delete_notifications_for_job(&self, job_id: &str) -> Result<u64> {
        let result = sqlx::query("DELETE FROM notifications WHERE source_job_id = ?")
            .bind(job_id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected())
    }

    pub async fn mark_all_notifications_read(&self, channel: &str) -> Result<u64> {
        let result = sqlx::query(
            "UPDATE notifications SET read_at = ?
             WHERE channel = ? AND read_at IS NULL",
        )
        .bind(now())
        .bind(channel)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }
}
