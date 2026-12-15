//! Test-only performance counters.
//!
//! Every counter is bumped from a `#[cfg(test)]` block inside the production
//! function it measures, so a release build never touches them. Tests read them
//! through [`snapshot`] to assert the *shape* of the work (how many disk reads,
//! renders, encoders) instead of wall-clock time, which is noisy.
//!
//! The counters are thread-local: `cargo test` runs unrelated tests in
//! parallel, and their calls must not leak into a perf measurement.

use std::cell::Cell;

thread_local! {
    static IMAGE_LOADS: Cell<u64> = const { Cell::new(0) };
    static IMAGE_BYTES_READ: Cell<u64> = const { Cell::new(0) };
    static MARKDOWN_RENDERS: Cell<u64> = const { Cell::new(0) };
    static BOT_CONSTRUCTIONS: Cell<u64> = const { Cell::new(0) };
    static BPE_ENCODES: Cell<u64> = const { Cell::new(0) };
    static TOOL_PAYLOAD_BUILDS: Cell<u64> = const { Cell::new(0) };
    static TOOL_CALL_PARSES: Cell<u64> = const { Cell::new(0) };
    static API_MESSAGE_BUILDS: Cell<u64> = const { Cell::new(0) };
    static HISTORY_CONTENT_COPIES: Cell<u64> = const { Cell::new(0) };
}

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
    IMAGE_LOADS.with(|cell| cell.set(cell.get().saturating_add(1)));
    IMAGE_BYTES_READ.with(|cell| cell.set(cell.get().saturating_add(bytes)));
}

pub(crate) fn bump_markdown_render() {
    MARKDOWN_RENDERS.with(|cell| cell.set(cell.get().saturating_add(1)));
}

pub(crate) fn bump_bot_construction() {
    BOT_CONSTRUCTIONS.with(|cell| cell.set(cell.get().saturating_add(1)));
}

pub(crate) fn bump_bpe_encode() {
    BPE_ENCODES.with(|cell| cell.set(cell.get().saturating_add(1)));
}

pub(crate) fn bump_tool_payload_build() {
    TOOL_PAYLOAD_BUILDS.with(|cell| cell.set(cell.get().saturating_add(1)));
}

pub(crate) fn bump_tool_call_parse() {
    TOOL_CALL_PARSES.with(|cell| cell.set(cell.get().saturating_add(1)));
}

pub(crate) fn bump_api_message_build() {
    API_MESSAGE_BUILDS.with(|cell| cell.set(cell.get().saturating_add(1)));
}

pub(crate) fn bump_history_content_copy() {
    HISTORY_CONTENT_COPIES.with(|cell| cell.set(cell.get().saturating_add(1)));
}

/// Serialize the perf tests themselves; a measurement must not overlap another
/// perf fixture, even though the counters are now per-thread.
pub(crate) fn guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn reset() {
    IMAGE_LOADS.with(|cell| cell.set(0));
    IMAGE_BYTES_READ.with(|cell| cell.set(0));
    MARKDOWN_RENDERS.with(|cell| cell.set(0));
    BOT_CONSTRUCTIONS.with(|cell| cell.set(0));
    BPE_ENCODES.with(|cell| cell.set(0));
    TOOL_PAYLOAD_BUILDS.with(|cell| cell.set(0));
    TOOL_CALL_PARSES.with(|cell| cell.set(0));
    API_MESSAGE_BUILDS.with(|cell| cell.set(0));
    HISTORY_CONTENT_COPIES.with(|cell| cell.set(0));
}

pub(crate) fn snapshot() -> Snapshot {
    Snapshot {
        image_loads: IMAGE_LOADS.with(|cell| cell.get()),
        image_bytes_read: IMAGE_BYTES_READ.with(|cell| cell.get()),
        markdown_renders: MARKDOWN_RENDERS.with(|cell| cell.get()),
        bot_constructions: BOT_CONSTRUCTIONS.with(|cell| cell.get()),
        bpe_encodes: BPE_ENCODES.with(|cell| cell.get()),
        tool_payload_builds: TOOL_PAYLOAD_BUILDS.with(|cell| cell.get()),
        tool_call_parses: TOOL_CALL_PARSES.with(|cell| cell.get()),
        api_message_builds: API_MESSAGE_BUILDS.with(|cell| cell.get()),
        history_content_copies: HISTORY_CONTENT_COPIES.with(|cell| cell.get()),
    }
}
