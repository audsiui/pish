use super::*;

impl Session {
    pub fn set_clarify_available(&self, available: bool) {
        self.clarify_available
            .store(available, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn clarify_available(&self) -> bool {
        self.clarify_available
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Install the turn's one waiting question. False means another question
    /// is still pending (a bug: tool calls are serial), never "replaced".
    pub fn begin_clarify(&self, pending: PendingClarify) -> bool {
        let mut slot = self.pending_clarify.lock().expect("lock poisoned");
        if slot.is_some() {
            return false;
        }
        *slot = Some(pending);
        true
    }

    /// Resolve the pending question. `values` is empty for a skip; the answer
    /// channel decides whether the tool sees an answer or `skipped`.
    pub fn answer_clarify(&self, id: &str, values: Vec<String>) -> std::result::Result<(), String> {
        let mut slot = self.pending_clarify.lock().expect("lock poisoned");
        let Some(pending) = slot.as_ref() else {
            return Err("提问已结束或已过期".to_string());
        };
        if pending.id != id {
            return Err("提问已更新，请重新回答".to_string());
        }
        let Some(mut pending) = slot.take() else {
            return Err("提问已结束或已过期".to_string());
        };
        let Some(sender) = pending.answer.take() else {
            return Err("提问已结束或已过期".to_string());
        };
        sender
            .send(values)
            .map_err(|_| "提问已结束或已过期".to_string())
    }

    /// Flip one multi-select option and return the checked indices. Single
    /// select surfaces never call this; the tool still accepts one value.
    pub fn toggle_clarify(
        &self,
        id: &str,
        option: usize,
    ) -> std::result::Result<Vec<usize>, String> {
        let mut slot = self.pending_clarify.lock().expect("lock poisoned");
        let Some(pending) = slot.as_mut() else {
            return Err("提问已结束或已过期".to_string());
        };
        if pending.id != id {
            return Err("提问已更新，请重新回答".to_string());
        }
        if pending
            .choices
            .as_ref()
            .is_none_or(|choices| option >= choices.len())
        {
            return Err(format!("选项不存在: {option}"));
        }
        if !pending.selected.remove(&option) {
            pending.selected.insert(option);
        }
        let mut selected = pending.selected.iter().copied().collect::<Vec<_>>();
        selected.sort_unstable();
        Ok(selected)
    }

    /// Switch the pending question into free-text capture (the "Other" row).
    pub fn await_clarify_text(&self, id: &str) -> std::result::Result<(), String> {
        let mut slot = self.pending_clarify.lock().expect("lock poisoned");
        let Some(pending) = slot.as_mut() else {
            return Err("提问已结束或已过期".to_string());
        };
        if pending.id != id {
            return Err("提问已更新，请重新回答".to_string());
        }
        pending.awaiting_text = true;
        Ok(())
    }

    /// Abandon the question: the waiter wakes as `cancelled`, exactly as if
    /// the turn had been interrupted. Used when the surface switches away and
    /// no one can answer any more.
    #[cfg(test)] // IPC surface removed; tests exercise abandoned questions.
    pub fn cancel_clarify(&self, id: &str) -> bool {
        let mut slot = self.pending_clarify.lock().expect("lock poisoned");
        if slot.as_ref().is_some_and(|pending| pending.id == id) {
            *slot = None;
            return true;
        }
        false
    }

    /// Drop the question only when it still belongs to `id`; a stale clear
    /// must not cancel the next question.
    pub fn clear_clarify(&self, id: &str) {
        let mut slot = self.pending_clarify.lock().expect("lock poisoned");
        if slot.as_ref().is_some_and(|pending| pending.id == id) {
            *slot = None;
        }
    }

    /// Record the message that shows the question, so a reply to it can be read
    /// as an answer instead of a new turn.
    pub fn set_clarify_card(&self, id: &str, message_id: i32) {
        let mut slot = self.pending_clarify.lock().expect("lock poisoned");
        if let Some(pending) = slot.as_mut()
            && pending.id == id
        {
            pending.card_message_id = Some(message_id);
        }
    }

    pub fn pending_clarify_info(&self) -> Option<PendingClarifyInfo> {
        let slot = self.pending_clarify.lock().expect("lock poisoned");
        slot.as_ref().map(|pending| PendingClarifyInfo {
            id: pending.id.clone(),
            question: pending.question.clone(),
            choices: pending.choices.clone(),
            multi_select: pending.multi_select,
            index: pending.index,
            total: pending.total,
            chat_id: pending.chat_id,
            selected: {
                let mut selected = pending.selected.iter().copied().collect::<Vec<_>>();
                selected.sort_unstable();
                selected
            },
            awaiting_text: pending.awaiting_text,
            card_message_id: pending.card_message_id,
        })
    }
}
