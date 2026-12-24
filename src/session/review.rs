use super::model::ReadState;
use super::model::SessionActivity;
use super::*;
use std::path::Path;
use std::time::Duration;

impl Session {
    pub fn install_review(&self, run: ReviewRun) -> bool {
        let state = self.state.lock().expect("lock poisoned");
        if state.deleting || state.activity == SessionActivity::Deleted {
            return false;
        }
        drop(state);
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

    /// Remember which lines of `path` a read rendered and whether that covers
    /// the whole file. A different hash starts over: the previously read lines
    /// describe content that is no longer on disk. Returns `complete`.
    pub fn mark_read(
        &self,
        path: &Path,
        hash: u64,
        start: usize,
        end: usize,
        total: usize,
    ) -> bool {
        let mut files = self.read_files.lock().expect("lock poisoned");
        let state = files
            .entry(path.to_path_buf())
            .or_insert_with(|| ReadState {
                hash,
                covered: Vec::new(),
                complete: total == 0,
            });
        if state.hash != hash {
            state.hash = hash;
            state.covered.clear();
            state.complete = total == 0;
        }
        let end = end.min(total);
        if start < end {
            state.covered.push(start..end);
            merge_coverage(&mut state.covered);
        }
        // A completed write already established full knowledge of the bytes on
        // disk. A later partial read describes the same content and must not
        // revoke that baseline; only a hash change starts over.
        state.complete |= coverage_is_complete(&state.covered, total);
        state.complete
    }

    /// A completed write replaces the baseline with the bytes now on disk.
    pub fn mark_written(&self, path: &Path, hash: u64) {
        self.read_files.lock().expect("lock poisoned").insert(
            path.to_path_buf(),
            ReadState {
                hash,
                covered: Vec::new(),
                complete: true,
            },
        );
    }

    /// Drop the baseline: after an edit the model no longer holds the full
    /// content it would need to rewrite the file safely.
    pub fn clear_read(&self, path: &Path) {
        self.read_files.lock().expect("lock poisoned").remove(path);
    }

    /// `(hash, complete)`: what the model saw and whether it saw all of it.
    pub fn read_baseline(&self, path: &Path) -> Option<(u64, bool)> {
        self.read_files
            .lock()
            .expect("lock poisoned")
            .get(path)
            .map(|state| (state.hash, state.complete))
    }
}

/// Sort and merge overlapping or adjacent page ranges so a long read costs one
/// range per file, not one per page.
fn merge_coverage(ranges: &mut Vec<std::ops::Range<usize>>) {
    ranges.sort_by_key(|range| range.start);
    let mut merged: Vec<std::ops::Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges.drain(..) {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => {
                last.end = last.end.max(range.end);
            }
            _ => merged.push(range),
        }
    }
    *ranges = merged;
}

fn coverage_is_complete(covered: &[std::ops::Range<usize>], total: usize) -> bool {
    if total == 0 {
        return true;
    }
    let mut cursor = 0usize;
    for range in covered {
        if range.start > cursor {
            return false;
        }
        cursor = cursor.max(range.end);
        if cursor >= total {
            return true;
        }
    }
    false
}
