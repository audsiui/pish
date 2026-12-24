use super::model::CurrentTurn;
use super::model::SessionActivity;
use super::model::SessionState;
use super::*;
use crate::store::Store;
use anyhow::Result;
use tokio_util::sync::CancellationToken;

/// Turn a persisted steer item into a standalone queued prompt. Returns None
/// for in-memory-only steering (a subagent correction has no admission).
pub fn prompt_from_steer(item: SteerItem) -> Option<QueuedPrompt> {
    let admission_id = item.admission_id?;
    Some(QueuedPrompt {
        admission_id,
        turn_id: uuid::Uuid::new_v4().to_string(),
        input: item.input,
        kind: item.kind,
        created_at: item.created_at,
        cancel: CancellationToken::new(),
        events: crate::turn::turn_events().0,
        from_steer: true,
    })
}

impl Session {
    pub fn resume_queue(&self) {
        let mut state = self.state.lock().expect("lock poisoned");
        state.paused = false;
        self.info.lock().expect("lock poisoned").queue_paused = false;
    }

    /// Put a session back into the recovery-paused state after a failed retry
    /// submit, matching the database rollback done by `restore_recovery_pause`.
    pub fn restore_recovery_paused(&self, interrupted_at: Option<String>) {
        let mut state = self.state.lock().expect("lock poisoned");
        state.paused = true;
        let mut info = self.info.lock().expect("lock poisoned");
        info.queue_paused = true;
        if interrupted_at.is_some() {
            info.interrupted_at = interrupted_at;
        }
    }

    pub fn is_queue_paused(&self) -> bool {
        self.state.lock().expect("lock poisoned").paused
    }

    pub fn queued_len(&self) -> usize {
        self.state.lock().expect("lock poisoned").queue.len()
    }

    /// Accept a correction for a running turn, atomically with the turn's
    /// activity state. Returns Ok(None) when accepted, Ok(Some(item)) when the
    /// caller should fall back to a normal prompt admission (idle/compacting),
    /// and Err when the pending steer cap is reached.
    pub fn try_enqueue_steer(
        &self,
        item: SteerItem,
        max_pending: usize,
    ) -> std::result::Result<Option<SteerItem>, String> {
        let mut state = self.state.lock().expect("lock poisoned");
        if state.deleting {
            return Err("会话正在删除".to_string());
        }
        if state.activity != SessionActivity::Running || state.paused {
            return Ok(Some(item));
        }
        if state.steers.len() >= max_pending {
            return Err(format!("插话队列已满（最多 {max_pending} 条）"));
        }
        state.steers.push_back(item);
        Ok(None)
    }

    /// In-memory correction used by the parent agent steering a child.
    pub fn queue_steering(&self, text: &str) -> usize {
        let mut state = self.state.lock().expect("lock poisoned");
        state.steers.push_back(SteerItem::new(
            None,
            crate::turn::TurnInput::text(text),
            PromptKind::User,
            crate::store::now(),
        ));
        state.steers.len()
    }

    pub fn steer_snapshot(&self) -> Vec<SteerItemInfo> {
        let state = self.state.lock().expect("lock poisoned");
        state
            .steers
            .iter()
            .filter_map(|item| item.admission_id.as_ref().map(|id| (id, item)))
            .enumerate()
            .map(|(index, (admission_id, item))| {
                let preview = item
                    .input
                    .text
                    .chars()
                    .take(120)
                    .collect::<String>()
                    .replace(['\n', '\r'], " ");
                SteerItemInfo {
                    admission_id: admission_id.clone(),
                    position: index + 1,
                    text_preview: preview,
                    origin: item
                        .input
                        .origin
                        .as_ref()
                        .map(crate::channel::ChannelRoute::as_wire),
                    kind: item.kind.as_str().to_string(),
                    created_at: item.created_at.clone(),
                }
            })
            .collect()
    }

    pub fn remove_steer(&self, admission_id: &str) -> Option<SteerItem> {
        let mut state = self.state.lock().expect("lock poisoned");
        let index = state
            .steers
            .iter()
            .position(|item| item.admission_id.as_deref() == Some(admission_id))?;
        state.steers.remove(index)
    }

    pub fn clear_steers(&self) -> Vec<SteerItem> {
        self.state
            .lock()
            .expect("lock poisoned")
            .steers
            .drain(..)
            .collect()
    }

    fn pop_next_locked(&self, state: &mut SessionState) -> Option<QueuedPrompt> {
        if state.paused {
            state.activity = SessionActivity::Idle;
            return None;
        }
        if let Some(index) = state
            .steers
            .iter()
            .position(|item| item.admission_id.is_some())
            && let Some(item) = state.steers.remove(index)
            && let Some(prompt) = prompt_from_steer(item)
        {
            *self.current_turn.lock().expect("lock poisoned") =
                Some(CurrentTurn::from_prompt(&prompt));
            state.activity = SessionActivity::Running;
            return Some(prompt);
        }
        if let Some(queued) = state.queue.pop_front() {
            *self.current_turn.lock().expect("lock poisoned") =
                Some(CurrentTurn::from_prompt(&queued));
            state.activity = SessionActivity::Running;
            Some(queued)
        } else {
            state.activity = SessionActivity::Idle;
            None
        }
    }

    /// Start the next queued prompt only when this session is truly idle.
    /// A paused or busy session keeps its queue untouched.
    pub fn take_next_if_idle(&self) -> Option<QueuedPrompt> {
        let mut state = self.state.lock().expect("lock poisoned");
        if state.activity != SessionActivity::Idle || state.paused {
            return None;
        }
        self.pop_next_locked(&mut state)
    }

    /// Start the next queued prompt, or go idle. Pending persisted corrections
    /// take priority at the idle boundary. A paused session keeps its queue
    /// and corrections untouched: those admissions wait for `/discard`.
    pub fn take_next(&self) -> Option<QueuedPrompt> {
        let mut state = self.state.lock().expect("lock poisoned");
        self.pop_next_locked(&mut state)
    }

    /// Drop every in-memory queued prompt (session deletion). Callers mark the
    /// matching admissions cancelled in the database.
    pub fn clear_queue(&self) -> Vec<QueuedPrompt> {
        self.state
            .lock()
            .expect("lock poisoned")
            .queue
            .drain(..)
            .collect::<Vec<_>>()
    }

    pub fn queue_snapshot(&self) -> Vec<QueueItem> {
        let state = self.state.lock().expect("lock poisoned");
        state
            .queue
            .iter()
            .enumerate()
            .map(|(index, queued)| {
                let preview = queued
                    .input
                    .text
                    .chars()
                    .take(120)
                    .collect::<String>()
                    .replace(['\n', '\r'], " ");
                QueueItem {
                    admission_id: queued.admission_id.clone(),
                    position: index + 1,
                    text_preview: preview,
                    origin: queued
                        .input
                        .origin
                        .as_ref()
                        .map(crate::channel::ChannelRoute::as_wire),
                    kind: queued.kind.as_str().to_string(),
                    created_at: queued.created_at.clone(),
                }
            })
            .collect()
    }

    pub fn remove_queued(&self, admission_id: &str) -> Option<(usize, QueuedPrompt)> {
        let mut state = self.state.lock().expect("lock poisoned");
        let index = state
            .queue
            .iter()
            .position(|queued| queued.admission_id == admission_id)?;
        state.queue.remove(index).map(|prompt| (index, prompt))
    }

    pub fn restore_queued_at(&self, index: usize, prompt: QueuedPrompt) {
        let mut state = self.state.lock().expect("lock poisoned");
        let index = index.min(state.queue.len());
        state.queue.insert(index, prompt);
    }

    pub async fn clear_interrupted(&self, store: &Store) -> Result<()> {
        store.clear_interrupted(&self.id).await?;
        self.info.lock().expect("lock poisoned").interrupted_at = None;
        Ok(())
    }

    pub fn begin_or_enqueue(
        &self,
        prompt: QueuedPrompt,
        placement: QueuePlacement,
        max_queue: usize,
    ) -> std::result::Result<StartOutcome, String> {
        let mut state = self.state.lock().expect("lock poisoned");
        if state.deleting {
            return Err("会话正在删除".to_string());
        }
        match state.activity {
            SessionActivity::Idle if !state.paused => {
                *self.current_turn.lock().expect("lock poisoned") =
                    Some(CurrentTurn::from_prompt(&prompt));
                state.activity = SessionActivity::Running;
                Ok(StartOutcome::Started(Box::new(prompt)))
            }
            SessionActivity::Running | SessionActivity::Compacting | SessionActivity::Idle => {
                if prompt.kind == PromptKind::User && state.queue.len() >= max_queue {
                    return Err(format!("队列已满（最多 {max_queue} 条）"));
                }
                match placement {
                    QueuePlacement::Back => state.queue.push_back(prompt),
                    QueuePlacement::FrontNotice => {
                        let index = state
                            .queue
                            .iter()
                            .position(|queued| !queued.kind.is_notice())
                            .unwrap_or(state.queue.len());
                        state.queue.insert(index, prompt);
                    }
                }
                Ok(StartOutcome::Queued)
            }
            SessionActivity::Deleted => Err("会话已删除".to_string()),
        }
    }

    pub fn begin_compaction(&self) -> bool {
        let mut state = self.state.lock().expect("lock poisoned");
        if state.deleting
            || state.activity != SessionActivity::Idle
            || !state.queue.is_empty()
            || state.paused
        {
            return false;
        }
        state.activity = SessionActivity::Compacting;
        true
    }

    pub fn finish_turn(&self) -> Option<QueuedPrompt> {
        self.take_next()
    }

    /// End the current turn without popping the next queued prompt. Used when
    /// the daemon is shutting down: the persisted queue stays intact for the
    /// next startup and no prompt is dropped from the in-memory queue.
    pub fn finish_turn_keep_queue(&self) {
        *self.current_turn.lock().expect("lock poisoned") = None;
        let mut state = self.state.lock().expect("lock poisoned");
        if matches!(
            state.activity,
            SessionActivity::Running | SessionActivity::Compacting
        ) {
            state.activity = SessionActivity::Idle;
        }
    }

    pub fn finish_compaction(&self) -> Option<QueuedPrompt> {
        self.take_next()
    }

    /// Put a notice steer back into the queue as a normal notice turn (used
    /// when the foreground turn is interrupted before consuming it).
    pub fn requeue_notice_steer(
        &self,
        item: SteerItem,
    ) -> std::result::Result<StartOutcome, String> {
        if item.kind != PromptKind::User {
            let prompt =
                prompt_from_steer(item).ok_or_else(|| "通知插话缺少 admission".to_string())?;
            let mut state = self.state.lock().expect("lock poisoned");
            if state.deleting {
                return Err("会话正在删除".to_string());
            }
            if state.activity == SessionActivity::Deleted {
                return Err("会话已删除".to_string());
            }
            if state.activity == SessionActivity::Idle && !state.paused {
                *self.current_turn.lock().expect("lock poisoned") =
                    Some(CurrentTurn::from_prompt(&prompt));
                state.activity = SessionActivity::Running;
                return Ok(StartOutcome::Started(Box::new(prompt)));
            }
            let index = state
                .queue
                .iter()
                .position(|queued| !queued.kind.is_notice())
                .unwrap_or(state.queue.len());
            state.queue.insert(index, prompt);
            Ok(StartOutcome::Queued)
        } else {
            Err("用户插话不能作为通知回合排队".to_string())
        }
    }

    pub fn mark_deleted_if_idle(&self) -> bool {
        let mut state = self.state.lock().expect("lock poisoned");
        if state.activity != SessionActivity::Idle {
            return false;
        }
        state.activity = SessionActivity::Deleted;
        true
    }

    pub fn is_deleted(&self) -> bool {
        self.state.lock().expect("lock poisoned").activity == SessionActivity::Deleted
    }
}
