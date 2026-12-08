use super::model::SessionActivity;
use super::*;
use std::path::Path;
use std::time::Duration;

impl Session {
    pub fn install_review(&self, run: ReviewRun) -> bool {
        if self.state.lock().expect("lock poisoned").activity == SessionActivity::Deleted {
            return false;
        }
        let mut slot = self.review.lock().expect("lock poisoned");
        if slot.as_ref().is_some_and(|existing| !existing.is_done()) {
            return false;
        }
        *slot = Some(run);
        true
    }

    pub fn review_running(&self) -> bool {
        self.review
            .lock()
            .expect("lock poisoned")
            .as_ref()
            .is_some_and(|run| !run.is_done())
    }

    /// Cancel the live review and report its id. Waiting is the caller's
    /// bounded job; `/stop` must not block on a wedged provider call.
    pub fn cancel_review(&self) -> Option<String> {
        let slot = self.review.lock().expect("lock poisoned");
        let run = slot.as_ref()?;
        if run.is_done() || run.is_cancelled() {
            return None;
        }
        run.cancel();
        Some(run.id().to_string())
    }

    /// Cancel and wait, bounded. Returns true when no review is running or it
    /// acknowledged promptly; false when the caller should proceed anyway.
    pub async fn preempt_review(&self, timeout: Duration) -> bool {
        let run = self.review.lock().expect("lock poisoned").clone();
        let Some(run) = run else {
            return true;
        };
        if run.is_done() {
            return true;
        }
        run.cancel();
        if tokio::time::timeout(timeout, run.wait_done()).await.is_ok() {
            true
        } else {
            log::warn!("背景自审未在 {timeout:?} 内停止；前台继续");
            false
        }
    }

    /// Identity-scoped cleanup: a late finisher must never wipe a newer review.
    pub fn finish_review(&self, id: &str) {
        let mut slot = self.review.lock().expect("lock poisoned");
        if slot.as_ref().is_some_and(|run| run.id() == id)
            && let Some(run) = slot.take()
        {
            run.finish();
        }
    }

    #[cfg(test)]
    pub async fn wait_review_done(&self) {
        let run = self.review.lock().expect("lock poisoned").clone();
        if let Some(run) = run {
            run.wait_done().await;
        }
    }

    pub fn record_review_summary(&self, summary: String) {
        *self.last_review_summary.lock().expect("lock poisoned") = Some(summary);
    }

    pub fn last_review_summary(&self) -> Option<String> {
        self.last_review_summary
            .lock()
            .expect("lock poisoned")
            .clone()
    }

    /// Remember the content hash a full read saw for `path`, so `write_file`
    /// can refuse to overwrite content the model never saw. A partial read
    /// never establishes the baseline.
    pub fn mark_read(&self, path: &Path, hash: u64, full: bool) {
        if full {
            self.read_files
                .lock()
                .expect("lock poisoned")
                .insert(path.to_path_buf(), hash);
        }
    }

    /// Drop the baseline: after an edit the model no longer holds the full
    /// content it would need to rewrite the file safely.
    pub fn clear_read(&self, path: &Path) {
        self.read_files.lock().expect("lock poisoned").remove(path);
    }

    pub fn read_hash(&self, path: &Path) -> Option<u64> {
        self.read_files
            .lock()
            .expect("lock poisoned")
            .get(path)
            .copied()
    }
}
