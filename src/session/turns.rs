use super::model::CurrentTurn;
use super::model::SessionActivity;
use super::*;
use crate::turn::TurnEvents;
use tokio_util::sync::CancellationToken;

impl Session {
    pub fn restore_after_failed_delete(&self) {
        let mut state = self.state.lock().expect("lock poisoned");
        if state.activity == SessionActivity::Deleted {
            state.activity = SessionActivity::Idle;
        }
    }

    pub fn push_notice(&self, notice: SessionNotice) {
        self.notices.lock().expect("lock poisoned").push(notice);
    }

    pub fn take_notices(&self) -> Vec<SessionNotice> {
        std::mem::take(&mut *self.notices.lock().expect("lock poisoned"))
    }

    /// Drain corrections a finished subagent turn never consumed.
    pub fn take_steering(&self) -> Vec<String> {
        std::mem::take(&mut *self.steering.lock().expect("lock poisoned"))
    }

    /// The session's notice-turn stream; a CLI subscribes to it to render
    /// background subagent results.
    pub fn notice_events(&self) -> TurnEvents {
        self.notice_events.clone()
    }

    pub fn register_turn(
        &self,
        turn_id: &str,
        admission_id: Option<&str>,
        events: TurnEvents,
        cancel: CancellationToken,
    ) {
        *self.current_turn.lock().expect("lock poisoned") = Some(CurrentTurn {
            turn_id: turn_id.to_string(),
            admission_id: admission_id.map(ToString::to_string),
            events,
            cancel,
        });
    }

    /// Clear the generation only when it still matches: a late finisher must
    /// never wipe the turn that replaced it.
    pub fn finish_turn_state(&self, turn_id: &str) {
        let mut current = self.current_turn.lock().expect("lock poisoned");
        if current.as_ref().is_some_and(|turn| turn.turn_id == turn_id) {
            *current = None;
            // A question belongs to the turn that asked it; a late finisher
            // must not leave a sender behind for the next turn to trip over.
            *self.pending_clarify.lock().expect("lock poisoned") = None;
        }
    }

    /// The live turn's id and event stream for a reconnecting viewer. The
    /// receiver is a new subscriber; events sent while nobody listened are not
    /// replayed (the session's question slot covers the one blocking state).
    pub fn current_turn_events(&self) -> Option<(String, TurnEvents)> {
        self.current_turn
            .lock()
            .expect("lock poisoned")
            .as_ref()
            .map(|turn| (turn.turn_id.clone(), turn.events.clone()))
    }

    /// Queued admissions keep their event sender. A reconnecting viewer that
    /// missed the submit response can still attach before they start.
    pub fn queued_turn_events(&self) -> Vec<(String, TurnEvents)> {
        let state = self.state.lock().expect("lock poisoned");
        state
            .queue
            .iter()
            .map(|queued| (queued.turn_id.clone(), queued.events.clone()))
            .collect()
    }

    #[allow(dead_code)] // diagnostics/tests; interrupt(None) is the production stop path
    pub fn active_turn_id(&self) -> Option<String> {
        self.current_turn
            .lock()
            .expect("lock poisoned")
            .as_ref()
            .map(|turn| turn.turn_id.clone())
    }

    /// Attach a new subscriber to a live turn, or to a queued admission that
    /// has not started yet. A queued prompt keeps its broadcast sender, so a
    /// reconnect can stream the answer once the queue drains.
    pub fn attach(&self, admission_id: Option<&str>, turn_id: Option<&str>) -> AttachResult {
        let current = self.current_turn.lock().expect("lock poisoned").clone();
        if let Some(current) = current {
            let matches = turn_id.is_some_and(|expected| expected == current.turn_id)
                || admission_id
                    .is_some_and(|expected| current.admission_id.as_deref() == Some(expected));
            if matches {
                return AttachResult::Attached {
                    receiver_count: current.events.receiver_count(),
                    events: current.events,
                    running: true,
                    turn_id: current.turn_id,
                    admission_id: current.admission_id,
                };
            }
        }
        if let Some(admission_id) = admission_id {
            let state = self.state.lock().expect("lock poisoned");
            if let Some(queued) = state
                .queue
                .iter()
                .find(|queued| queued.admission_id == admission_id)
            {
                return AttachResult::Attached {
                    receiver_count: queued.events.receiver_count(),
                    events: queued.events.clone(),
                    running: false,
                    turn_id: queued.turn_id.clone(),
                    admission_id: Some(queued.admission_id.clone()),
                };
            }
        }
        AttachResult::NotFound
    }
}
