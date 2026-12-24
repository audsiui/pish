use super::model::SessionActivity;
use super::*;
use crate::store::MessageRow;
use crate::store::Store;
use anyhow::Context;
use anyhow::Result;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

impl Session {
    pub fn workspace(&self) -> PathBuf {
        self.workspace.clone()
    }

    /// Restrict the tool surface for this session; `None` means every tool.
    pub fn toolsets(&self) -> Option<Vec<String>> {
        self.toolsets.clone()
    }

    /// Whether this session was created by a cron run.
    pub fn cron(&self) -> bool {
        self.kind == "cron"
    }

    /// Whether this session runs a delegated background task.
    pub fn is_subagent(&self) -> bool {
        self.kind == "subagent"
    }

    pub fn skills_baseline(&self) -> Option<std::collections::HashSet<String>> {
        self.skills_baseline.lock().expect("lock poisoned").clone()
    }

    pub fn set_skills_baseline(&self, names: std::collections::HashSet<String>) {
        *self.skills_baseline.lock().expect("lock poisoned") = Some(names);
    }

    pub fn clear_skills_baseline(&self) {
        *self.skills_baseline.lock().expect("lock poisoned") = None;
    }

    /// Count one completed user turn; true when a memory review is due.
    /// A due counter is reset by the review task after it finishes, not here:
    /// a review that is preempted or cannot start must retry next turn.
    pub fn tick_memory_review(&self, interval: u32) -> bool {
        if interval == 0 {
            return false;
        }
        self.turns_since_memory_review
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1
            >= interval
    }

    /// Count tool iterations; true when a skill review is due. The counter is
    /// reset by the review task after it finishes (see `tick_memory_review`).
    /// A pending skill review stays due even on a turn with no tool iterations,
    /// so a preempted review retries instead of waiting for the next tool use.
    pub fn add_skill_iterations(&self, n: u32, interval: u32) -> bool {
        if interval == 0 {
            return false;
        }
        let counter = &self.iters_since_skill_review;
        if n > 0 {
            counter.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
        }
        counter.load(std::sync::atomic::Ordering::Relaxed) >= interval
    }

    /// Seed the review cadence from persisted history, once per loaded session.
    /// Without this a daemon restart resets both counters to zero and can defer
    /// the next review indefinitely.
    pub fn seed_review_counters(&self, memory_turns: u32, skill_iterations: u32) {
        if self
            .review_counters_seeded
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        self.turns_since_memory_review
            .store(memory_turns, std::sync::atomic::Ordering::Relaxed);
        self.iters_since_skill_review
            .store(skill_iterations, std::sync::atomic::Ordering::Relaxed);
    }

    /// `(user turns, assistant tool rounds)` currently persisted for this session.
    pub fn review_history_counts(&self) -> (u32, u32) {
        let messages = self.messages.lock().expect("lock poisoned");
        let mut user_turns = 0u32;
        let mut tool_rounds = 0u32;
        for message in messages.iter() {
            match message.role.as_str() {
                "user" => user_turns = user_turns.saturating_add(1),
                "assistant"
                    if message.tool_calls.as_deref().is_some_and(|calls| {
                        let calls = calls.trim();
                        !calls.is_empty() && calls != "[]"
                    }) =>
                {
                    tool_rounds = tool_rounds.saturating_add(1);
                }
                _ => {}
            }
        }
        (user_turns, tool_rounds)
    }

    /// A memory write this turn satisfies the memory nudge; start the next
    /// interval from zero instead of reviewing again immediately.
    pub fn reset_memory_review(&self) {
        self.turns_since_memory_review
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn reset_skill_iterations(&self) {
        self.iters_since_skill_review
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn review_counters(&self) -> (u32, u32) {
        (
            self.turns_since_memory_review
                .load(std::sync::atomic::Ordering::Relaxed),
            self.iters_since_skill_review
                .load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    /// Decide whether this non-trivial user turn needs a fresh memory-bank
    /// search or can reuse the session's cached recall report. The generation
    /// check invalidates stale caches after any bank mutation or embedding pass.
    pub fn begin_memory_recall(&self, interval: u32, generation: u64) -> MemoryRecallStep {
        if interval == 0 {
            return MemoryRecallStep::Reuse(None);
        }
        let mut cache = self.memory_recall.lock().expect("lock poisoned");
        if !cache.primed || cache.generation != generation {
            return MemoryRecallStep::Query;
        }
        if cache.turns_since_refresh.saturating_add(1) >= interval {
            return MemoryRecallStep::Query;
        }
        cache.turns_since_refresh = cache.turns_since_refresh.saturating_add(1);
        MemoryRecallStep::Reuse(cache.report.clone())
    }

    pub fn finish_memory_recall(
        &self,
        generation: u64,
        report: Option<crate::memory_bank::RecallReport>,
    ) {
        let mut cache = self.memory_recall.lock().expect("lock poisoned");
        cache.primed = true;
        cache.generation = generation;
        cache.turns_since_refresh = 0;
        cache.report = report;
    }

    pub fn info(&self) -> SessionInfo {
        self.info.lock().expect("lock poisoned").clone()
    }

    pub fn model(&self) -> String {
        self.info.lock().expect("lock poisoned").model.clone()
    }

    pub fn system_prompt(&self) -> Arc<str> {
        self.system_prompt.lock().expect("lock poisoned").clone()
    }

    pub async fn seed_shell(&self, cwd: PathBuf, env: Option<HashMap<String, String>>) {
        self.shell.lock().await.seed_state(cwd, env);
    }

    /// A snapshot that clones only `Arc` pointers: the row bodies stay shared
    /// with the session until a prune rewrites them.
    pub fn messages_snapshot(&self) -> Vec<Arc<MessageRow>> {
        self.messages.lock().expect("lock poisoned").clone()
    }

    /// Borrow the parsed-call cache for a synchronous request rebuild.
    pub(crate) fn tool_call_cache(
        &self,
    ) -> std::sync::MutexGuard<'_, crate::transcript::ToolCallCache> {
        self.tool_calls.lock().expect("lock poisoned")
    }

    /// Rough prompt size of the stored history, without cloning it.
    pub fn estimated_tokens(&self) -> usize {
        let messages = self.messages.lock().expect("lock poisoned");
        messages
            .iter()
            .map(|message| crate::compress::message_tokens(message))
            .fold(0usize, usize::saturating_add)
    }

    #[cfg(test)]
    pub fn page_messages(
        &self,
        limit: usize,
        before_seq: Option<i64>,
    ) -> (Vec<Arc<MessageRow>>, usize, usize) {
        let messages = self.messages.lock().expect("lock poisoned");
        let total = messages.len();
        let matching = messages
            .iter()
            .filter(|message| before_seq.is_none_or(|before| message.seq < before))
            .collect::<Vec<_>>();
        let filtered_total = matching.len();
        let start = filtered_total.saturating_sub(limit);
        let page = matching[start..]
            .iter()
            .map(|row| Arc::clone(row))
            .collect();
        (page, total, filtered_total)
    }

    /// Load the images the replay window asks for, cached per message.
    ///
    /// The returned map is keyed by message id; `transcript::build_api_messages`
    /// takes the slots the plan replays and leaves a text marker for the rest. A
    /// failed load is logged and skipped — a broken attachment never fails a
    /// turn, the model just sees the marker.
    pub async fn load_replay_images(
        &self,
        paths: &crate::paths::PishPaths,
        history: &[Arc<MessageRow>],
        plan: crate::attachments::ImageReplayPlan,
    ) -> HashMap<String, Arc<Vec<crate::attachments::ReplayImage>>> {
        let mut out: HashMap<String, Arc<Vec<crate::attachments::ReplayImage>>> = HashMap::new();
        let mut wanted: Vec<(String, String, String)> = Vec::new();
        {
            let mut cache = self.image_cache.lock().expect("lock poisoned");
            let mut slot = 0usize;
            for row in history {
                let count = row.resolved_image_count();
                if count == 0 {
                    continue;
                }
                let start = slot;
                slot += count;
                if !(start..slot).any(|index| plan.should_replay(index)) {
                    continue;
                }
                if let Some(images) = cache.get(&row.id)
                    && images.len() == count
                {
                    out.insert(row.id.clone(), images);
                } else if let Some(json) = row.attachments_json.clone() {
                    wanted.push((row.id.clone(), row.session_id.clone(), json));
                }
            }
        }
        if wanted.is_empty() {
            return out;
        }
        let attachments = paths.attachments.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            let mut loaded = Vec::with_capacity(wanted.len());
            for (id, session_id, json) in wanted {
                match crate::attachments::load_images(&attachments, &session_id, Some(&json)) {
                    Ok(images) if !images.is_empty() => loaded.push((
                        id,
                        images
                            .into_iter()
                            .map(crate::attachments::ReplayImage::new)
                            .collect::<Vec<_>>(),
                    )),
                    Ok(_) => {}
                    Err(err) => log::warn!("加载图片附件失败: {err:#}"),
                }
            }
            loaded
        })
        .await
        .unwrap_or_default();
        let mut cache = self.image_cache.lock().expect("lock poisoned");
        for (id, images) in loaded {
            let images = cache.insert(id.clone(), images);
            out.insert(id, images);
        }
        out
    }

    pub async fn reload_messages(&self, store: &Store) -> Result<()> {
        let messages = store.load_messages(&self.id).await?;
        let tool_calls = messages
            .iter()
            .filter_map(|message| {
                message.tool_calls.as_ref().map(|_| {
                    (
                        message.id.clone(),
                        Arc::new(crate::transcript::parse_tool_calls(
                            message.tool_calls.as_deref(),
                        )),
                    )
                })
            })
            .collect::<crate::transcript::ToolCallCache>();
        let last_seq = messages
            .iter()
            .map(|message| message.seq)
            .max()
            .unwrap_or(0);
        *self.messages.lock().expect("lock poisoned") =
            messages.into_iter().map(Arc::new).collect();
        *self.tool_calls.lock().expect("lock poisoned") = tool_calls;
        self.info.lock().expect("lock poisoned").last_seq = last_seq;
        Ok(())
    }

    pub async fn set_system_prompt(&self, store: &Store, prompt: &str) -> Result<()> {
        store.update_system_prompt(&self.id, prompt).await?;
        *self.system_prompt.lock().expect("lock poisoned") = Arc::from(prompt);
        self.clear_skills_baseline();
        // The cached prompt size described the previous system prompt.
        self.clear_usage_anchor(store).await?;
        Ok(())
    }

    /// The provider prompt-size anchor for this session, if any.
    pub fn usage_anchor(&self) -> Option<crate::compression::UsageAnchor> {
        self.usage_anchor.lock().expect("lock poisoned").clone()
    }

    /// Record the provider's authoritative prompt size for the request that was
    /// just answered, so the next budget is a delta instead of a full walk.
    pub async fn set_usage_anchor(
        &self,
        store: &Store,
        anchor: &crate::compression::UsageAnchor,
    ) -> Result<()> {
        let json = serde_json::to_string(anchor).context("序列化 usage anchor 失败")?;
        store.set_usage_anchor(&self.id, Some(&json)).await?;
        *self.usage_anchor.lock().expect("lock poisoned") = Some(anchor.clone());
        Ok(())
    }

    /// Any mutation of the prompt before the anchor position invalidates it.
    pub async fn clear_usage_anchor(&self, store: &Store) -> Result<()> {
        if self.usage_anchor.lock().expect("lock poisoned").is_none() {
            return Ok(());
        }
        store.set_usage_anchor(&self.id, None).await?;
        *self.usage_anchor.lock().expect("lock poisoned") = None;
        Ok(())
    }

    pub fn is_busy(&self) -> bool {
        matches!(
            self.state.lock().expect("lock poisoned").activity,
            SessionActivity::Running | SessionActivity::Compacting
        )
    }

    pub fn messages_len(&self) -> usize {
        self.messages.lock().expect("lock poisoned").len()
    }

    /// A session the cache may drop without losing anything a caller could
    /// observe: no turn, no compaction, no queued prompt, no live review.
    pub fn is_evictable(&self) -> bool {
        let (idle, queue_empty, steers_empty, paused, deleting) = {
            let state = self.state.lock().expect("lock poisoned");
            (
                state.activity == SessionActivity::Idle,
                state.queue.is_empty(),
                state.steers.is_empty(),
                state.paused,
                state.deleting,
            )
        };
        idle && queue_empty
            && steers_empty
            && !paused
            && !deleting
            && self.current_turn.lock().expect("lock poisoned").is_none()
            && self
                .review
                .lock()
                .expect("lock poisoned")
                .as_ref()
                .is_none_or(|run| run.is_done())
    }

    /// Rough resident size of this session, used only for cache accounting.
    /// It covers the replayable transcript, the decoded image cache and the
    /// system prompt; per-row struct overhead is approximated.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = self.system_prompt.lock().expect("lock poisoned").len();
        {
            let messages = self.messages.lock().expect("lock poisoned");
            for message in messages.iter() {
                total = total
                    .saturating_add(message.content.len())
                    .saturating_add(message.tool_calls.as_deref().map_or(0, str::len))
                    .saturating_add(message.tool_call_id.as_deref().map_or(0, str::len))
                    .saturating_add(message.name.as_deref().map_or(0, str::len))
                    .saturating_add(message.reasoning_content.as_deref().map_or(0, str::len))
                    .saturating_add(message.attachments_json.as_deref().map_or(0, str::len))
                    .saturating_add(96);
            }
        }
        total.saturating_add(self.image_cache.lock().expect("lock poisoned").bytes)
    }
}
