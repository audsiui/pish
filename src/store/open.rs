use super::*;
use crate::paths::PishPaths;
use anyhow::{Context, Result};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use std::time::Duration;

impl Store {
    pub async fn open(paths: &PishPaths) -> Result<Self> {
        let options = SqliteConnectOptions::new()
            .filename(&paths.db)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            // Strong durability: a committed write survives power loss. Do not
            // relax this to NORMAL without an explicit product decision.
            .synchronous(SqliteSynchronous::Full)
            // Full-durability commits on slow CI disks can hold the WAL writer
            // lock longer than a few seconds under bursty concurrent writes.
            .busy_timeout(Duration::from_secs(30))
            .foreign_keys(true)
            // Read-mostly server workload: keep more pages hot per pooled
            // connection, sort FTS/listing work in memory, and let SQLite
            // optimize statistics when the pool closes.
            .pragma("cache_size", "-8192")
            .pragma("temp_store", "MEMORY")
            .pragma("mmap_size", "268435456")
            .optimize_on_close(true, 400);

        log::info!("打开存储: 数据库={}", paths.db.display());
        // WAL lets readers run while one writer commits. Four connections keep
        // status/search/subagent reads from queueing behind a turn's writes;
        // writes themselves still serialize on SQLite's write lock.
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await
            .with_context(|| format!("打开数据库失败: {}", paths.db.display()))?;

        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .context("运行数据库迁移失败")?;
        log::info!("存储迁移已应用: 数据库={}", paths.db.display());
        crate::paths::restrict_path(&paths.db);

        let store = Self { pool };
        // A stale token cache only costs accuracy, never correctness: a failed
        // backfill falls back to computing the count on demand.
        if let Err(err) = store.backfill_message_token_metadata().await {
            log::warn!("回填消息 token 元数据失败: {err:#}");
        }
        Ok(store)
    }
}
