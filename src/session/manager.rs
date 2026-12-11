use super::cache::CacheLimits;
#[cfg(test)]
use super::cache::DEFAULT_MAX_CACHED_SESSION_BYTES;
#[cfg(test)]
use super::cache::DEFAULT_MAX_CACHED_SESSIONS;
use super::cache::SessionCache;
use super::*;
use crate::store::Store;
use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use uuid::Uuid;

pub struct SessionManager {
    pub(super) store: Store,
    pub(super) workspace: PathBuf,
    pub(super) shell_dir: PathBuf,
    pub(super) attachments_dir: PathBuf,
    pub(super) limits: CacheLimits,
    pub(super) sessions: Mutex<SessionCache>,
    /// Serializes `resume` misses, so two callers can never materialize two
    /// `Session` values for one id (their in-memory histories would diverge).
    pub(super) resume_lock: tokio::sync::Mutex<()>,
    /// Serializes cron retention passes run by parallel cron jobs.
    pub(super) cron_prune: tokio::sync::Mutex<()>,
}

impl SessionManager {
    #[cfg(test)]
    pub fn new(
        store: Store,
        workspace: PathBuf,
        shell_dir: PathBuf,
        attachments_dir: PathBuf,
    ) -> Self {
        Self::new_with_limits(
            store,
            workspace,
            shell_dir,
            attachments_dir,
            DEFAULT_MAX_CACHED_SESSIONS,
            DEFAULT_MAX_CACHED_SESSION_BYTES,
        )
    }

    pub fn new_with_limits(
        store: Store,
        workspace: PathBuf,
        shell_dir: PathBuf,
        attachments_dir: PathBuf,
        max_cached_sessions: usize,
        max_cached_session_bytes: usize,
    ) -> Self {
        Self {
            store,
            workspace,
            shell_dir,
            attachments_dir,
            limits: CacheLimits {
                max_sessions: max_cached_sessions,
                max_bytes: max_cached_session_bytes,
            },
            sessions: Mutex::new(SessionCache::default()),
            resume_lock: tokio::sync::Mutex::new(()),
            cron_prune: tokio::sync::Mutex::new(()),
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Cached entry count; tests use this to assert the bound.
    #[cfg(test)]
    pub fn cached_len(&self) -> usize {
        self.sessions.lock().expect("lock poisoned").entries.len()
    }

    #[cfg(test)]
    pub fn is_cached(&self, id: &str) -> bool {
        self.sessions
            .lock()
            .expect("lock poisoned")
            .entries
            .contains_key(id)
    }

    pub async fn create(&self, model: &str, system_prompt: String) -> Result<Arc<Session>> {
        self.create_kind(model, system_prompt, "user").await
    }

    /// Create a user session and replay a conversation preset before the first
    /// real user turn. The turns become ordinary history; the config-level
    /// preset name is not stored on the session.
    pub async fn create_with_preset(
        &self,
        model: &str,
        system_prompt: String,
        preset: Option<&crate::preset::Preset>,
    ) -> Result<Arc<Session>> {
        let session = self.create(model, system_prompt).await?;
        if let Some(preset) = preset
            && let Err(err) = self.inject_preset_messages(&session, preset).await
        {
            // A partially injected session must not become a route: it would
            // keep a broken opening forever. Delete it best-effort.
            let _ = self.delete(&session.id).await;
            return Err(err);
        }
        Ok(session)
    }

    async fn inject_preset_messages(
        &self,
        session: &Arc<Session>,
        preset: &crate::preset::Preset,
    ) -> Result<()> {
        for message in &preset.messages {
            let reasoning = message
                .reasoning
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string);
            let reasoning_carrier = reasoning
                .as_ref()
                .map(|_| crate::reasoning::ReasoningCarrier::All);
            session
                .push_message_meta(
                    &self.store,
                    &message.role,
                    &message.content,
                    None,
                    None,
                    None,
                    crate::store::MessageMeta {
                        reasoning_content: reasoning,
                        reasoning_carrier,
                        ..Default::default()
                    },
                )
                .await?;
        }
        Ok(())
    }

    pub async fn create_kind(
        &self,
        model: &str,
        system_prompt: String,
        kind: &str,
    ) -> Result<Arc<Session>> {
        self.create_with_kind(model, system_prompt, self.workspace.clone(), None, "", kind)
            .await
    }

    pub async fn create_with_kind(
        &self,
        model: &str,
        system_prompt: String,
        workspace: PathBuf,
        toolsets: Option<Vec<String>>,
        title: &str,
        kind: &str,
    ) -> Result<Arc<Session>> {
        let id = Uuid::new_v4().to_string();
        self.store
            .create_session_with_kind(&id, "", model, &system_prompt, kind)
            .await?;
        let row = self
            .store
            .get_session(&id)
            .await?
            .context("创建会话后读取失败")?;
        let session = Arc::new(Session::from_row_with(
            row,
            Vec::new(),
            workspace,
            self.shell_dir.join(&id),
            toolsets,
        ));
        self.cache_session(session.clone());
        if !title.is_empty() {
            session.set_title(&self.store, title).await?;
        }
        Ok(session)
    }

    /// Create a session bound to an explicit workspace and tool subset (cron).
    pub async fn create_cron(
        &self,
        model: &str,
        system_prompt: String,
        workspace: PathBuf,
        toolsets: Option<Vec<String>>,
        title: &str,
    ) -> Result<Arc<Session>> {
        self.create_with_kind(model, system_prompt, workspace, toolsets, title, "cron")
            .await
    }

    pub async fn resume(&self, id: &str) -> Result<Arc<Session>> {
        if let Some(session) = self.sessions.lock().expect("lock poisoned").get(id) {
            return Ok(session);
        }
        // A miss must load once: the second caller waits here and then finds
        // the entry. Two live `Session`s for one id would each keep their own
        // message snapshot and silently diverge.
        let _loading = self.resume_lock.lock().await;
        if let Some(session) = self.sessions.lock().expect("lock poisoned").get(id) {
            return Ok(session);
        }

        let row = self
            .store
            .get_session(id)
            .await?
            .with_context(|| format!("会话不存在: {id}"))?;
        let messages = self.store.load_messages(id).await?;
        let session = Arc::new(Session::from_row(
            row,
            messages,
            self.workspace.clone(),
            self.shell_dir.join(id),
        ));
        self.cache_session(session.clone());
        Ok(session)
    }

    pub async fn get(&self, id: &str) -> Result<Arc<Session>> {
        self.resume(id).await
    }

    pub async fn list(&self, limit: i64, include_cron: bool) -> Result<Vec<SessionInfo>> {
        Ok(self
            .store
            .list_sessions(limit, include_cron)
            .await?
            .iter()
            .map(SessionInfo::from)
            .collect())
    }

    /// In-memory sessions with a running turn or compression. Queued prompts are
    /// durable and will be restored after restart, so they do not count as busy.
    pub fn busy_sessions(&self) -> Vec<String> {
        let mut busy: Vec<String> = self
            .sessions
            .lock()
            .expect("lock poisoned")
            .entries
            .values()
            .filter(|session| session.is_busy())
            .map(|session| session.id.clone())
            .collect();
        busy.sort();
        busy
    }

    /// Drop a cached session without touching its row or files. Used by cron
    /// after a run: the caller owns the only remaining `Arc` by then, and the
    /// durable transcript stays available through `resume`.
    ///
    /// The strong-count check that protects LRU eviction is intentionally not
    /// applied here: a turn task may still hold a clone for a few instructions
    /// after the terminal event, but it never mutates the session again.
    pub fn forget(&self, id: &str) -> bool {
        let mut cache = self.sessions.lock().expect("lock poisoned");
        let Some(session) = cache.entries.get(id) else {
            return false;
        };
        if session.is_busy() || session.queued_len() > 0 {
            return false;
        }
        cache.remove(id);
        true
    }

    /// Delete cron sessions beyond the retention window, together with their
    /// shell and attachment directories. A running session is left alone: the
    /// next pass (or the next run) will catch it.
    pub async fn prune_cron_sessions(&self, keep: usize) -> Result<usize> {
        if keep == 0 {
            return Ok(0);
        }
        let _guard = self.cron_prune.lock().await;
        let ids = self.store.cron_session_ids_beyond(keep as i64).await?;
        let mut removed = 0;
        for id in ids {
            let cached = self
                .sessions
                .lock()
                .expect("lock poisoned")
                .entries
                .get(&id)
                .cloned();
            if cached.as_ref().is_some_and(|session| {
                session.is_busy() || session.review_running() || session.queued_len() > 0
            }) {
                continue;
            }
            if let Err(err) = self
                .store
                .cancel_queued_admissions(&id, "cron session expired")
                .await
            {
                log::warn!("取消过期 cron 会话的排队回合失败 {id}: {err:#}");
            }
            if let Err(err) = self.store.delete_session(&id).await {
                log::warn!("删除过期 cron 会话失败 {id}: {err:#}");
                continue;
            }
            self.sessions.lock().expect("lock poisoned").remove(&id);
            self.remove_session_dirs(&id);
            removed += 1;
        }
        if removed > 0 {
            log::info!("清理 {removed} 个超出保留窗口的 cron 会话");
        }
        Ok(removed)
    }

    pub(super) fn cache_session(&self, session: Arc<Session>) {
        let mut cache = self.sessions.lock().expect("lock poisoned");
        cache.insert(session);
        self.evict_locked(&mut cache);
    }

    /// Evict idle, unreferenced sessions until both limits hold.
    ///
    /// `Arc::strong_count == 1` is the safety gate: while it holds, the map is
    /// the only owner, so no request can be mid-turn on this value. A caller
    /// that raced `get` either cloned before the removal (count > 1 → no
    /// eviction) or arrives after it (fresh `resume` from the DB).
    pub(super) fn evict_locked(&self, cache: &mut SessionCache) {
        if self.limits.max_sessions == 0 && self.limits.max_bytes == 0 {
            return;
        }
        let mut bytes: usize = cache
            .entries
            .values()
            .map(|session| session.estimated_bytes())
            .sum();
        loop {
            let over_count =
                self.limits.max_sessions > 0 && cache.entries.len() > self.limits.max_sessions;
            let over_bytes = self.limits.max_bytes > 0 && bytes > self.limits.max_bytes;
            if !over_count && !over_bytes {
                return;
            }
            let victim = cache
                .order
                .iter()
                .find(|id| {
                    cache.entries.get(*id).is_some_and(|session| {
                        Arc::strong_count(session) == 1 && session.is_evictable()
                    })
                })
                .cloned();
            let Some(id) = victim else {
                return;
            };
            if let Some(session) = cache.remove(&id) {
                bytes = bytes.saturating_sub(session.estimated_bytes());
                log::debug!("逐出空闲会话 {id}（缓存 {} 个）", cache.entries.len());
            }
        }
    }

    pub(super) fn remove_session_dirs(&self, id: &str) {
        let _ = std::fs::remove_dir_all(self.shell_dir.join(id));
        let attachments = self.attachments_dir.join(id);
        if let Err(err) = std::fs::remove_dir_all(&attachments)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("删除会话附件失败 {}: {err}", attachments.display());
        }
    }

    pub async fn resolve_unknown(&self, session_id: &str) -> Result<usize> {
        let resolved = self.store.resolve_unknown(session_id).await?;
        let session = self.resume(session_id).await?;
        session.set_queue_paused(false);
        Ok(resolved)
    }

    pub async fn delete(&self, id: &str) -> Result<()> {
        let session = self
            .sessions
            .lock()
            .expect("lock poisoned")
            .entries
            .get(id)
            .cloned();
        if session.is_none() && self.store.get_session(id).await?.is_none() {
            bail!("会话不存在: {id}");
        }
        if let Some(session) = &session {
            if session.is_busy() {
                bail!("会话正忙，请先停止当前回合或等待压缩结束");
            }
            // A detached review is not part of the session's turn state; stop
            // it before the row and files disappear underneath it.
            session.preempt_review(crate::review::CANCEL_TIMEOUT).await;
            if !session.mark_deleted_if_idle() {
                bail!("会话正忙，请先停止当前回合或等待压缩结束");
            }
            // `maybe_spawn` installs before spawning. If one slipped in between
            // preempt and the Deleted transition, cancel it; new installs now
            // fail on the Deleted check.
            session.cancel_review();
            session.clear_queue();
        }
        // Queued admissions leave only through deletion; the FK cascade would
        // otherwise drop them silently without a terminal state.
        let child_ids = match self.store.subagent_child_session_ids(id).await {
            Ok(ids) => ids,
            Err(err) => {
                // The session is already marked `Deleted`; without the rollback
                // it stays unusable and undeletable for the life of the cache.
                if let Some(session) = &session {
                    session.restore_after_failed_delete();
                }
                return Err(err);
            }
        };
        if let Err(err) = self
            .store
            .cancel_queued_admissions(id, "session deleted")
            .await
        {
            if let Some(session) = &session {
                session.restore_after_failed_delete();
            }
            return Err(err);
        }
        if let Err(err) = self.store.delete_session(id).await {
            if let Some(session) = &session {
                session.restore_after_failed_delete();
            }
            return Err(err);
        }
        self.sessions.lock().expect("lock poisoned").remove(id);
        // Child sessions are unreachable once the parent is gone; drop their
        // rows and directories explicitly so nothing is left orphaned on disk.
        for child_id in child_ids {
            self.sessions
                .lock()
                .expect("lock poisoned")
                .remove(&child_id);
            match self.store.delete_session(&child_id).await {
                Ok(()) => self.remove_session_dirs(&child_id),
                Err(err) => log::warn!("删除子代理会话失败 {child_id}: {err:#}"),
            }
        }
        // The row is already committed: file cleanup is best-effort, like Hermes'
        // post-delete retention work. A failure must not resurrect the session.
        self.remove_session_dirs(id);
        Ok(())
    }

    pub async fn get_or_create_route(
        &self,
        route: &str,
        model: &str,
        system_prompt: String,
        preset: Option<&crate::preset::Preset>,
    ) -> Result<Arc<Session>> {
        if let Some(session_id) = self.store.get_route(route).await?
            && let Ok(session) = self.resume(&session_id).await
        {
            return Ok(session);
        }
        let session = self
            .create_with_preset(model, system_prompt, preset)
            .await?;
        self.store.set_route(route, &session.id).await?;
        Ok(session)
    }

    pub async fn set_route(&self, route: &str, session_id: &str) -> Result<()> {
        self.store.set_route(route, session_id).await
    }
}
