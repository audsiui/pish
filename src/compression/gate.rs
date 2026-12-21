use super::compaction::emit_compaction;
use super::model::SUMMARY_MAX_TOKENS;
use super::model::SUMMARY_MIN_TOKENS;
use super::model::SUMMARY_RATIO_PERCENT;
use super::*;
use crate::compress;
use crate::daemon::AppState;
use crate::turn::TurnEvents;

pub(super) fn threshold_for(state: &AppState) -> usize {
    compress::compression_threshold(
        state.config.context_window,
        state.config.compression_threshold,
        state.config.max_output_tokens,
    )
}

/// The compaction trigger, exposed so the turn loop stops a pass loop exactly
/// where `maybe_compress` would start skipping.
pub(crate) fn threshold_tokens(state: &AppState) -> usize {
    threshold_for(state)
}

/// The prompt budget that can actually be sent: the context window minus the
/// output *this* request reserves. A request above this is rejected by the
/// provider, so the turn loop fails closed instead of spending a doomed call.
///
/// The reserve is a parameter because a truncation retry raises `max_tokens`
/// for the next round; that round reserves more output than the config names.
pub(crate) fn window_budget(state: &AppState, max_tokens: Option<u32>) -> usize {
    let reserved = u64::from(max_tokens.unwrap_or(0));
    usize::try_from(state.config.context_window.saturating_sub(reserved)).unwrap_or(usize::MAX)
}

pub(crate) fn warrants_another_pass(before: usize, after: usize, threshold: usize) -> bool {
    after > threshold && before > 0 && (after as u128) * 100 < (before as u128) * 95
}

/// A pass ran but could not shrink the prompt meaningfully. Frontends show this
/// once per turn instead of replaying a warning every round.
pub(crate) fn emit_blocked(
    events: &TurnEvents,
    turn_id: Option<&str>,
    phase: CompactionPhase,
    tokens: usize,
    reason: &str,
) {
    // A blocked pass changed nothing: the prompt is still `tokens` long.
    emit_compaction(
        events,
        turn_id,
        phase,
        "blocked",
        tokens as u64,
        tokens as u64,
        0,
        0,
        Some(reason),
    );
}

/// Bump when the context-validation fields below change meaning. Anchors
/// written before the revision field existed deserialize as 0 and are ignored.
pub(crate) const ANCHOR_REVISION: u8 = 1;

/// Stable-in-process fingerprint of the request system prompt (including the
/// Telegram platform note). A changed prompt invalidates the anchor.
pub(crate) fn system_prompt_hash(prompt: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    prompt.hash(&mut hasher);
    hasher.finish()
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct UsageAnchor {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub base_len: usize,
    pub base_last_id: String,
    pub base_last_seq: i64,
    #[serde(default)]
    pub revision: u8,
    #[serde(default)]
    pub system_prompt_hash: u64,
    #[serde(default)]
    pub tool_tokens: u64,
    #[serde(default)]
    pub hint_tokens: u64,
}

/// Where the request being sent sits in the history, so the response's usage can
/// be turned into an anchor.
#[derive(Debug, Clone)]
pub(crate) struct RequestAnchor {
    pub base_len: usize,
    pub base_last_id: String,
    pub base_last_seq: i64,
    pub system_prompt_hash: u64,
    pub tool_tokens: u64,
    pub hint_tokens: u64,
}

impl UsageAnchor {
    fn matches<M: crate::store::MessageRef>(&self, history: &[M]) -> bool {
        if self.revision != ANCHOR_REVISION || self.base_len == 0 || history.len() < self.base_len {
            return false;
        }
        let last = history[self.base_len - 1].message();
        last.id == self.base_last_id && last.seq == self.base_last_seq
    }

    fn matches_context(&self, system_prompt: &str, tool_tokens: usize) -> bool {
        self.system_prompt_hash == system_prompt_hash(system_prompt)
            && self.tool_tokens == tool_tokens as u64
    }
}

/// Where the displayed context occupancy came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContextUsageSource {
    /// Provider-reported prompt and completion counts for the last request;
    /// no rows were appended since.
    Provider,
    /// Provider-reported baseline plus a rough estimate for rows appended
    /// since the anchored request.
    ProviderDelta,
    /// Rough local estimate only (no usable provider anchor yet).
    Estimated,
}

fn anchored_tokens<M: crate::store::MessageRef>(
    anchor: &UsageAnchor,
    history: &[M],
) -> (usize, bool) {
    let mut tokens = anchor
        .prompt_tokens
        .saturating_sub(anchor.hint_tokens)
        .saturating_add(anchor.completion_tokens) as usize;
    let mut appended = &history[anchor.base_len..];
    // The response that produced the anchor is itself the first appended row
    // on the next request; its output is already in `completion_tokens`.
    if appended
        .first()
        .is_some_and(|row| row.message().role == "assistant")
    {
        appended = &appended[1..];
    }
    let has_appended = !appended.is_empty();
    tokens = appended.iter().fold(tokens, |total, row| {
        total.saturating_add(compress::message_tokens(row.message()))
    });
    (tokens, has_appended)
}

/// Prompt size for the request about to be sent.
///
/// With a valid anchor this is the provider's own count plus the rows appended
/// since — no full-history walk, no encoder. A broken anchor falls back to a
/// full rough sum, which is still O(messages) but allocation free.
pub(crate) fn budget_tokens<M: crate::store::MessageRef>(
    anchor: Option<&UsageAnchor>,
    history: &[M],
    system_prompt: &str,
    tool_tokens: usize,
) -> usize {
    if let Some(anchor) = anchor.filter(|anchor| {
        anchor.matches(history) && anchor.matches_context(system_prompt, tool_tokens)
    }) {
        return anchored_tokens(anchor, history).0;
    }
    compress::estimate_request_tokens(system_prompt, history, tool_tokens)
}

/// Context occupancy plus its provenance, using the same budget the turn loop
/// checks before a request so the UI meter and compaction trigger agree.
pub(crate) fn context_usage<M: crate::store::MessageRef>(
    anchor: Option<&UsageAnchor>,
    history: &[M],
    system_prompt: &str,
    tool_tokens: usize,
) -> (usize, ContextUsageSource) {
    if let Some(anchor) = anchor.filter(|anchor| {
        anchor.matches(history) && anchor.matches_context(system_prompt, tool_tokens)
    }) {
        let (tokens, has_appended) = anchored_tokens(anchor, history);
        return (
            tokens,
            if has_appended {
                ContextUsageSource::ProviderDelta
            } else {
                ContextUsageSource::Provider
            },
        );
    }
    (
        compress::estimate_request_tokens(system_prompt, history, tool_tokens),
        ContextUsageSource::Estimated,
    )
}

/// What the cheap gates decide before any provider work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompactionGate {
    /// Run the summary; `probe` marks the single try allowed after two
    /// ineffective summaries installed a cooldown that has since expired.
    Go { probe: bool },
    /// Do not run, for the stated reason.
    Skip(&'static str),
}

/// The gate order, as one pure function: force first (an explicit user request
/// must never silently do nothing), then cooldown, attempt limit, and finally
/// the token threshold.
pub(crate) fn compaction_gate(
    force: bool,
    cooldown_active: bool,
    ineffective: u32,
    attempt: u32,
    max_attempts: u32,
    tokens: usize,
    threshold: usize,
) -> CompactionGate {
    if force {
        return CompactionGate::Go { probe: false };
    }
    if cooldown_active {
        return CompactionGate::Skip("cooldown");
    }
    if attempt >= max_attempts {
        return CompactionGate::Skip("limit");
    }
    if tokens <= threshold {
        return CompactionGate::Skip("below_threshold");
    }
    CompactionGate::Go {
        probe: ineffective >= 2,
    }
}

/// Summary output budget: scale with the compacted content, clamped so a
/// structured checkpoint never eats the window it is supposed to protect.
pub(super) fn summary_budget(transcript: &str) -> usize {
    (compress::estimate_tokens_rough(transcript) * SUMMARY_RATIO_PERCENT / 100)
        .clamp(SUMMARY_MIN_TOKENS, SUMMARY_MAX_TOKENS)
}

/// A refusal is not a summary. Only a heading-free refusal prefix counts, so a
/// real checkpoint that mentions a refusal in a recorded turn still passes.
pub(super) fn is_summary_refusal(text: &str) -> bool {
    if text
        .lines()
        .any(|line| line.trim_start().starts_with("## "))
    {
        return false;
    }
    let lower = text.trim_start().to_lowercase();
    [
        "i can't",
        "i cannot",
        "i'm unable",
        "i am unable",
        "i won't",
        "i will not",
        "sorry, i can't",
        "sorry, i cannot",
        "unable to summarize",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
}
