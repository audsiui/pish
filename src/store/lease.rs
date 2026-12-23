use super::*;
use anyhow::Result;
use std::time::Duration;

impl Store {
    pub async fn acquire_turn_lease(
        &self,
        session_id: &str,
        holder: &str,
        ttl: Duration,
    ) -> Result<Option<SessionLease>> {
        // Write-first for the same reason as `enqueue_admission`: a read-then-
        // write deferred transaction can fail with SQLITE_BUSY_SNAPSHOT once
        // the pool has more than one connection.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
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

    /// Delete a lease only when its holder ends with `:<turn_id>`, so a late
    /// cleanup cannot drop a lease another turn has since acquired.
    pub async fn clear_turn_lease_for_turn(&self, session_id: &str, turn_id: &str) -> Result<()> {
        sqlx::query(
            "DELETE FROM session_turn_leases
             WHERE session_id = ?
               AND substr(holder, length(holder) - length(?)) = ':' || ?",
        )
        .bind(session_id)
        .bind(turn_id)
        .bind(turn_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    #[cfg(test)]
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
}
