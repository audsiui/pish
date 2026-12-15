use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::channel::DeliveryTarget;
use crate::cron::schedule::{JobZone, Schedule, compute_next_run, parse_schedule};

use super::lifecycle::{canonical_origin, normalize_deliver, origin_from_deliver};

pub fn default_true() -> bool {
    true
}

pub(super) fn default_version() -> u32 {
    1
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Repeat {
    #[serde(default)]
    pub times: Option<u32>,
    #[serde(default)]
    pub completed: u32,
}

impl Repeat {
    pub fn exhausted(&self) -> bool {
        self.times.is_some_and(|times| self.completed >= times)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FailureStamp {
    pub at: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorState {
    pub last_output_hash: String,
    pub last_changed_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetryState {
    pub attempt: u32,
    pub at: String,
    pub expr: String,
    pub cause: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CronJob {
    pub id: String,
    pub name: String,
    pub prompt: String,
    #[serde(default)]
    pub skills: Vec<String>,
    /// Legacy single-skill field, kept in sync with `skills[0]`.
    #[serde(default)]
    pub skill: Option<String>,
    pub schedule: Schedule,
    /// Original unparseable schedule text, shown by `doctor`.
    #[serde(default)]
    pub legacy_schedule: Option<String>,
    #[serde(default)]
    pub schedule_display: String,
    #[serde(default)]
    pub repeat: Repeat,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub paused_at: Option<String>,
    #[serde(default)]
    pub paused_reason: Option<String>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub next_run_at: Option<String>,
    #[serde(default)]
    pub last_run_at: Option<String>,
    #[serde(default)]
    pub last_status: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_delivery_error: Option<String>,
    #[serde(default)]
    pub last_failure: Option<FailureStamp>,
    #[serde(default)]
    pub failure_streak: u32,
    #[serde(default)]
    pub origin_channel: String,
    #[serde(default)]
    pub deliver: String,
    #[serde(default)]
    pub failure_deliver: Option<String>,
    #[serde(default)]
    pub catch_up: Option<bool>,
    #[serde(default)]
    pub wrap_response: Option<bool>,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub grace_minutes: Option<u32>,
    #[serde(default)]
    pub workdir: Option<String>,
    #[serde(default)]
    pub enabled_toolsets: Option<Vec<String>>,
    #[serde(default)]
    pub script: Option<String>,
    #[serde(default)]
    pub no_agent: bool,
    #[serde(default)]
    pub interpreter: Option<String>,
    #[serde(default)]
    pub monitor_script: Option<String>,
    #[serde(default)]
    pub monitor_url: Option<String>,
    #[serde(default)]
    pub monitor_state: Option<MonitorState>,
    #[serde(default)]
    pub context_from: Vec<String>,
    #[serde(default)]
    pub continuity: bool,
    #[serde(default)]
    pub quota_hold_until: Option<String>,
    #[serde(default)]
    pub quota_hold_cron_expr: Option<String>,
    #[serde(default)]
    pub unreachable_retry: Option<RetryState>,
    #[serde(default)]
    pub last_output_path: Option<String>,
}

impl CronJob {
    fn parse_delivery_target(&self, field: &str, raw: &str) -> DeliveryTarget {
        match DeliveryTarget::parse(raw) {
            Ok(target) => target,
            Err(err) => {
                log::warn!(
                    "cron job {} 的 {field} 无效 ({raw:?}): {err:#}，按 local 处理",
                    self.id
                );
                DeliveryTarget::Local
            }
        }
    }

    pub fn delivery_target(&self) -> DeliveryTarget {
        if self.deliver.trim().is_empty() {
            return DeliveryTarget::Local;
        }
        self.parse_delivery_target("deliver", &self.deliver)
    }

    pub fn failure_target(&self) -> DeliveryTarget {
        match self
            .failure_deliver
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(raw) => self.parse_delivery_target("failure_deliver", raw),
            None => self.delivery_target(),
        }
    }

    pub fn wraps_response(&self, cfg: &crate::config::CronConfig) -> bool {
        self.wrap_response.unwrap_or(cfg.wrap_response)
    }

    /// Stored state, defaulted for records written before states existed.
    pub fn effective_state(&self) -> &str {
        if self.state.is_empty() {
            if self.enabled { "scheduled" } else { "paused" }
        } else {
            &self.state
        }
    }

    pub fn is_runnable(&self) -> bool {
        self.enabled && matches!(self.effective_state(), "scheduled")
    }

    pub fn is_paused(&self) -> bool {
        matches!(self.effective_state(), "paused") || !self.enabled
    }

    pub fn is_completed(&self) -> bool {
        matches!(self.effective_state(), "completed")
    }

    pub fn has_monitor(&self) -> bool {
        self.monitor_script.is_some() || self.monitor_url.is_some()
    }

    pub fn payload_is_empty(&self) -> bool {
        self.prompt.trim().is_empty()
            && self
                .script
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
            && self.skills.is_empty()
            && self
                .skill
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CronJobsFile {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub jobs: Vec<CronJob>,
}

impl Default for CronJobsFile {
    fn default() -> Self {
        Self {
            version: default_version(),
            jobs: Vec::new(),
        }
    }
}

/// A legacy record has a string schedule or no id.
pub(super) fn is_legacy_job(value: &Value) -> bool {
    value.get("schedule").is_some_and(Value::is_string) || value.get("id").is_none()
}

/// Fill in fields that older records may lack.
pub fn normalize_record(job: &mut CronJob, zone: JobZone) {
    if job.id.trim().is_empty() {
        job.id = new_id();
    }
    if job.schedule_display.trim().is_empty() {
        job.schedule_display = job.schedule.display().to_string();
    }
    if job.skills.is_empty()
        && let Some(skill) = job
            .skill
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        job.skills.push(skill.to_string());
    }
    if job.skill.is_none() {
        job.skill = job.skills.first().cloned();
    }
    let deliver = normalize_deliver(&job.deliver);
    job.deliver = if deliver.is_empty() {
        "local".to_string()
    } else {
        deliver
    };
    if let Some(failure) = job.failure_deliver.as_deref() {
        let normalized = normalize_deliver(failure);
        job.failure_deliver = (!normalized.is_empty()).then_some(normalized);
    }
    if job.origin_channel.trim().is_empty() {
        job.origin_channel = origin_from_deliver(&job.deliver).to_string();
    } else {
        job.origin_channel = canonical_origin(&job.origin_channel)
            .map(str::to_string)
            .unwrap_or_else(|| origin_from_deliver(&job.deliver).to_string());
    }
    if job.schedule.is_once() && job.repeat.times.is_none() {
        job.repeat.times = Some(1);
    }
    if job.state.is_empty() {
        job.state = if job.enabled {
            "scheduled".to_string()
        } else {
            "paused".to_string()
        };
    }
    if job.enabled
        && matches!(job.state.as_str(), "paused")
        && job.paused_at.is_none()
        && job.paused_reason.is_none()
    {
        // A record with no pause markers is not really paused.
        job.state = "scheduled".to_string();
    }
    if let Some(legacy) = job.legacy_schedule.clone()
        && let Ok(schedule) = parse_schedule(&legacy, zone)
    {
        job.schedule_display = schedule.display().to_string();
        job.schedule = schedule;
        job.legacy_schedule = None;
        job.state = "scheduled".to_string();
        job.enabled = true;
        job.last_error = None;
        job.next_run_at = compute_next_run(
            &job.schedule,
            job.last_run_at.as_deref(),
            job_zone(job, zone),
        )
        .ok()
        .flatten();
    }
    if job.next_run_at.is_none() && job.is_runnable() {
        match next_run_for_update(job, job_zone(job, zone)) {
            Ok(Some(next)) => job.next_run_at = Some(next),
            Ok(None) => {
                job.state = "completed".to_string();
                job.enabled = false;
            }
            Err(err) => {
                // A broken schedule must stay visible as an error instead of
                // silently turning into a completed job.
                job.state = "error".to_string();
                job.enabled = false;
                job.last_error = Some(format!("{err:#}"));
            }
        }
    }
}

/// Compute the next run when a job is edited or loaded.
///
/// A manual run records `last_run_at` but deliberately does not consume a
/// one-shot. Recompute a not-yet-exhausted one-shot from its scheduled time so
/// editing the job cannot silently cancel the original run.
pub(super) fn next_run_for_update(job: &CronJob, zone: JobZone) -> anyhow::Result<Option<String>> {
    let last_run_at = if job.schedule.is_once() && !job.repeat.exhausted() {
        None
    } else {
        job.last_run_at.as_deref()
    };
    compute_next_run(&job.schedule, last_run_at, zone)
}

/// The zone a job runs in: job timezone, else the configured default.
pub fn job_zone(job: &CronJob, default_zone: JobZone) -> JobZone {
    match job
        .timezone
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        Some(name) => name
            .parse::<chrono_tz::Tz>()
            .map(JobZone::Iana)
            .unwrap_or(default_zone),
        None => default_zone,
    }
}

pub fn new_id() -> String {
    let raw = uuid::Uuid::new_v4().simple().to_string();
    raw[..12].to_string()
}

/// Everything needed to create a job. Empty strings clear optional fields.
#[derive(Debug, Clone, Default)]
pub struct NewJob {
    pub name: Option<String>,
    pub schedule: String,
    pub prompt: Option<String>,
    pub skills: Vec<String>,
    pub origin_channel: Option<String>,
    pub deliver: Option<String>,
    pub failure_deliver: Option<String>,
    pub repeat: Option<i64>,
    pub catch_up: Option<bool>,
    pub wrap_response: Option<bool>,
    pub script: Option<String>,
    pub no_agent: bool,
    pub monitor: Option<String>,
    pub context_from: Vec<String>,
    pub continuity: bool,
    pub enabled_toolsets: Option<Vec<String>>,
    pub workdir: Option<String>,
    pub timezone: Option<String>,
    pub grace_minutes: Option<u32>,
    pub paused: bool,
    pub paused_reason: Option<String>,
    pub interpreter: Option<String>,
}

/// Patch applied by `update_job`. `Some("")` clears the corresponding field.
#[derive(Debug, Clone, Default)]
pub struct JobPatch {
    pub name: Option<String>,
    pub prompt: Option<String>,
    pub schedule: Option<String>,
    pub skills: Option<Vec<String>>,
    pub deliver: Option<String>,
    pub failure_deliver: Option<String>,
    pub repeat: Option<i64>,
    pub catch_up: Option<bool>,
    /// `Some(None)` resets to the config default.
    pub wrap_response: Option<Option<bool>>,
    pub script: Option<String>,
    pub no_agent: Option<bool>,
    pub monitor: Option<String>,
    pub context_from: Option<Vec<String>>,
    pub continuity: Option<bool>,
    pub enabled_toolsets: Option<Vec<String>>,
    pub clear_enabled_toolsets: bool,
    pub workdir: Option<String>,
    pub timezone: Option<String>,
    pub grace_minutes: Option<u32>,
    pub paused: Option<bool>,
    pub paused_reason: Option<String>,
    /// Override the next run instant (RFC3339 or `now`).
    pub run_at: Option<String>,
}
