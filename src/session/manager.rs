use super::cache::CacheLimits;
#[cfg(test)]
use super::cache::DEFAULT_MAX_CACHED_SESSION_BYTES;
#[cfg(test)]
use super::cache::DEFAULT_MAX_CACHED_SESSIONS;
use super::cache::SessionCache;
use super::*;
use crate::store::{SessionListScope, Store};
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
    /// Per-session recovery/retry/discard lock. Entries hold weak references so
    /// idle sessions do not accumulate mutexes in long-lived daemons.
    pub(super) recovery_locks:
        Mutex<std::collections::HashMap<String, std::sync::Weak<tokio::sync::Mutex<()>>>>,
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
            recovery_locks: Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// Acquire the per-session recovery lock. Different sessions use different
    /// mutexes and never block each other; callers must not acquire two session
    /// locks at once, so the lock order stays a single lock per operation.
    pub async fn lock_session_ops(&self, session_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.recovery_locks.lock().expect("lock poisoned");
            match locks.get(session_id).and_then(std::sync::Weak::upgrade) {
                Some(lock) => lock,
                None => {
                    let lock = Arc::new(tokio::sync::Mutex::new(()));
                    locks.insert(session_id.to_string(), Arc::downgrade(&lock));
                    lock
                }
            }
        };
        lock.lock_owned().await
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

    #[cfg(test)]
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
        self.create_with_preset_channel(model, system_prompt, preset, "telegram")
            .await
    }

    pub async fn create_with_preset_channel(
        &self,
        model: &str,
        system_prompt: String,
        preset: Option<&crate::preset::Preset>,
        channel: &str,
    ) -> Result<Arc<Session>> {
        let session = self
            .create_with_kind_channel(
                model,
                system_prompt,
                self.workspace.clone(),
                None,
                "",
                "user",
                channel,
            )
            .await?;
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
                        is_preset: true,
                        ..Default::default()
                    },
                )
                .await?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub async fn create_kind(
        &self,
        model: &str,
        system_prompt: String,
        kind: &str,
    ) -> Result<Arc<Session>> {
        self.create_with_kind(model, system_prompt, self.workspace.clone(), None, "", kind)
            .await
    }

    #[cfg(test)]
    pub async fn create_with_kind(
        &self,
        model: &str,
        system_prompt: String,
        workspace: PathBuf,
        toolsets: Option<Vec<String>>,
        title: &str,
        kind: &str,
    ) -> Result<Arc<Session>> {
        let channel = if kind == "user" { "telegram" } else { "" };
        self.create_with_kind_channel(
            model,
            system_prompt,
            workspace,
            toolsets,
            title,
            kind,
            channel,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal constructor; mirrors the persisted session fields"
    )]
    pub async fn create_with_kind_channel(
        &self,
        model: &str,
        system_prompt: String,
        workspace: PathBuf,
        toolsets: Option<Vec<String>>,
        title: &str,
        kind: &str,
        channel: &str,
    ) -> Result<Arc<Session>> {
        let id = Uuid::new_v4().to_string();
        // Only a deviation from the defaults is stored: a `NULL` row reads back
        // as "inherit the manager's workspace / every tool", so an old row and
        // a fresh user session take the same path.
        let persisted_workspace =
            (workspace != self.workspace).then(|| workspace.to_string_lossy().into_owned());
        let persisted_toolsets = toolsets
            .as_ref()
            .map(|list| serde_json::to_string(list).expect("Vec<String> is serializable"));
        self.store
            .create_session_with_kind_channel(&id, "", model, &system_prompt, kind, channel)
            .await?;
        if let Err(err) = self
            .store
            .set_session_runtime(
                &id,
                persisted_workspace.as_deref(),
                persisted_toolsets.as_deref(),
            )
            .await
        {
            let _ = self.store.delete_session(&id).await;
            return Err(err);
        }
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
        log::info!(
            "会话已创建: 编号={} 类型={} 渠道={} 模型={} 工作区={} 工具集={}",
            session.id,
            kind,
            channel,
            model,
            session.workspace().display(),
            session
                .toolsets()
                .as_ref()
                .map_or_else(|| "all".to_string(), |list| list.join(",")),
        );
        Ok(session)
    }

    /// Create a session bound to an explicit workspace and tool subset (cron).
    #[expect(
        clippy::too_many_arguments,
        reason = "internal constructor; mirrors the persisted cron session fields"
    )]
    pub async fn create_cron(
        &self,
        model: &str,
        system_prompt: String,
        workspace: PathBuf,
        toolsets: Option<Vec<String>>,
        title: &str,
        channel: &str,
        cron_job_id: &str,
        cron_run_id: &str,
    ) -> Result<Arc<Session>> {
        let session = self
            .create_with_kind_channel(
                model,
                system_prompt,
                workspace,
                toolsets,
                title,
                "cron",
                channel,
            )
            .await?;
        if let Err(err) = self
            .store
            .set_session_cron_meta(&session.id, cron_job_id, cron_run_id)
            .await
        {
            let _ = self.delete(&session.id).await;
            return Err(err);
        }
        Ok(session)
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
        let runtime = self.store.session_runtime(id).await?;
        let workspace = runtime
            .as_ref()
            .and_then(|row| row.workspace.clone())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.workspace.clone());
        let toolsets = match runtime
            .as_ref()
            .and_then(|row| row.toolsets_json.as_deref())
        {
            Some(json) => Some(
                serde_json::from_str::<Vec<String>>(json)
                    .with_context(|| format!("会话工具集损坏: {id}"))?,
            ),
            None => None,
        };
        let message_count = messages.len();
        let channel = row.channel.clone();
        let kind = row.kind.clone();
        let model = row.model.clone();
        let session = Arc::new(Session::from_row_with(
            row,
            messages,
            workspace,
            self.shell_dir.join(id),
            toolsets,
        ));
        self.cache_session(session.clone());
        log::debug!(
            "会话从数据库恢复: 编号={id} 类型={kind} 渠道={channel} 模型={model} 消息数={message_count}"
        );
        Ok(session)
    }

    pub async fn get(&self, id: &str) -> Result<Arc<Session>> {
        self.resume(id).await
    }

    #[cfg(test)]
    pub async fn list(&self, limit: i64, scope: SessionListScope) -> Result<Vec<SessionInfo>> {
        Ok(self
            .store
            .list_sessions(limit, scope)
            .await?
            .iter()
            .map(SessionInfo::from)
            .collect())
    }

    pub async fn list_channel(
        &self,
        limit: i64,
        scope: SessionListScope,
        channel: &str,
    ) -> Result<Vec<SessionInfo>> {
        Ok(self
            .store
            .list_sessions_for_channel(limit, scope, channel)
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
    /// after a run: the durable transcript stays available through `resume`.
    ///
    /// The caller must not hold its own clone. Removal is refused while any
    /// other `Arc` is alive (for example the `run_queue` task that is still
    /// delivering pending notices after the terminal event) and while the
    /// session still has in-memory work that dropping the cache entry would
    /// lose.
    pub fn forget(&self, id: &str) -> bool {
        let mut cache = self.sessions.lock().expect("lock poisoned");
        let Some(session) = cache.entries.get(id) else {
            return false;
        };
        if Arc::strong_count(session) > 1
            || !session.is_evictable()
            || session.pending_notice_count() > 0
        {
            return false;
        }
        cache.remove(id);
        true
    }

    /// Whether a cached session is still referenced outside the cache or has
    /// in-memory work (pending notices, queued prompts, a running turn/review)
    /// that must survive. Retention uses this so it never deletes a session
    /// that a finishing turn task still owns.
    pub(crate) fn cached_session_in_use(&self, id: &str) -> bool {
        let cache = self.sessions.lock().expect("lock poisoned");
        let Some(session) = cache.entries.get(id) else {
            return false;
        };
        Arc::strong_count(session) > 1
            || !session.is_evictable()
            || session.pending_notice_count() > 0
    }

    /// Serializes cron retention passes so two parallel jobs cannot both delete
    /// the same candidate.
    pub(crate) fn cron_prune_lock(&self) -> &tokio::sync::Mutex<()> {
        &self.cron_prune
    }

    /// Clone a cached session without loading it from the database.
    pub(crate) fn peek_cached(&self, id: &str) -> Option<Arc<Session>> {
        self.sessions
            .lock()
            .expect("lock poisoned")
            .entries
            .get(id)
            .cloned()
    }

    pub(super) fn cache_session(&self, session: Arc<Session>) {
        let mut cache = self.sessions.lock().expect("lock poisoned");
        cache.insert(session);
        self.evict_locked(&mut cache);
    }

    /// Re-run eviction against the sessions' current sizes.
    ///
    /// `cache_session` measures a session when it enters the map, before it has
    /// any history; a session that grows during its turn can leave the cache
    /// over the byte limit. Callers invoke this once the last external `Arc`
    /// is gone, so the strong-count gate can actually free it.
    pub(crate) fn enforce_limits(&self) {
        let mut cache = self.sessions.lock().expect("lock poisoned");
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

    /// Retry directory cleanup after the caller has stopped background
    /// processes. The first pass may have lost a race against a script file.
    pub(crate) fn cleanup_deleted_dirs(&self, id: &str, child_ids: &[String]) {
        for child_id in child_ids {
            self.remove_session_dirs(child_id);
        }
        self.remove_session_dirs(id);
    }

    pub async fn resolve_unknown(&self, session_id: &str) -> Result<usize> {
        let resolved = self.store.resolve_unknown(session_id).await?;
        let session = self.resume(session_id).await?;
        session.resume_queue();
        session.clear_interrupted(&self.store).await?;
        Ok(resolved)
    }

    pub async fn delete(&self, id: &str) -> Result<Vec<String>> {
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
            session.clear_steers();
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
        if let Err(err) = self.store.delete_session_tree(id, &child_ids).await {
            if let Some(session) = &session {
                session.restore_after_failed_delete();
            }
            return Err(err);
        }
        // The rows are already committed: cache and file cleanup are best-effort.
        // A failure must not resurrect the session.
        {
            let mut cache = self.sessions.lock().expect("lock poisoned");
            cache.remove(id);
            for child_id in &child_ids {
                cache.remove(child_id);
            }
        }
        self.cleanup_deleted_dirs(id, &child_ids);
        log::info!("会话已删除: 编号={} 子会话数={}", id, child_ids.len());
        Ok(child_ids)
    }

    pub async fn get_or_create_route_filtered(
        &self,
        route: &str,
        model: &str,
        system_prompt: String,
        preset: Option<&crate::preset::Preset>,
        accept: impl Fn(&Session) -> bool,
    ) -> Result<Arc<Session>> {
        if let Some(session_id) = self.store.get_route(route).await?
            && let Ok(session) = self.resume(&session_id).await
            && accept(&session)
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
        self.store.set_route(route, session_id).await?;
        log::info!("路由已切换: 路由={route} 会话={session_id}");
        Ok(())
    }
}
