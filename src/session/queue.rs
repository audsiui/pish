use super::model::CurrentTurn;
use super::model::SessionActivity;
use super::*;
use crate::store::Store;
use anyhow::Result;

impl Session {
    pub fn resume_queue(&self) {
        let mut state = self.state.lock().expect("lock poisoned");
        state.paused = false;
        self.info.lock().expect("lock poisoned").queue_paused = false;
    }

    pub fn is_queue_paused(&self) -> bool {
        self.state.lock().expect("lock poisoned").paused
    }

    pub fn queued_len(&self) -> usize {
        self.state.lock().expect("lock poisoned").queue.len()
    }

    /// Start the next queued prompt only when this session is truly idle.
    /// A paused or busy session keeps its queue untouched.
    pub fn take_next_if_idle(&self) -> Option<QueuedPrompt> {
        let mut state = self.state.lock().expect("lock poisoned");
        if state.activity != SessionActivity::Idle || state.paused {
            return None;
        }
        if let Some(queued) = state.queue.pop_front() {
            *self.current_turn.lock().expect("lock poisoned") =
                Some(CurrentTurn::from_prompt(&queued));
            state.activity = SessionActivity::Running;
            Some(queued)
        } else {
            None
        }
    }

    /// Start the next queued prompt, or go idle. A paused session keeps its
    /// queue untouched: those admissions wait for `/discard`.
    pub fn take_next(&self) -> Option<QueuedPrompt> {
        let mut state = self.state.lock().expect("lock poisoned");
        if state.paused {
            state.activity = SessionActivity::Idle;
            return None;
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
        if state.activity != SessionActivity::Idle || !state.queue.is_empty() || state.paused {
            return false;
        }
        state.activity = SessionActivity::Compacting;
        true
    }

    pub fn finish_turn(&self) -> Option<QueuedPrompt> {
        self.take_next()
    }

    pub fn finish_compaction(&self) -> Option<QueuedPrompt> {
        self.take_next()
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
