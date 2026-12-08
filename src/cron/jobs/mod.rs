//! Job records, JSON storage, and lifecycle operations.

mod lifecycle;
mod record;
mod run_state;
mod store;
mod validate;
mod view;

#[cfg(test)]
mod tests;

pub use lifecycle::{create_job, normalize_deliver, pause_job, remove_job, resume_job, update_job};
pub use record::{
    CronJob, CronJobsFile, JobPatch, MonitorState, NewJob, Repeat, RetryState, job_zone, new_id,
    normalize_record,
};
pub use run_state::{
    RunStamp, advance_next_runs, claim_dispatch, mark_job_run, record_dispatch_error,
    set_last_output, set_monitor_state, set_quota_hold, set_retry_state,
};
pub use store::Jobs;
pub use validate::resolve_script_path;
pub(crate) use validate::validate_job;
pub use view::{parse_slash_add, public_job, summary};

pub(crate) use store::try_lock_file;
