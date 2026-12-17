use super::*;

impl Session {
    pub fn interrupt(&self, expected: Option<&str>) -> InterruptOutcome {
        let current = self.current_turn.lock().expect("lock poisoned").clone();
        match current {
            Some(turn) => {
                if let Some(expected) = expected
                    && expected != turn.turn_id
                {
                    return InterruptOutcome::Stale {
                        current_turn_id: turn.turn_id,
                    };
                }
                turn.cancel.cancel();
                // A review normally belongs to a finished turn, but a timed-out
                // preemption can leave one alive beside a live turn. Stop both.
                self.cancel_review();
                log::info!("回合已中断: 会话={} 回合={}", self.id, turn.turn_id);
                InterruptOutcome::Interrupted {
                    turn_id: turn.turn_id,
                }
            }
            None => {
                if let Some(review_id) = self.cancel_review() {
                    return InterruptOutcome::ReviewCancelled { review_id };
                }
                if self.is_busy() {
                    InterruptOutcome::Starting
                } else {
                    InterruptOutcome::NotRunning
                }
            }
        }
    }
}
