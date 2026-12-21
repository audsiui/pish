mod compaction;
mod compress;
mod gate;
mod model;
mod prune;

#[cfg(test)]
mod properties;
#[cfg(test)]
mod tests;

pub(crate) use compaction::{apply_usage_verdict, start_compaction};
pub(crate) use compress::maybe_compress;
pub(crate) use gate::{
    ANCHOR_REVISION, ContextUsageSource, RequestAnchor, UsageAnchor, budget_tokens,
    compaction_gate, context_usage, emit_blocked, system_prompt_hash, threshold_tokens,
    warrants_another_pass, window_budget,
};
pub(crate) use model::{CompactionPhase, CompressionOutcome, CompressionRequest, PruneOutcome};
pub(crate) use prune::maybe_prune;
