//! Test-only performance counters.
//!
//! Every counter is bumped from a `#[cfg(test)]` block inside the production
//! function it measures, so a release build never touches these atomics. Tests
//! read them through [`snapshot`] to assert the *shape* of the work (how many
//! disk reads, renders, encoders) instead of wall-clock time, which is noisy.

use std::sync::atomic::{AtomicU64, Ordering};

static IMAGE_LOADS: AtomicU64 = AtomicU64::new(0);
static IMAGE_BYTES_READ: AtomicU64 = AtomicU64::new(0);
static MARKDOWN_RENDERS: AtomicU64 = AtomicU64::new(0);
static BOT_CONSTRUCTIONS: AtomicU64 = AtomicU64::new(0);
static BPE_ENCODES: AtomicU64 = AtomicU64::new(0);
static TOOL_PAYLOAD_BUILDS: AtomicU64 = AtomicU64::new(0);
static TOOL_CALL_PARSES: AtomicU64 = AtomicU64::new(0);
static API_MESSAGE_BUILDS: AtomicU64 = AtomicU64::new(0);
static HISTORY_CONTENT_COPIES: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub(crate) image_loads: u64,
    pub(crate) image_bytes_read: u64,
    pub(crate) markdown_renders: u64,
    pub(crate) bot_constructions: u64,
    pub(crate) bpe_encodes: u64,
    pub(crate) tool_payload_builds: u64,
    pub(crate) tool_call_parses: u64,
    pub(crate) api_message_builds: u64,
    pub(crate) history_content_copies: u64,
}

pub(crate) fn bump_image_load(bytes: u64) {
    IMAGE_LOADS.fetch_add(1, Ordering::Relaxed);
    IMAGE_BYTES_READ.fetch_add(bytes, Ordering::Relaxed);
}

pub(crate) fn bump_markdown_render() {
    MARKDOWN_RENDERS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn bump_bot_construction() {
    BOT_CONSTRUCTIONS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn bump_bpe_encode() {
    BPE_ENCODES.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn bump_tool_payload_build() {
    TOOL_PAYLOAD_BUILDS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn bump_tool_call_parse() {
    TOOL_CALL_PARSES.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn bump_api_message_build() {
    API_MESSAGE_BUILDS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn bump_history_content_copy() {
    HISTORY_CONTENT_COPIES.fetch_add(1, Ordering::Relaxed);
}

/// Serialize tests that read the shared counters: `cargo test` runs them in
/// parallel threads, and one test's `reset` would otherwise zero another's
/// measurement.
pub(crate) fn guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn reset() {
    IMAGE_LOADS.store(0, Ordering::Relaxed);
    IMAGE_BYTES_READ.store(0, Ordering::Relaxed);
    MARKDOWN_RENDERS.store(0, Ordering::Relaxed);
    BOT_CONSTRUCTIONS.store(0, Ordering::Relaxed);
    BPE_ENCODES.store(0, Ordering::Relaxed);
    TOOL_PAYLOAD_BUILDS.store(0, Ordering::Relaxed);
    TOOL_CALL_PARSES.store(0, Ordering::Relaxed);
    API_MESSAGE_BUILDS.store(0, Ordering::Relaxed);
    HISTORY_CONTENT_COPIES.store(0, Ordering::Relaxed);
}

pub(crate) fn snapshot() -> Snapshot {
    Snapshot {
        image_loads: IMAGE_LOADS.load(Ordering::Relaxed),
        image_bytes_read: IMAGE_BYTES_READ.load(Ordering::Relaxed),
        markdown_renders: MARKDOWN_RENDERS.load(Ordering::Relaxed),
        bot_constructions: BOT_CONSTRUCTIONS.load(Ordering::Relaxed),
        bpe_encodes: BPE_ENCODES.load(Ordering::Relaxed),
        tool_payload_builds: TOOL_PAYLOAD_BUILDS.load(Ordering::Relaxed),
        tool_call_parses: TOOL_CALL_PARSES.load(Ordering::Relaxed),
        api_message_builds: API_MESSAGE_BUILDS.load(Ordering::Relaxed),
        history_content_copies: HISTORY_CONTENT_COPIES.load(Ordering::Relaxed),
    }
}
