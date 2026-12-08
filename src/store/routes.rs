use super::*;
use anyhow::Result;

impl Store {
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
}
