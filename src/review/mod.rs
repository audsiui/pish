//! Background self-review: after a completed turn, a bounded read/write pass over
//! the skill library and memory. Ported from
//! `hermes-agent/agent/background_review.py`, minus the curator/journey/approval
//! machinery.

mod prompts;
mod run;
mod spawn;
mod summary;

#[cfg(test)]
mod tests;

pub(crate) use spawn::{CANCEL_TIMEOUT, maybe_spawn};
