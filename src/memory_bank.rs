//! SQLite-backed memory bank: durable exact details recalled by hybrid
//! semantic + keyword search. Replaces the old on-demand `refs/` file layer;
//! the always-injected core memory (`MEMORY.md` / `USER.md`) stays untouched.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use sqlx::SqlitePool;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow, SqliteSynchronous,
};
use tokio::sync::OnceCell;

use crate::paths::{PishPaths, restrict_dir, restrict_path};
use crate::tools::skills;
use crate::tools::skills_manage;

/// Description is a one-line summary key; keep it short.
pub const MAX_DESCRIPTION_CHARS: usize = 200;
/// One entry is exact details, not a document.
pub const MAX_CONTENT_CHARS: usize = 20_000;
/// Entries injected per turn by automatic recall.
pub const RECALL_TOP_K: usize = 5;
/// Character budget of the automatic recall block.
pub const RECALL_MAX_CHARS: usize = 1200;
/// Vector hits below this cosine similarity are treated as noise.
pub const MIN_SIMILARITY: f32 = 0.25;

const QUERY_EMBED_TIMEOUT: Duration = Duration::from_secs(2);
const EMBED_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const EMBED_BATCH: i64 = 16;
const RRF_K: f64 = 60.0;
const LEGACY_REF_MAX_BYTES: u64 = 100_000;

const SCHEMA: &str = "\
CREATE TABLE IF NOT EXISTS memory_entries (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    description TEXT NOT NULL,
    content TEXT NOT NULL,
    source_session TEXT,
    source_seq INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    last_used_at INTEGER,
    embedding BLOB,
    embed_model TEXT,
    embed_dim INTEGER,
    embed_hash TEXT
);
CREATE VIRTUAL TABLE IF NOT EXISTS memory_entries_fts USING fts5(
    name,
    description,
    content,
    tokenize = 'trigram'
);
CREATE TRIGGER IF NOT EXISTS memory_entries_fts_ai AFTER INSERT ON memory_entries BEGIN
    INSERT INTO memory_entries_fts(rowid, name, description, content)
    VALUES (new.id, new.name, new.description, new.content);
END;
CREATE TRIGGER IF NOT EXISTS memory_entries_fts_ad AFTER DELETE ON memory_entries BEGIN
    DELETE FROM memory_entries_fts WHERE rowid = old.id;
END;
CREATE TRIGGER IF NOT EXISTS memory_entries_fts_au
AFTER UPDATE OF name, description, content ON memory_entries BEGIN
    DELETE FROM memory_entries_fts WHERE rowid = new.id;
    INSERT INTO memory_entries_fts(rowid, name, description, content)
    VALUES (new.id, new.name, new.description, new.content);
END;
CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
";

static EMBED_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .build()
        .expect("构建 embedding HTTP 客户端失败")
});

/// Independent OpenAI-compatible embeddings endpoint for the memory bank.
/// All three fields must be set for semantic recall to turn on; an incomplete
/// configuration degrades to keyword-only search instead of failing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddingSettings {
    #[serde(default)]
    pub api_base: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub model: String,
}

impl EmbeddingSettings {
    pub fn enabled(&self) -> bool {
        !self.api_base.trim().is_empty()
            && !self.api_key.trim().is_empty()
            && !self.model.trim().is_empty()
    }
}

#[derive(Debug)]
struct Inner {
    db_path: PathBuf,
    refs_dir: PathBuf,
    pool: OnceCell<SqlitePool>,
    write_lock: tokio::sync::Mutex<()>,
    embed_lock: tokio::sync::Mutex<()>,
}

#[derive(Debug, Clone)]
pub struct MemoryBank {
    inner: Arc<Inner>,
}

#[derive(Debug, Clone)]
pub struct MemoryEntry {
    pub id: i64,
    pub name: String,
    pub description: String,
    pub content: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct MemorySummary {
    pub name: String,
    pub description: String,
    pub bytes: u64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct MemoryHit {
    pub name: String,
    pub description: String,
    pub content: String,
    pub score: f64,
}

struct Ranked {
    entry: MemoryEntry,
    score: f64,
}

impl MemoryBank {
    pub fn new(paths: &PishPaths) -> Self {
        Self::with_dirs(paths.memory_db(), paths.memories.join("refs"))
    }

    pub fn with_dirs(db_path: PathBuf, refs_dir: PathBuf) -> Self {
        Self {
            inner: Arc::new(Inner {
                db_path,
                refs_dir,
                pool: OnceCell::new(),
                write_lock: tokio::sync::Mutex::new(()),
                embed_lock: tokio::sync::Mutex::new(()),
            }),
        }
    }

    pub fn db_path(&self) -> &Path {
        &self.inner.db_path
    }

    /// Open (and lazily initialize) the database, creating the schema and
    /// importing legacy `refs/` files on first use.
    pub async fn prepare(&self) -> Result<()> {
        let _ = self.pool().await?;
        Ok(())
    }

    async fn pool(&self) -> Result<&SqlitePool> {
        self.inner
            .pool
            .get_or_try_init(|| async { self.open_pool().await })
            .await
    }

    async fn open_pool(&self) -> Result<SqlitePool> {
        if let Some(parent) = self.inner.db_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("创建记忆库目录失败: {}", parent.display()))?;
            restrict_dir(parent);
        }
        let options = SqliteConnectOptions::new()
            .filename(&self.inner.db_path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full)
            .busy_timeout(Duration::from_secs(5))
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await
            .with_context(|| format!("打开记忆库失败: {}", self.inner.db_path.display()))?;
        sqlx::raw_sql(SCHEMA)
            .execute(&pool)
            .await
            .context("初始化记忆库表结构失败")?;
        restrict_path(&self.inner.db_path);
        if let Err(err) = self.migrate_legacy_refs(&pool).await {
            log::warn!("迁移旧 refs 文件失败，下次启动重试: {err:#}");
        }
        Ok(pool)
    }

    async fn migrate_legacy_refs(&self, pool: &SqlitePool) -> Result<()> {
        let done: Option<String> =
            sqlx::query_scalar("SELECT value FROM meta WHERE key = 'refs_migrated'")
                .fetch_optional(pool)
                .await?;
        if done.is_some() {
            return Ok(());
        }
        let entries = read_legacy_refs(&self.inner.refs_dir)?;
        let now = now_unix();
        for (name, description, body) in entries {
            sqlx::query(
                "INSERT OR IGNORE INTO memory_entries
                 (name, description, content, created_at, updated_at)
                 VALUES (?, ?, ?, ?, ?)",
            )
            .bind(&name)
            .bind(&description)
            .bind(&body)
            .bind(now)
            .bind(now)
            .execute(pool)
            .await?;
        }
        sqlx::query("INSERT OR REPLACE INTO meta (key, value) VALUES ('refs_migrated', '1')")
            .execute(pool)
            .await?;
        Ok(())
    }

    pub async fn list(&self) -> Result<Vec<MemorySummary>> {
        let pool = self.pool().await?;
        let rows = sqlx::query(
            "SELECT name, description, content, updated_at FROM memory_entries ORDER BY name ASC",
        )
        .fetch_all(pool)
        .await?;
        let mut entries = Vec::with_capacity(rows.len());
        for row in rows {
            let content: String = row.try_get("content")?;
            entries.push(MemorySummary {
                name: row.try_get("name")?,
                description: row.try_get("description")?,
                bytes: content.len() as u64,
                updated_at: row.try_get("updated_at")?,
            });
        }
        Ok(entries)
    }

    pub async fn get(&self, name: &str) -> Result<Option<MemoryEntry>> {
        let name = skills_manage::validate_name(name)?;
        let pool = self.pool().await?;
        let row = sqlx::query(
            "SELECT id, name, description, content, created_at, updated_at
             FROM memory_entries WHERE name = ?",
        )
        .bind(&name)
        .fetch_optional(pool)
        .await?;
        row.as_ref().map(entry_from_row).transpose()
    }

    pub async fn exists(&self, name: &str) -> bool {
        self.get(name).await.ok().flatten().is_some()
    }

    pub async fn create(
        &self,
        name: &str,
        description: &str,
        content: &str,
        source_session: Option<&str>,
    ) -> Result<MemoryEntry> {
        let name = skills_manage::validate_name(name)?;
        let description = validate_description(description)?;
        let content = validate_content(content)?;
        let _guard = self.inner.write_lock.lock().await;
        let pool = self.pool().await?;
        let existing: Option<i64> =
            sqlx::query_scalar("SELECT id FROM memory_entries WHERE name = ?")
                .bind(&name)
                .fetch_optional(pool)
                .await?;
        if existing.is_some() {
            bail!("记忆条目已存在: {name}；改用 edit/patch/append");
        }
        let now = now_unix();
        let result = sqlx::query(
            "INSERT INTO memory_entries
             (name, description, content, source_session, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(&name)
        .bind(&description)
        .bind(&content)
        .bind(source_session)
        .bind(now)
        .bind(now)
        .execute(pool)
        .await?;
        self.fetch_by_id(pool, result.last_insert_rowid())
            .await?
            .context("创建记忆条目后读取失败")
    }

    pub async fn edit(
        &self,
        name: &str,
        description: Option<&str>,
        content: &str,
    ) -> Result<MemoryEntry> {
        let name = skills_manage::validate_name(name)?;
        let content = validate_content(content)?;
        let _guard = self.inner.write_lock.lock().await;
        let pool = self.pool().await?;
        let existing = self
            .get_in(pool, &name)
            .await?
            .with_context(|| missing_entry(&name))?;
        let description = match description.map(str::trim).filter(|value| !value.is_empty()) {
            Some(description) => validate_description(description)?,
            None => existing.description,
        };
        let now = now_unix();
        sqlx::query(
            "UPDATE memory_entries
             SET description = ?, content = ?, updated_at = ?,
                 embedding = NULL, embed_model = NULL, embed_dim = NULL, embed_hash = NULL
             WHERE id = ?",
        )
        .bind(&description)
        .bind(&content)
        .bind(now)
        .bind(existing.id)
        .execute(pool)
        .await?;
        self.fetch_by_id(pool, existing.id)
            .await?
            .context("更新记忆条目后读取失败")
    }

    pub async fn patch(
        &self,
        name: &str,
        old_string: &str,
        new_string: &str,
        replace_all: bool,
    ) -> Result<MemoryEntry> {
        let name = skills_manage::validate_name(name)?;
        let old_string = old_string.trim();
        if old_string.is_empty() {
            bail!("patch 需要非空的 old_string");
        }
        let _guard = self.inner.write_lock.lock().await;
        let pool = self.pool().await?;
        let existing = self
            .get_in(pool, &name)
            .await?
            .with_context(|| missing_entry(&name))?;
        let matches = existing.content.matches(old_string).count();
        if matches == 0 {
            bail!("old_string 未在记忆条目 {name} 中找到");
        }
        if matches > 1 && !replace_all {
            bail!("old_string 不唯一；请提供更多上下文，或传 replace_all=true");
        }
        let updated = if replace_all {
            existing.content.replace(old_string, new_string)
        } else {
            existing.content.replacen(old_string, new_string, 1)
        };
        validate_content(&updated)?;
        let now = now_unix();
        sqlx::query(
            "UPDATE memory_entries
             SET content = ?, updated_at = ?,
                 embedding = NULL, embed_model = NULL, embed_dim = NULL, embed_hash = NULL
             WHERE id = ?",
        )
        .bind(&updated)
        .bind(now)
        .bind(existing.id)
        .execute(pool)
        .await?;
        self.fetch_by_id(pool, existing.id)
            .await?
            .context("更新记忆条目后读取失败")
    }

    pub async fn append(&self, name: &str, content: &str) -> Result<MemoryEntry> {
        let name = skills_manage::validate_name(name)?;
        let addition = content.trim();
        if addition.is_empty() {
            bail!("append 需要非空 content");
        }
        let _guard = self.inner.write_lock.lock().await;
        let pool = self.pool().await?;
        let existing = self
            .get_in(pool, &name)
            .await?
            .with_context(|| missing_entry(&name))?;
        let updated = if existing.content.trim().is_empty() {
            addition.to_string()
        } else {
            format!("{}\n\n{}", existing.content.trim_end(), addition)
        };
        validate_content(&updated)?;
        let now = now_unix();
        sqlx::query(
            "UPDATE memory_entries
             SET content = ?, updated_at = ?,
                 embedding = NULL, embed_model = NULL, embed_dim = NULL, embed_hash = NULL
             WHERE id = ?",
        )
        .bind(&updated)
        .bind(now)
        .bind(existing.id)
        .execute(pool)
        .await?;
        self.fetch_by_id(pool, existing.id)
            .await?
            .context("更新记忆条目后读取失败")
    }

    pub async fn delete(&self, name: &str) -> Result<()> {
        let name = skills_manage::validate_name(name)?;
        let _guard = self.inner.write_lock.lock().await;
        let pool = self.pool().await?;
        let result = sqlx::query("DELETE FROM memory_entries WHERE name = ?")
            .bind(&name)
            .execute(pool)
            .await?;
        if result.rows_affected() == 0 {
            bail!("{}", missing_entry(&name));
        }
        Ok(())
    }

    async fn get_in(&self, pool: &SqlitePool, name: &str) -> Result<Option<MemoryEntry>> {
        let row = sqlx::query(
            "SELECT id, name, description, content, created_at, updated_at
             FROM memory_entries WHERE name = ?",
        )
        .bind(name)
        .fetch_optional(pool)
        .await?;
        row.as_ref().map(entry_from_row).transpose()
    }

    async fn fetch_by_id(&self, pool: &SqlitePool, id: i64) -> Result<Option<MemoryEntry>> {
        let row = sqlx::query(
            "SELECT id, name, description, content, created_at, updated_at
             FROM memory_entries WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;
        row.as_ref().map(entry_from_row).transpose()
    }

    /// Hybrid search: semantic vector hits (when embeddings are configured)
    /// fused with FTS5/trigram keyword hits. Embedding failures degrade to
    /// keyword-only results instead of failing the call.
    pub async fn search(
        &self,
        query: &str,
        limit: usize,
        embedding: &EmbeddingSettings,
    ) -> Result<Vec<MemoryHit>> {
        let query = query.trim();
        if query.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let pool = self.pool().await?;
        let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_entries")
            .fetch_one(pool)
            .await?;
        if total == 0 {
            return Ok(Vec::new());
        }
        let fetch_limit = (limit * 4).max(16) as i64;
        let fts = match self.search_fts(pool, query, fetch_limit).await {
            Ok(hits) => hits,
            Err(err) => {
                log::warn!("记忆库关键词检索失败: {err:#}");
                Vec::new()
            }
        };
        let mut vector = Vec::new();
        let embedded: i64 = if embedding.enabled() {
            sqlx::query_scalar(
                "SELECT COUNT(*) FROM memory_entries
                 WHERE embedding IS NOT NULL AND embed_model = ?",
            )
            .bind(embedding.model.trim())
            .fetch_one(pool)
            .await
            .unwrap_or(0)
        } else {
            0
        };
        if embedding.enabled() && embedded > 0 {
            match tokio::time::timeout(
                QUERY_EMBED_TIMEOUT,
                embed_texts(embedding, std::slice::from_ref(&query.to_string())),
            )
            .await
            {
                Ok(Ok(vectors)) => {
                    if let Some(query_vector) = vectors.into_iter().next() {
                        match self
                            .search_vector(pool, &query_vector, embedding.model.trim(), fetch_limit)
                            .await
                        {
                            Ok(hits) => vector = hits,
                            Err(err) => log::warn!("记忆库向量检索失败: {err:#}"),
                        }
                    }
                }
                Ok(Err(err)) => {
                    log::warn!("记忆查询 embedding 失败，退回关键词检索: {err:#}");
                }
                Err(_) => log::warn!("记忆查询 embedding 超时，退回关键词检索"),
            }
        }
        Ok(fuse_hits(vector, fts, limit))
    }

    async fn search_fts(&self, pool: &SqlitePool, query: &str, limit: i64) -> Result<Vec<Ranked>> {
        if let Some(expression) = fts_expression(query) {
            let rows = sqlx::query(
                "SELECT e.id, e.name, e.description, e.content, e.created_at, e.updated_at,
                        bm25(memory_entries_fts, 4.0, 2.0, 1.0) AS rank
                 FROM memory_entries_fts
                 JOIN memory_entries e ON e.id = memory_entries_fts.rowid
                 WHERE memory_entries_fts MATCH ?
                 ORDER BY rank
                 LIMIT ?",
            )
            .bind(&expression)
            .bind(limit)
            .fetch_all(pool)
            .await;
            match rows {
                Ok(rows) if !rows.is_empty() => {
                    let mut hits = Vec::with_capacity(rows.len());
                    for row in rows {
                        let rank: f64 = row.try_get("rank").unwrap_or(0.0);
                        hits.push(Ranked {
                            entry: entry_from_row(&row)?,
                            score: -rank,
                        });
                    }
                    return Ok(hits);
                }
                Ok(_) => {}
                Err(err) => log::debug!("记忆库 FTS 查询失败，回退 LIKE: {err:#}"),
            }
        }
        self.search_like(pool, query, limit).await
    }

    async fn search_like(&self, pool: &SqlitePool, query: &str, limit: i64) -> Result<Vec<Ranked>> {
        let terms = like_terms(query);
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let clauses = vec![
            "(name LIKE ? ESCAPE '\\' OR description LIKE ? ESCAPE '\\' OR content LIKE ? ESCAPE '\\')";
            terms.len()
        ];
        let sql = format!(
            "SELECT id, name, description, content, created_at, updated_at
             FROM memory_entries WHERE {} ORDER BY updated_at DESC LIMIT ?",
            clauses.join(" OR ")
        );
        let mut statement = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()));
        for term in &terms {
            let pattern = format!("%{}%", escape_like(term));
            statement = statement.bind(&pattern).bind(&pattern).bind(&pattern);
        }
        let rows = statement.bind(limit).fetch_all(pool).await?;
        let mut hits = Vec::with_capacity(rows.len());
        for row in rows {
            hits.push(Ranked {
                entry: entry_from_row(&row)?,
                score: 0.0,
            });
        }
        Ok(hits)
    }

    async fn search_vector(
        &self,
        pool: &SqlitePool,
        query_vector: &[f32],
        model: &str,
        limit: i64,
    ) -> Result<Vec<Ranked>> {
        let rows = sqlx::query(
            "SELECT id, name, description, content, created_at, updated_at, embedding
             FROM memory_entries
             WHERE embedding IS NOT NULL AND embed_model = ? AND embed_dim = ?",
        )
        .bind(model)
        .bind(query_vector.len() as i64)
        .fetch_all(pool)
        .await?;
        let mut scored = Vec::with_capacity(rows.len());
        for row in rows {
            let bytes: Option<Vec<u8>> = row.try_get("embedding")?;
            let Some(bytes) = bytes else {
                continue;
            };
            let vector = decode_embedding(&bytes);
            if vector.len() != query_vector.len() {
                continue;
            }
            let similarity = cosine_similarity(query_vector, &vector);
            if similarity < MIN_SIMILARITY {
                continue;
            }
            scored.push(Ranked {
                entry: entry_from_row(&row)?,
                score: f64::from(similarity),
            });
        }
        scored.sort_by(|left, right| {
            right
                .score
                .partial_cmp(&left.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| left.entry.name.cmp(&right.entry.name))
        });
        scored.truncate(limit.max(0) as usize);
        Ok(scored)
    }

    /// Automatic per-turn recall block, or `None` when the prompt is trivial,
    /// the bank is empty, or nothing matches.
    pub async fn recall(&self, query: &str, embedding: &EmbeddingSettings) -> Option<String> {
        let query = query.trim();
        if is_trivial_prompt(query) {
            return None;
        }
        let pool = self.pool().await.ok()?;
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_entries")
            .fetch_one(pool)
            .await
            .ok()?;
        if count == 0 {
            return None;
        }
        let hits = match self.search(query, RECALL_TOP_K, embedding).await {
            Ok(hits) => hits,
            Err(err) => {
                log::warn!("记忆库自动召回失败: {err:#}");
                return None;
            }
        };
        format_recall(&hits, RECALL_MAX_CHARS)
    }

    /// Re-embed entries whose vector is missing or built by a different model.
    /// Returns how many rows were updated. Concurrent calls skip (try_lock).
    pub async fn embed_pending(&self, settings: &EmbeddingSettings) -> Result<usize> {
        if !settings.enabled() {
            return Ok(0);
        }
        let Ok(_guard) = self.inner.embed_lock.try_lock() else {
            return Ok(0);
        };
        let model = settings.model.trim();
        let pool = self.pool().await?;
        let mut total = 0usize;
        loop {
            let rows = sqlx::query(
                "SELECT id, name, description, content
                 FROM memory_entries
                 WHERE embedding IS NULL
                    OR embed_model IS NULL
                    OR embed_model != ?
                    OR embed_hash IS NULL
                 ORDER BY updated_at ASC
                 LIMIT ?",
            )
            .bind(model)
            .bind(EMBED_BATCH)
            .fetch_all(pool)
            .await?;
            if rows.is_empty() {
                break;
            }
            let mut texts = Vec::with_capacity(rows.len());
            let mut meta = Vec::with_capacity(rows.len());
            for row in &rows {
                let id: i64 = row.try_get("id")?;
                let name: String = row.try_get("name")?;
                let description: String = row.try_get("description")?;
                let content: String = row.try_get("content")?;
                let text = entry_embed_text(&name, &description, &content);
                let hash = embed_hash(&text);
                texts.push(text);
                meta.push((id, hash));
            }
            let vectors = embed_texts(settings, &texts).await?;
            if vectors.len() != rows.len() {
                bail!(
                    "embedding 接口返回数量不匹配: 期望 {}，实际 {}",
                    rows.len(),
                    vectors.len()
                );
            }
            let mut progressed = 0usize;
            {
                // Serialize with writers and re-verify the text hash under the
                // lock: an edit that landed during the HTTP call must leave the
                // row pending rather than receive a stale vector.
                let _write_guard = self.inner.write_lock.lock().await;
                for ((id, hash), vector) in meta.into_iter().zip(vectors) {
                    let current = sqlx::query(
                        "SELECT name, description, content FROM memory_entries WHERE id = ?",
                    )
                    .bind(id)
                    .fetch_optional(pool)
                    .await?;
                    let Some(row) = current else {
                        continue;
                    };
                    let name: String = row.try_get("name")?;
                    let description: String = row.try_get("description")?;
                    let content: String = row.try_get("content")?;
                    if embed_hash(&entry_embed_text(&name, &description, &content)) != hash {
                        continue;
                    }
                    let blob = encode_embedding(&vector);
                    let result = sqlx::query(
                        "UPDATE memory_entries
                         SET embedding = ?, embed_model = ?, embed_dim = ?, embed_hash = ?
                         WHERE id = ?",
                    )
                    .bind(blob)
                    .bind(model)
                    .bind(vector.len() as i64)
                    .bind(hash)
                    .bind(id)
                    .execute(pool)
                    .await?;
                    if result.rows_affected() > 0 {
                        progressed += 1;
                        total += 1;
                    }
                }
            }
            if progressed == 0 || rows.len() < EMBED_BATCH as usize {
                break;
            }
        }
        Ok(total)
    }
}

/// Kick a background embedding pass after a memory write. No-op when the
/// embedding endpoint is not configured.
pub fn spawn_embed(bank: &MemoryBank, settings: &EmbeddingSettings) {
    if !settings.enabled() {
        return;
    }
    let bank = bank.clone();
    let settings = settings.clone();
    tokio::spawn(async move {
        if let Err(err) = bank.embed_pending(&settings).await {
            log::warn!("记忆库 embedding 失败: {err:#}");
        }
    });
}

fn entry_from_row(row: &SqliteRow) -> Result<MemoryEntry> {
    Ok(MemoryEntry {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        description: row.try_get("description")?,
        content: row.try_get("content")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn missing_entry(name: &str) -> String {
    format!("记忆条目不存在: {name}（可用 memory_list() 查看）")
}

pub(crate) fn validate_description(description: &str) -> Result<String> {
    let description = description.trim();
    if description.is_empty() {
        bail!("description 不能为空");
    }
    if description.chars().count() > MAX_DESCRIPTION_CHARS {
        bail!("description 不能超过 {MAX_DESCRIPTION_CHARS} 个字符");
    }
    if description.contains('\n') || description.contains('\r') {
        bail!("description 必须是单行");
    }
    Ok(description.to_string())
}

pub(crate) fn validate_content(content: &str) -> Result<String> {
    let content = content.trim_end();
    if content.trim().is_empty() {
        bail!("content 不能为空");
    }
    if content.chars().count() > MAX_CONTENT_CHARS {
        bail!("content 不能超过 {MAX_CONTENT_CHARS} 个字符");
    }
    Ok(content.to_string())
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

fn entry_embed_text(name: &str, description: &str, content: &str) -> String {
    format!("{name}\n{description}\n{content}")
}

fn embed_hash(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn encode_embedding(vector: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(vector.len() * 4);
    for value in vector {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

fn decode_embedding(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect()
}

fn cosine_similarity(left: &[f32], right: &[f32]) -> f32 {
    if left.len() != right.len() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut left_norm = 0.0f32;
    let mut right_norm = 0.0f32;
    for (a, b) in left.iter().zip(right) {
        dot += a * b;
        left_norm += a * a;
        right_norm += b * b;
    }
    let denominator = left_norm.sqrt() * right_norm.sqrt();
    if denominator == 0.0 {
        0.0
    } else {
        dot / denominator
    }
}

fn fuse_hits(vector: Vec<Ranked>, fts: Vec<Ranked>, limit: usize) -> Vec<MemoryHit> {
    let mut fused: Vec<(MemoryEntry, f64)> = Vec::new();
    let mut positions: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for list in [vector, fts] {
        for (index, item) in list.into_iter().enumerate() {
            let contribution = 1.0 / (RRF_K + (index + 1) as f64);
            match positions.get(&item.entry.name) {
                Some(&slot) => fused[slot].1 += contribution,
                None => {
                    positions.insert(item.entry.name.clone(), fused.len());
                    fused.push((item.entry, contribution));
                }
            }
        }
    }
    fused.sort_by(|left, right| {
        right
            .1
            .partial_cmp(&left.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.0.name.cmp(&right.0.name))
    });
    fused.truncate(limit);
    fused
        .into_iter()
        .map(|(entry, score)| MemoryHit {
            name: entry.name,
            description: entry.description,
            content: entry.content,
            score,
        })
        .collect()
}

fn is_cjk(ch: char) -> bool {
    ('\u{3400}'..='\u{4dbf}').contains(&ch) || ('\u{4e00}'..='\u{9fff}').contains(&ch)
}

/// Build an FTS5 trigram MATCH expression: whitespace-separated words for
/// Latin text, overlapping 3-char windows for CJK runs (trigram tokenizer
/// needs at least three characters).
fn fts_expression(query: &str) -> Option<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut segment = String::new();
    let flush = |segment: &mut String, tokens: &mut Vec<String>| {
        if segment.is_empty() {
            return;
        }
        let chars: Vec<char> = segment.chars().collect();
        if chars.iter().any(|ch| is_cjk(*ch)) {
            if chars.len() <= 3 {
                tokens.push(segment.clone());
            } else {
                for window in chars.windows(3) {
                    tokens.push(window.iter().collect());
                }
            }
        } else if chars.len() >= 3 {
            tokens.push(segment.clone());
        }
        segment.clear();
    };
    for ch in query.chars() {
        if ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            segment.push(ch);
        } else {
            flush(&mut segment, &mut tokens);
        }
    }
    flush(&mut segment, &mut tokens);
    let mut seen = HashSet::new();
    let mut parts = Vec::new();
    for token in tokens {
        if parts.len() >= 24 {
            break;
        }
        if seen.insert(token.clone()) {
            parts.push(format!("\"{}\"", token.replace('"', "\"\"")));
        }
    }
    (!parts.is_empty()).then(|| parts.join(" OR "))
}

fn like_terms(query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut terms = Vec::new();
    for term in query.split_whitespace() {
        let trimmed = term.trim_matches(|ch: char| !ch.is_alphanumeric() && !is_cjk(ch));
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            terms.push(trimmed.to_string());
        }
    }
    let whole = query.trim();
    if !whole.is_empty() && seen.insert(whole.to_string()) {
        terms.push(whole.to_string());
    }
    terms.truncate(16);
    terms
}

fn escape_like(term: &str) -> String {
    let mut out = String::with_capacity(term.len());
    for ch in term.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out
}

/// Prompts with no recall signal: empty input, slash commands, bare greetings
/// and acknowledgements.
pub(crate) fn is_trivial_prompt(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.starts_with('/') {
        return true;
    }
    let core = trimmed.trim_matches(|ch: char| {
        ch.is_whitespace() || "!?.:;,\"'~…。，！？；：、（）()【】[]".contains(ch)
    });
    let lowered = core.to_lowercase();
    matches!(
        lowered.as_str(),
        "yes"
            | "no"
            | "ok"
            | "okay"
            | "sure"
            | "thanks"
            | "thank you"
            | "y"
            | "n"
            | "yep"
            | "nope"
            | "yeah"
            | "nah"
            | "hi"
            | "hey"
            | "hello"
            | "yo"
            | "sup"
            | "continue"
            | "go ahead"
            | "do it"
            | "proceed"
            | "got it"
            | "cool"
            | "nice"
            | "great"
            | "done"
            | "next"
            | "lgtm"
            | "k"
            | "好"
            | "好的"
            | "嗯"
            | "嗯嗯"
            | "继续"
            | "可以"
            | "行"
            | "是的"
            | "对"
            | "谢谢"
            | "收到"
    )
}

const RECALL_HEADER: &str = "[Memory bank recall — automatically selected entries for this message; may be incomplete. Use memory_search to look up more, or memory_view(name) for the full entry.]";

pub(crate) fn format_recall(hits: &[MemoryHit], max_chars: usize) -> Option<String> {
    if hits.is_empty() || max_chars == 0 {
        return None;
    }
    let header_chars = RECALL_HEADER.chars().count();
    if header_chars >= max_chars {
        return None;
    }
    let mut out = String::from(RECALL_HEADER);
    let mut used = header_chars;
    let mut included = 0usize;
    for hit in hits {
        let description = single_line(&hit.description);
        let content = single_line(&hit.content);
        let prefix = format!("\n- [{}] {}: ", hit.name, description);
        let prefix_chars = prefix.chars().count();
        let remaining = max_chars.saturating_sub(used + prefix_chars);
        if remaining < 16 {
            break;
        }
        let snippet = clip_chars(&content, remaining);
        used += prefix_chars + snippet.chars().count();
        out.push_str(&prefix);
        out.push_str(&snippet);
        included += 1;
    }
    (included > 0).then_some(out)
}

pub(crate) fn single_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn clip_chars(text: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    if text.chars().count() <= limit {
        return text.to_string();
    }
    if limit == 1 {
        return "…".to_string();
    }
    let mut clipped: String = text.chars().take(limit - 1).collect();
    clipped.push('…');
    clipped
}

fn read_legacy_refs(dir: &Path) -> Result<Vec<(String, String, String)>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(err).with_context(|| format!("读取旧记忆引用目录失败: {}", dir.display()));
        }
    };
    let mut parsed = Vec::new();
    for entry in entries {
        let entry = entry.context("读取旧记忆引用目录项失败")?;
        let file_type = entry.file_type().context("读取旧记忆引用文件类型失败")?;
        if file_type.is_symlink() || !file_type.is_file() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        if file_name.starts_with('.')
            || Path::new(file_name).extension() != Some(std::ffi::OsStr::new("md"))
        {
            continue;
        }
        let Some(stem) = Path::new(file_name)
            .file_stem()
            .and_then(|stem| stem.to_str())
        else {
            continue;
        };
        let Ok(name) = skills_manage::validate_name(stem) else {
            continue;
        };
        if file_name != format!("{name}.md").as_str() {
            continue;
        }
        let metadata = entry.metadata().context("读取旧记忆引用元数据失败")?;
        if metadata.len() > LEGACY_REF_MAX_BYTES {
            log::warn!(
                "旧记忆引用超过 {} 字节，跳过迁移: {}",
                LEGACY_REF_MAX_BYTES,
                entry.path().display()
            );
            continue;
        }
        let text = match std::fs::read_to_string(entry.path()) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::InvalidData => {
                log::warn!(
                    "旧记忆引用不是有效 UTF-8，跳过迁移: {}",
                    entry.path().display()
                );
                continue;
            }
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("读取旧记忆引用失败: {}", entry.path().display()));
            }
        };
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let description = skills::parse_frontmatter(text)
            .description
            .unwrap_or_default();
        let body = strip_frontmatter(text).trim_end();
        if body.trim().is_empty() {
            continue;
        }
        let description = description
            .chars()
            .take(MAX_DESCRIPTION_CHARS)
            .collect::<String>();
        parsed.push((name, description, body.to_string()));
    }
    parsed.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(parsed)
}

/// Body after an optional YAML frontmatter block; the file itself when it has
/// none. Removes at most one blank line directly after the closing `---`.
fn strip_frontmatter(text: &str) -> &str {
    let mut chunks = text.split_inclusive('\n');
    let Some(first) = chunks.next() else {
        return text;
    };
    if first.trim() != "---" {
        return text;
    }
    let mut offset = first.len();
    for chunk in chunks {
        offset += chunk.len();
        if chunk.trim() == "---" {
            let mut body = &text[offset..];
            if let Some(rest) = body
                .strip_prefix("\r\n")
                .or_else(|| body.strip_prefix('\n'))
            {
                body = rest;
            }
            return body;
        }
    }
    text
}

/// OpenAI-compatible `/embeddings` call. `inputs` maps 1:1 to the returned
/// vectors (sorted by the response `index` when present).
async fn embed_texts(settings: &EmbeddingSettings, inputs: &[String]) -> Result<Vec<Vec<f32>>> {
    if !settings.enabled() {
        bail!("embedding 未配置");
    }
    if inputs.is_empty() {
        return Ok(Vec::new());
    }
    let url = format!(
        "{}/embeddings",
        settings.api_base.trim().trim_end_matches('/')
    );
    let body = json!({
        "model": settings.model.trim(),
        "input": inputs,
    });
    let response = EMBED_CLIENT
        .post(&url)
        .timeout(EMBED_REQUEST_TIMEOUT)
        .bearer_auth(settings.api_key.trim())
        .json(&body)
        .send()
        .await
        .with_context(|| format!("调用 embedding 接口失败: {url}"))?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        bail!(
            "embedding 接口返回 {status}: {}",
            clip_chars(&single_line(&text), 300)
        );
    }
    let value: Value = serde_json::from_str(&text).context("解析 embedding 响应失败")?;
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .context("embedding 响应缺少 data")?;
    if data.len() != inputs.len() {
        bail!(
            "embedding 响应数量不匹配: 期望 {}，实际 {}",
            inputs.len(),
            data.len()
        );
    }
    let mut vectors: Vec<Vec<f32>> = vec![Vec::new(); inputs.len()];
    for (position, item) in data.iter().enumerate() {
        let index = item
            .get("index")
            .and_then(Value::as_u64)
            .map(|value| value as usize)
            .unwrap_or(position);
        if index >= vectors.len() {
            bail!("embedding 响应 index 越界: {index}");
        }
        let embedding = item
            .get("embedding")
            .and_then(Value::as_array)
            .context("embedding 响应项缺少 embedding")?;
        let mut vector = Vec::with_capacity(embedding.len());
        for value in embedding {
            let number = value.as_f64().context("embedding 向量包含非数字元素")?;
            vector.push(number as f32);
        }
        if vector.is_empty() {
            bail!("embedding 响应返回了空向量");
        }
        vectors[index] = vector;
    }
    if vectors.iter().any(Vec::is_empty) {
        bail!("embedding 响应缺少部分向量");
    }
    Ok(vectors)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use uuid::Uuid;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pish-membank-{label}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn bank_in(dir: &Path) -> MemoryBank {
        MemoryBank::with_dirs(dir.join("memory.db"), dir.join("memories").join("refs"))
    }

    #[tokio::test]
    async fn crud_and_keyword_search_roundtrip() {
        let dir = temp_dir("crud");
        let bank = bank_in(&dir);
        let entry = bank
            .create(
                "deploy-prod",
                "生产发布流程",
                "先跑 cargo test，再推送 tag 发布。",
                Some("session-1"),
            )
            .await
            .unwrap();
        assert_eq!(entry.name, "deploy-prod");
        assert!(
            bank.create("deploy-prod", "dup", "body", None)
                .await
                .is_err()
        );

        let hits = bank
            .search("cargo", 5, &EmbeddingSettings::default())
            .await
            .unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].name, "deploy-prod");

        let patched = bank
            .patch("deploy-prod", "cargo test", "cargo test --all", false)
            .await
            .unwrap();
        assert!(patched.content.contains("cargo test --all"));
        let appended = bank
            .append("deploy-prod", "回滚用 git revert。")
            .await
            .unwrap();
        assert!(appended.content.contains("回滚用 git revert"));
        let edited = bank
            .edit("deploy-prod", Some("新描述"), "全新内容")
            .await
            .unwrap();
        assert_eq!(edited.description, "新描述");

        let list = bank.list().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "deploy-prod");

        bank.delete("deploy-prod").await.unwrap();
        assert!(bank.get("deploy-prod").await.unwrap().is_none());
        assert!(bank.delete("deploy-prod").await.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn keyword_search_supports_chinese_substrings() {
        let dir = temp_dir("cjk");
        let bank = bank_in(&dir);
        bank.create(
            "screenshot",
            "截屏 DPI 设置",
            "PowerShell 截屏前需要声明 DPI 感知，否则分辨率不对。",
            None,
        )
        .await
        .unwrap();
        let hits = bank
            .search("DPI 感知", 5, &EmbeddingSettings::default())
            .await
            .unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        // Short (<3 chars) query falls back to LIKE.
        let hits = bank
            .search("截屏", 5, &EmbeddingSettings::default())
            .await
            .unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn legacy_refs_are_imported_once() {
        let dir = temp_dir("migrate");
        let refs = dir.join("memories").join("refs");
        std::fs::create_dir_all(&refs).unwrap();
        std::fs::write(
            refs.join("old-ref.md"),
            "---\nname: old-ref\ndescription: 旧引用\n---\n\n旧正文内容",
        )
        .unwrap();
        let bank = bank_in(&dir);
        bank.prepare().await.unwrap();
        let entry = bank.get("old-ref").await.unwrap().expect("imported");
        assert_eq!(entry.description, "旧引用");
        assert_eq!(entry.content, "旧正文内容");

        let _ = bank.delete("old-ref").await;
        // Removing and re-preparing the same database must not re-import.
        let reopened = bank_in(&dir);
        reopened.prepare().await.unwrap();
        assert!(reopened.get("old-ref").await.unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn recall_respects_trivial_prompts_and_budget() {
        let dir = temp_dir("recall");
        let bank = bank_in(&dir);
        for index in 0..8 {
            bank.create(
                &format!("entry-{index}"),
                &format!("描述 {index}"),
                &format!("关于部署流程的很长内容 {index} {}", "细节".repeat(80)),
                None,
            )
            .await
            .unwrap();
        }
        let embedding = EmbeddingSettings::default();
        assert!(bank.recall("好的", &embedding).await.is_none());
        assert!(bank.recall("/help", &embedding).await.is_none());
        let block = bank.recall("部署流程", &embedding).await.expect("recall");
        assert!(block.chars().count() <= RECALL_MAX_CHARS, "{block}");
        assert!(block.contains("entry-"), "{block}");
        assert!(block.contains("memory_search"), "{block}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn embeddings_enable_vector_search_and_refresh_after_edit() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let read = socket.read(&mut buf).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buf[..read]).to_string();
                    let body_start = request.find("\r\n\r\n").map(|pos| pos + 4).unwrap_or(0);
                    let body = &request[body_start..];
                    let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
                    let inputs: Vec<String> = match value.get("input") {
                        Some(Value::String(text)) => vec![text.clone()],
                        Some(Value::Array(items)) => items
                            .iter()
                            .filter_map(Value::as_str)
                            .map(ToString::to_string)
                            .collect(),
                        _ => Vec::new(),
                    };
                    let data: Vec<Value> = inputs
                        .iter()
                        .enumerate()
                        .map(|(index, text)| {
                            let vector = if text.contains("rust") || text.contains("编译") {
                                vec![1.0, 0.0, 0.0]
                            } else {
                                vec![0.0, 1.0, 0.0]
                            };
                            json!({"index": index, "embedding": vector})
                        })
                        .collect();
                    let payload = json!({"data": data}).to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        payload.len(),
                        payload
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.flush().await;
                    let _ = socket.shutdown().await;
                });
            }
        });

        let dir = temp_dir("embed");
        let bank = bank_in(&dir);
        bank.create(
            "rust-build",
            "Rust 工具链",
            "链接错误时检查 MSVC 工具链。",
            None,
        )
        .await
        .unwrap();
        bank.create("coffee", "咖啡机", "清洗咖啡机的步骤。", None)
            .await
            .unwrap();
        let settings = EmbeddingSettings {
            api_base: format!("http://127.0.0.1:{port}/v1"),
            api_key: "test".to_string(),
            model: "fake-embed".to_string(),
        };
        // Without embeddings the query has no keyword match at all.
        let keyword_only = bank.search("编译", 5, &settings).await.unwrap();
        assert!(keyword_only.is_empty(), "{keyword_only:?}");
        let updated = bank.embed_pending(&settings).await.unwrap();
        assert_eq!(updated, 2);

        // Query shares no literal keyword with the stored entry, so the hit
        // must come from the vector lane.
        let hits = bank.search("编译", 5, &settings).await.unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].name, "rust-build");

        // Editing clears the embedding; the next pass re-embeds.
        bank.edit("rust-build", None, "完全不同的新正文")
            .await
            .unwrap();
        let pending = bank.embed_pending(&settings).await.unwrap();
        assert!(pending >= 1, "{pending}");
        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
