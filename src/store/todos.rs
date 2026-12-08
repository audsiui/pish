use super::*;
use anyhow::Result;

impl Store {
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
