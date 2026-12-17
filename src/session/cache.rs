use super::*;
use crate::attachments::ReplayImage;
use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::Arc;

/// Bounded cache of decoded replay images, keyed by message id.
///
/// One turn builds its request once per iteration, and every iteration replays
/// the same few newest images. Caching them turns that into one disk read per
/// image per session instead of one per request.
#[derive(Default)]
pub(super) struct ImageCache {
    pub(super) entries: HashMap<String, (Arc<Vec<ReplayImage>>, usize)>,
    pub(super) order: VecDeque<String>,
    pub(super) bytes: usize,
}

pub(super) const IMAGE_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;
pub(super) const IMAGE_CACHE_MAX_ENTRIES: usize = 64;

impl ImageCache {
    pub(super) fn get(&mut self, id: &str) -> Option<Arc<Vec<ReplayImage>>> {
        let (images, _) = self.entries.get(id)?;
        let images = images.clone();
        self.order.retain(|key| key != id);
        self.order.push_back(id.to_string());
        Some(images)
    }

    pub(super) fn insert(&mut self, id: String, images: Vec<ReplayImage>) -> Arc<Vec<ReplayImage>> {
        let size = images
            .iter()
            .map(|image| image.image.data.len() + image.data_url.len())
            .sum::<usize>();
        if let Some((old, old_size)) = self.entries.remove(&id) {
            self.bytes = self.bytes.saturating_sub(old_size);
            drop(old);
            self.order.retain(|key| key != &id);
        }
        let images = Arc::new(images);
        self.entries.insert(id.clone(), (images.clone(), size));
        self.order.push_back(id);
        self.bytes = self.bytes.saturating_add(size);
        while (self.bytes > IMAGE_CACHE_MAX_BYTES || self.entries.len() > IMAGE_CACHE_MAX_ENTRIES)
            && let Some(victim) = self.order.pop_front()
            && let Some((_, freed)) = self.entries.remove(&victim)
        {
            self.bytes = self.bytes.saturating_sub(freed);
        }
        images
    }
}

#[cfg(test)]
pub(super) const DEFAULT_MAX_CACHED_SESSIONS: usize = 32;
#[cfg(test)]
pub(super) const DEFAULT_MAX_CACHED_SESSION_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
/// Defaults mirror `Config::default()`; tests and embedders that call
/// `SessionManager::new` get the same bound as the daemon.
pub(super) struct CacheLimits {
    pub(super) max_sessions: usize,
    pub(super) max_bytes: usize,
}

#[derive(Default)]
pub(super) struct SessionCache {
    pub(super) entries: HashMap<String, Arc<Session>>,
    /// Least-recently-used order; the front is the first eviction candidate.
    pub(super) order: VecDeque<String>,
}

impl SessionCache {
    pub(super) fn get(&mut self, id: &str) -> Option<Arc<Session>> {
        let session = self.entries.get(id)?.clone();
        self.touch(id);
        Some(session)
    }

    pub(super) fn touch(&mut self, id: &str) {
        self.order.retain(|key| key != id);
        self.order.push_back(id.to_string());
    }

    pub(super) fn insert(&mut self, session: Arc<Session>) {
        let id = session.id.clone();
        self.entries.insert(id.clone(), session);
        self.touch(&id);
    }

    pub(super) fn remove(&mut self, id: &str) -> Option<Arc<Session>> {
        self.order.retain(|key| key != id);
        self.entries.remove(id)
    }
}
