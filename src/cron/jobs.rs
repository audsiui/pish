//! Job records, JSON storage, and lifecycle operations.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

use crate::cron::schedule::{JobZone, Schedule, compute_next_run, parse_instant, parse_schedule};
use crate::paths::{PishPaths, write_private};
use crate::tools::toolsets;

pub fn default_true() -> bool {
    true
}

fn default_version() -> u32 {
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

    pub fn label(&self) -> String {
        match self.times {
            Some(times) => format!("{}/{times}", self.completed.min(times)),
            None => "forever".to_string(),
        }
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
    pub fn deliver_target(&self) -> &str {
        if self.deliver.is_empty() {
            "local"
        } else {
            &self.deliver
        }
    }

    pub fn failure_target(&self) -> &str {
        self.failure_deliver
            .as_deref()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| self.deliver_target())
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

pub struct Jobs {
    jobs_path: PathBuf,
    lock_path: PathBuf,
    scripts_dir: PathBuf,
    default_zone: JobZone,
}

impl Jobs {
    pub fn new(paths: &PishPaths, default_zone: JobZone) -> Self {
        Self {
            jobs_path: paths.home.join("cron").join("jobs.json"),
            lock_path: paths.home.join("cron").join(".jobs.lock"),
            scripts_dir: paths.home.join("scripts"),
            default_zone,
        }
    }

    pub fn default_zone(&self) -> JobZone {
        self.default_zone
    }

    pub fn scripts_dir(&self) -> &Path {
        &self.scripts_dir
    }

    /// Load jobs, migrating a legacy file once if needed.
    pub fn load(&self) -> Result<CronJobsFile> {
        let _lock = lock_file(&self.lock_path)?;
        self.load_unlocked()
    }

    /// Load, mutate, and save under the file lock.
    pub fn update<R>(&self, action: impl FnOnce(&mut Vec<CronJob>) -> Result<R>) -> Result<R> {
        let _lock = lock_file(&self.lock_path)?;
        let mut file = self.load_unlocked()?;
        let result = action(&mut file.jobs)?;
        self.save_unlocked(&file)?;
        Ok(result)
    }

    pub fn all(&self) -> Result<Vec<CronJob>> {
        Ok(self.load()?.jobs)
    }

    pub fn get(&self, id: &str) -> Result<Option<CronJob>> {
        let file = self.load()?;
        Ok(file.jobs.into_iter().find(|job| job.id == id))
    }

    /// Resolve by exact id, then by unique name.
    pub fn resolve(&self, id_or_name: &str) -> Result<CronJob> {
        let needle = id_or_name.trim();
        if needle.is_empty() {
            bail!("job id 不能为空");
        }
        let file = self.load()?;
        if let Some(job) = file.jobs.iter().find(|job| job.id == needle) {
            return Ok(job.clone());
        }
        let matches: Vec<&CronJob> = file.jobs.iter().filter(|job| job.name == needle).collect();
        match matches.len() {
            0 => bail!("未找到 cron 任务: {needle}"),
            1 => Ok(matches[0].clone()),
            _ => bail!(
                "存在多个名为 {needle} 的任务，请改用 job id: {}",
                matches
                    .iter()
                    .map(|job| job.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    fn load_unlocked(&self) -> Result<CronJobsFile> {
        let text = match fs::read_to_string(&self.jobs_path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(CronJobsFile::default());
            }
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("读取 cron 文件失败: {}", self.jobs_path.display()));
            }
        };
        if text.trim().is_empty() {
            return Ok(CronJobsFile::default());
        }
        let value: Value = serde_json::from_str(&text)
            .with_context(|| format!("解析 cron 文件失败: {}", self.jobs_path.display()))?;
        let legacy = value
            .get("jobs")
            .and_then(Value::as_array)
            .map(|jobs| jobs.iter().any(is_legacy_job))
            .unwrap_or(false);
        if legacy {
            let migrated = crate::cron::legacy::migrate_file(&value, self.default_zone)?;
            self.save_unlocked(&migrated)?;
            log::info!(
                "已迁移 {} 个旧格式 cron 任务（{}）",
                migrated.jobs.len(),
                self.jobs_path.display()
            );
            return Ok(migrated);
        }
        let mut file: CronJobsFile = serde_json::from_value(value)
            .with_context(|| format!("解析 cron 文件失败: {}", self.jobs_path.display()))?;
        if file.version == 0 {
            file.version = default_version();
        }
        for job in &mut file.jobs {
            normalize_record(job, self.default_zone);
        }
        Ok(file)
    }

    fn save_unlocked(&self, file: &CronJobsFile) -> Result<()> {
        let bytes = serde_json::to_string_pretty(file)?;
        write_private(&self.jobs_path, bytes.as_bytes())
            .with_context(|| format!("写入 cron 文件失败: {}", self.jobs_path.display()))
    }
}

/// A legacy record has a string schedule or no id.
fn is_legacy_job(value: &Value) -> bool {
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
        job.next_run_at = compute_next_run(
            &job.schedule,
            job.last_run_at.as_deref(),
            job_zone(job, zone),
        )
        .ok()
        .flatten();
    }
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

pub fn default_deliver(telegram_enabled: bool) -> String {
    if telegram_enabled {
        "telegram".to_string()
    } else {
        "local".to_string()
    }
}

/// Accept `telegram:<id>` from old clients, normalize to the single channel name.
pub fn normalize_deliver(value: &str) -> String {
    let value = value.trim();
    if value.is_empty() {
        return String::new();
    }
    if value.starts_with("telegram:") || value.eq_ignore_ascii_case("telegram") {
        return "telegram".to_string();
    }
    if value.eq_ignore_ascii_case("local") {
        return "local".to_string();
    }
    value.to_string()
}

pub fn create_job(jobs: &Jobs, telegram_enabled: bool, new: NewJob) -> Result<CronJob> {
    let zone = match new
        .timezone
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        Some(name) => name
            .parse::<chrono_tz::Tz>()
            .map(JobZone::Iana)
            .map_err(|_| anyhow::anyhow!("未知时区 {name}（需要 IANA 名称）"))?,
        None => jobs.default_zone(),
    };
    let schedule = parse_schedule(&new.schedule, zone)?;
    let next_run_at = compute_next_run(&schedule, None, zone)?;
    if schedule.is_once() && next_run_at.is_none() {
        bail!("一次性时间已经过去");
    }
    let now = chrono::Utc::now();
    let created_at = now.to_rfc3339();
    let prompt = new.prompt.unwrap_or_default();
    let script = clean_option(new.script);
    let (monitor_script, monitor_url) = split_monitor(new.monitor.as_deref());
    let id = new_id();
    let name = new
        .name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| default_name(&prompt, new.skills.first(), script.as_deref(), &id));
    let mut skills = new.skills.clone();
    skills.retain(|skill| !skill.trim().is_empty());
    let repeat_times = if schedule.is_once() {
        match new.repeat {
            Some(times) if times > 0 => Some(times as u32),
            Some(_) => Some(1),
            None => Some(1),
        }
    } else {
        match new.repeat {
            Some(times) if times > 0 => Some(times as u32),
            _ => None,
        }
    };
    let deliver = match new.deliver.as_deref() {
        Some(value) if !value.trim().is_empty() => normalize_deliver(value),
        _ => default_deliver(telegram_enabled),
    };
    let failure_deliver = new
        .failure_deliver
        .as_deref()
        .map(normalize_deliver)
        .filter(|value| !value.is_empty());
    let enabled_toolsets = match new.enabled_toolsets {
        Some(names) => Some(toolsets::resolve(&names).map_err(anyhow::Error::msg)?),
        None => None,
    };

    let job = CronJob {
        id: id.clone(),
        name,
        prompt,
        skill: skills.first().cloned(),
        skills,
        schedule: schedule.clone(),
        legacy_schedule: None,
        schedule_display: schedule.display().to_string(),
        repeat: Repeat {
            times: repeat_times,
            completed: 0,
        },
        enabled: !new.paused,
        state: if new.paused { "paused" } else { "scheduled" }.to_string(),
        paused_at: new.paused.then(|| created_at.clone()),
        paused_reason: new
            .paused
            .then_some(new.paused_reason.clone().unwrap_or_default()),
        created_at,
        next_run_at,
        last_run_at: None,
        last_status: None,
        last_error: None,
        last_delivery_error: None,
        last_failure: None,
        failure_streak: 0,
        deliver,
        failure_deliver,
        catch_up: new.catch_up,
        wrap_response: new.wrap_response,
        timezone: clean_option(new.timezone),
        grace_minutes: new.grace_minutes.filter(|minutes| *minutes <= 1440),
        workdir: clean_option(new.workdir),
        enabled_toolsets,
        script,
        no_agent: new.no_agent,
        interpreter: clean_option(new.interpreter),
        monitor_script,
        monitor_url,
        monitor_state: None,
        context_from: new.context_from.clone(),
        continuity: new.continuity,
        quota_hold_until: None,
        quota_hold_cron_expr: None,
        unreachable_retry: None,
        last_output_path: None,
    };
    if job.grace_minutes.is_none() && new.grace_minutes.is_some() {
        bail!("grace_minutes 不能超过 1440");
    }

    jobs.update(|all| {
        validate_job(&job, all, telegram_enabled, jobs.scripts_dir())?;
        if all.iter().any(|other| other.id == job.id) {
            bail!("cron job id 冲突: {}", job.id);
        }
        all.push(job.clone());
        Ok(())
    })?;
    Ok(job)
}

pub fn update_job(
    jobs: &Jobs,
    telegram_enabled: bool,
    id_or_name: &str,
    patch: JobPatch,
) -> Result<CronJob> {
    let target = jobs.resolve(id_or_name)?.id;
    jobs.update(|all| {
        let index = all
            .iter()
            .position(|job| job.id == target)
            .with_context(|| format!("未找到 cron 任务: {id_or_name}"))?;
        let mut job = all[index].clone();
        let old_kind = job.schedule.kind();

        if let Some(timezone) = patch.timezone.as_deref() {
            job.timezone = clean_option(Some(timezone.to_string()));
        }
        if let Some(name) = patch
            .name
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            job.name = name.to_string();
        }
        if let Some(prompt) = patch.prompt.clone() {
            job.prompt = prompt;
        }
        if let Some(schedule) = patch
            .schedule
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            let zone = job_zone(&job, jobs.default_zone());
            job.schedule = parse_schedule(schedule, zone)?;
            job.schedule_display = job.schedule.display().to_string();
            job.legacy_schedule = None;
        }
        if let Some(skills) = patch.skills.clone() {
            let mut skills = skills;
            skills.retain(|skill| !skill.trim().is_empty());
            job.skill = skills.first().cloned();
            job.skills = skills;
        }
        if let Some(deliver) = patch.deliver.as_deref() {
            job.deliver = if deliver.trim().is_empty() {
                default_deliver(telegram_enabled)
            } else {
                normalize_deliver(deliver)
            };
        }
        if let Some(failure) = patch.failure_deliver.as_deref() {
            job.failure_deliver = clean_option(Some(normalize_deliver(failure)));
        }
        if let Some(repeat) = patch.repeat {
            job.repeat.times = if repeat > 0 {
                Some(repeat as u32)
            } else {
                None
            };
        }
        if let Some(catch_up) = patch.catch_up {
            job.catch_up = Some(catch_up);
        }
        if let Some(wrap) = patch.wrap_response {
            job.wrap_response = wrap;
        }
        if let Some(script) = patch.script.as_deref() {
            job.script = clean_option(Some(script.to_string()));
        }
        if let Some(no_agent) = patch.no_agent {
            job.no_agent = no_agent;
        }
        if let Some(monitor) = patch.monitor.as_deref() {
            let (script, url) = split_monitor(Some(monitor));
            job.monitor_script = script;
            job.monitor_url = url;
            if job.monitor_script.is_none() && job.monitor_url.is_none() {
                job.monitor_state = None;
            }
        }
        if let Some(context_from) = patch.context_from.clone() {
            job.context_from = context_from;
        }
        if let Some(continuity) = patch.continuity {
            job.continuity = continuity;
        }
        if patch.clear_enabled_toolsets {
            job.enabled_toolsets = None;
        } else if let Some(names) = patch.enabled_toolsets.clone() {
            job.enabled_toolsets = Some(toolsets::resolve(&names).map_err(anyhow::Error::msg)?);
        }
        if let Some(workdir) = patch.workdir.as_deref() {
            job.workdir = clean_option(Some(workdir.to_string()));
        }
        if let Some(minutes) = patch.grace_minutes {
            if minutes > 1440 {
                bail!("grace_minutes 不能超过 1440");
            }
            job.grace_minutes = Some(minutes);
        }
        if let Some(reason) = patch.paused_reason.as_deref() {
            job.paused_reason = clean_option(Some(reason.to_string()));
        }
        if let Some(paused) = patch.paused {
            if paused {
                pause_record(&mut job, patch.paused_reason.clone());
            } else {
                resume_record(&mut job, jobs.default_zone())?;
            }
        }

        // Hermes: switching schedule kind adjusts a one-shot repeat counter.
        let new_kind = job.schedule.kind();
        if old_kind != new_kind {
            if new_kind == "once" {
                job.repeat.times = Some(1);
                job.repeat.completed = 0;
            } else if old_kind == "once" && job.repeat.times == Some(1) {
                job.repeat.times = None;
            }
        }

        let zone = job_zone(&job, jobs.default_zone());
        if let Some(run_at) = patch.run_at.as_deref() {
            let instant = if run_at.trim().eq_ignore_ascii_case("now") {
                chrono::Utc::now()
            } else {
                parse_instant(Some(run_at)).with_context(|| format!("无法解析时间: {run_at}"))?
            };
            job.next_run_at = Some(zone.render(instant));
            job.state = "scheduled".to_string();
            job.enabled = true;
            job.paused_at = None;
            job.paused_reason = None;
        } else if job.is_runnable() {
            job.next_run_at = compute_next_run(&job.schedule, job.last_run_at.as_deref(), zone)?;
        }

        validate_job(&job, all, telegram_enabled, jobs.scripts_dir())?;
        normalize_record(&mut job, jobs.default_zone());
        all[index] = job.clone();
        Ok(job)
    })
}

pub fn pause_job(jobs: &Jobs, id_or_name: &str, reason: Option<String>) -> Result<CronJob> {
    let target = jobs.resolve(id_or_name)?.id;
    jobs.update(|all| {
        let job = all
            .iter_mut()
            .find(|job| job.id == target)
            .with_context(|| format!("未找到 cron 任务: {id_or_name}"))?;
        pause_record(job, reason);
        Ok(job.clone())
    })
}

pub fn resume_job(jobs: &Jobs, id_or_name: &str) -> Result<CronJob> {
    let target = jobs.resolve(id_or_name)?.id;
    jobs.update(|all| {
        let index = all
            .iter()
            .position(|job| job.id == target)
            .with_context(|| format!("未找到 cron 任务: {id_or_name}"))?;
        let zone = jobs.default_zone();
        let mut job = all[index].clone();
        resume_record(&mut job, zone)?;
        all[index] = job.clone();
        Ok(job)
    })
}

fn pause_record(job: &mut CronJob, reason: Option<String>) {
    job.enabled = false;
    job.state = "paused".to_string();
    job.paused_at = Some(chrono::Utc::now().to_rfc3339());
    job.paused_reason = reason.filter(|value| !value.trim().is_empty());
}

fn resume_record(job: &mut CronJob, default_zone: JobZone) -> Result<()> {
    job.enabled = true;
    job.state = "scheduled".to_string();
    job.paused_at = None;
    job.paused_reason = None;
    job.last_error = None;
    let zone = job_zone(job, default_zone);
    if let Some(legacy) = job.legacy_schedule.clone() {
        job.schedule = parse_schedule(&legacy, zone)
            .with_context(|| format!("无法解析计划 {legacy}；请先修改 schedule"))?;
        job.schedule_display = job.schedule.display().to_string();
        job.legacy_schedule = None;
    }
    job.next_run_at = compute_next_run(&job.schedule, job.last_run_at.as_deref(), zone)?;
    if job.next_run_at.is_none() {
        if job.schedule.is_once() {
            job.enabled = false;
            job.state = "completed".to_string();
        } else {
            bail!("无法计算下一次运行时间");
        }
    }
    Ok(())
}

/// Remove a job and return the removed record.
pub fn remove_job(jobs: &Jobs, id_or_name: &str) -> Result<CronJob> {
    let target = jobs.resolve(id_or_name)?.id;
    jobs.update(|all| {
        let index = all
            .iter()
            .position(|job| job.id == target)
            .with_context(|| format!("未找到 cron 任务: {id_or_name}"))?;
        Ok(all.remove(index))
    })
}

/// Result of a finished run, as recorded on the job.
#[derive(Debug, Clone, Copy)]
pub struct RunStamp<'a> {
    pub success: bool,
    pub manual: bool,
    pub ladder_rung: bool,
    /// The run was cancelled: not a failure, so no streak or incident change.
    pub cancelled: bool,
    pub error: Option<&'a str>,
    pub delivery_error: Option<&'a str>,
}

/// Record a run outcome and recompute the next run.
pub fn mark_job_run(jobs: &Jobs, id: &str, stamp: RunStamp<'_>) -> Result<CronJob> {
    let now = chrono::Utc::now();
    let now_text = now.to_rfc3339();
    jobs.update(|all| {
        let job = all
            .iter_mut()
            .find(|job| job.id == id)
            .with_context(|| format!("未找到 cron 任务: {id}"))?;
        job.last_run_at = Some(now_text.clone());
        job.last_delivery_error = stamp.delivery_error.map(ToString::to_string);
        if stamp.cancelled {
            job.last_status = Some("cancelled".to_string());
            job.last_error = None;
        } else {
            match (stamp.success, stamp.delivery_error) {
                // The run produced output but the channel rejected it: the job itself
                // is healthy, so the failure streak is untouched.
                (true, Some(_)) => {
                    job.last_status = Some("delivery_failed".to_string());
                }
                (true, None) => {
                    job.last_status = Some("ok".to_string());
                    job.last_error = None;
                    job.failure_streak = 0;
                }
                // A failed run stays a run failure even if its notice also failed.
                (false, _) => {
                    job.last_status = Some("error".to_string());
                    job.last_error = stamp.error.map(ToString::to_string);
                    job.failure_streak = job.failure_streak.saturating_add(1);
                    job.last_failure = Some(FailureStamp {
                        at: now_text.clone(),
                        detail: stamp.error.unwrap_or("unknown error").to_string(),
                    });
                }
            }
        }
        if stamp.success {
            job.unreachable_retry = None;
            job.quota_hold_until = None;
            job.quota_hold_cron_expr = None;
        }
        if !stamp.manual && !stamp.ladder_rung {
            job.repeat.completed = job.repeat.completed.saturating_add(1);
        }

        if !stamp.manual {
            let zone = job_zone(job, jobs.default_zone());
            job.next_run_at =
                compute_next_run(&job.schedule, job.last_run_at.as_deref(), zone).unwrap_or(None);
            if job.repeat.exhausted() || job.next_run_at.is_none() {
                job.enabled = false;
                job.state = "completed".to_string();
                job.next_run_at = None;
            }
        }
        Ok(job.clone())
    })
}

/// Advance the next run before dispatch; skips jobs edited since the scan.
pub fn advance_next_runs(
    jobs: &Jobs,
    expected: &[(String, String, String)],
) -> Result<Vec<String>> {
    let now_text = chrono::Utc::now().to_rfc3339();
    jobs.update(|all| {
        let mut skipped = Vec::new();
        for (id, next_run_at, fingerprint) in expected {
            let Some(job) = all.iter_mut().find(|job| job.id == *id) else {
                continue;
            };
            let unchanged = job.next_run_at.as_deref() == Some(next_run_at.as_str())
                && job.schedule.fingerprint() == *fingerprint;
            if !unchanged {
                skipped.push(id.clone());
                continue;
            }
            let zone = job_zone(job, jobs.default_zone());
            job.next_run_at =
                compute_next_run(&job.schedule, Some(&now_text), zone).unwrap_or(None);
        }
        Ok(skipped)
    })
}

/// Claim a one-shot dispatch slot. Returns false when the repeat limit is spent.
pub fn claim_dispatch(jobs: &Jobs, id: &str) -> Result<bool> {
    jobs.update(|all| {
        let Some(job) = all.iter_mut().find(|job| job.id == id) else {
            bail!("未找到 cron 任务: {id}");
        };
        if !job.schedule.is_once() {
            return Ok(true);
        }
        let Some(times) = job.repeat.times else {
            return Ok(true);
        };
        if job.repeat.completed >= times {
            job.enabled = false;
            job.state = "completed".to_string();
            job.next_run_at = None;
            return Ok(false);
        }
        job.repeat.completed = job.repeat.completed.saturating_add(1);
        Ok(true)
    })
}

/// Persist the monitor baseline (hash + snapshot) before an agent run.
/// Record a dispatch-time failure without touching the run counters.
pub fn record_dispatch_error(jobs: &Jobs, id: &str, error: &str) -> Result<()> {
    jobs.update(|all| {
        if let Some(job) = all.iter_mut().find(|job| job.id == id) {
            job.last_error = Some(error.to_string());
        }
        Ok(())
    })
}

pub fn set_monitor_state(jobs: &Jobs, id: &str, state: MonitorState) -> Result<()> {
    jobs.update(|all| {
        if let Some(job) = all.iter_mut().find(|job| job.id == id) {
            job.monitor_state = Some(state);
        }
        Ok(())
    })
}

pub fn set_last_output(jobs: &Jobs, id: &str, path: &Path) -> Result<()> {
    jobs.update(|all| {
        if let Some(job) = all.iter_mut().find(|job| job.id == id) {
            job.last_output_path = Some(path.display().to_string());
        }
        Ok(())
    })
}

pub fn set_retry_state(
    jobs: &Jobs,
    id: &str,
    retry: Option<RetryState>,
    next_run_at: Option<String>,
) -> Result<()> {
    jobs.update(|all| {
        if let Some(job) = all.iter_mut().find(|job| job.id == id) {
            job.unreachable_retry = retry;
            if let Some(next) = next_run_at {
                job.next_run_at = Some(next);
            }
        }
        Ok(())
    })
}

pub fn set_quota_hold(
    jobs: &Jobs,
    id: &str,
    until: Option<String>,
    expr: Option<String>,
    next_run_at: Option<String>,
) -> Result<()> {
    jobs.update(|all| {
        if let Some(job) = all.iter_mut().find(|job| job.id == id) {
            job.quota_hold_until = until;
            job.quota_hold_cron_expr = expr;
            if let Some(next) = next_run_at {
                job.next_run_at = Some(next);
            }
        }
        Ok(())
    })
}

pub(crate) fn validate_job(
    job: &CronJob,
    all: &[CronJob],
    telegram_enabled: bool,
    scripts_dir: &Path,
) -> Result<()> {
    if job.payload_is_empty() {
        bail!("job 需要 prompt、script 或 skills 中至少一个");
    }
    if job.no_agent && job.script.is_none() {
        bail!("no_agent 任务必须配置 script");
    }
    if job.has_monitor() && job.no_agent {
        bail!("monitor 不能与 no_agent 同时使用");
    }
    if job.monitor_script.is_some() && job.monitor_url.is_some() {
        bail!("monitor 只能配置脚本或 URL 之一");
    }
    for (label, script) in [
        ("script", job.script.as_deref()),
        ("monitor_script", job.monitor_script.as_deref()),
    ] {
        if let Some(script) = script.map(str::trim).filter(|value| !value.is_empty()) {
            let path = resolve_script_path(scripts_dir, script);
            if !path.is_file() {
                bail!("{label} 文件不存在: {}", path.display());
            }
        }
    }
    if let Some(workdir) = job
        .workdir
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        let path = PathBuf::from(workdir);
        if !path.is_absolute() {
            bail!("workdir 必须是绝对路径: {workdir}");
        }
        if !path.is_dir() {
            bail!("workdir 不存在: {workdir}");
        }
    }
    if let Some(timezone) = job
        .timezone
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        timezone
            .parse::<chrono_tz::Tz>()
            .map_err(|_| anyhow::anyhow!("未知时区 {timezone}（需要 IANA 名称）"))?;
    }
    for (label, value) in [
        ("deliver", job.deliver_target()),
        ("failure_deliver", job.failure_target()),
    ] {
        if !matches!(value, "telegram" | "local") {
            bail!("{label} 只能是 telegram 或 local: {value}");
        }
        if value == "telegram" && !telegram_enabled {
            bail!("{label}=telegram 需要先配置 Telegram bot token 与白名单用户");
        }
    }
    if let Some(names) = job.enabled_toolsets.as_deref() {
        toolsets::resolve(names).map_err(anyhow::Error::msg)?;
    }
    for source in &job.context_from {
        if source == "self" || source == &job.id {
            continue;
        }
        if !all
            .iter()
            .any(|other| &other.id == source || &other.name == source)
        {
            bail!("context_from 引用了不存在的 job: {source}");
        }
    }
    if let Some(minutes) = job.grace_minutes
        && minutes > 1440
    {
        bail!("grace_minutes 不能超过 1440");
    }
    Ok(())
}

/// Resolve a script path: absolute as-is, otherwise under `<PISH_HOME>/scripts`.
pub fn resolve_script_path(scripts_dir: &Path, script: &str) -> PathBuf {
    let path = PathBuf::from(script);
    if path.is_absolute() {
        path
    } else {
        scripts_dir.join(path)
    }
}

/// Split a `monitor` argument into (script, url).
pub fn split_monitor(value: Option<&str>) -> (Option<String>, Option<String>) {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return (None, None);
    };
    if value.starts_with("http://") || value.starts_with("https://") {
        (None, Some(value.to_string()))
    } else {
        (Some(value.to_string()), None)
    }
}

fn clean_option(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn default_name(prompt: &str, skill: Option<&String>, script: Option<&str>, id: &str) -> String {
    if let Some(skill) = skill.filter(|value| !value.trim().is_empty()) {
        return skill.trim().chars().take(50).collect();
    }
    let prompt = prompt.trim();
    if !prompt.is_empty() {
        let line = prompt.lines().next().unwrap_or("").trim();
        return line.chars().take(50).collect();
    }
    if let Some(name) = script
        .and_then(|script| Path::new(script).file_stem())
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
    {
        return name.chars().take(50).collect();
    }
    format!("job-{id}")
}

/// Text listing shared by CLI and Telegram.
pub fn summary(jobs: &Jobs, all: bool) -> Result<String> {
    let file = jobs.load()?;
    let visible: Vec<&CronJob> = file
        .jobs
        .iter()
        .filter(|job| all || matches!(job.effective_state(), "scheduled" | "paused" | "error"))
        .collect();
    if visible.is_empty() {
        return Ok("没有 cron 任务。".to_string());
    }
    let mut lines = Vec::with_capacity(visible.len());
    for job in visible {
        let output = job
            .last_output_path
            .as_deref()
            .map(|path| format!(" output={path}"))
            .unwrap_or_default();
        lines.push(format!(
            "{}  {}  next={}  last={}  repeat={}  deliver={}  {}{output}",
            job.id,
            job.effective_state(),
            job.next_run_at.as_deref().unwrap_or("-"),
            job.last_status.as_deref().unwrap_or("-"),
            job.repeat.label(),
            job.deliver_target(),
            job.name,
        ));
    }
    Ok(lines.join("\n"))
}

/// Public JSON shape of a job (no internal retry/hold bookkeeping).
pub fn public_job(job: &CronJob) -> Value {
    json!({
        "id": job.id,
        "name": job.name,
        "state": job.effective_state(),
        "schedule": job.schedule,
        "schedule_display": job.schedule_display,
        "next_run_at": job.next_run_at,
        "last_run_at": job.last_run_at,
        "last_status": job.last_status,
        "last_error": job.last_error,
        "deliver": job.deliver_target(),
        "failure_deliver": job.failure_target(),
        "skills": job.skills,
        "script": job.script,
        "no_agent": job.no_agent,
        "monitor_script": job.monitor_script,
        "monitor_url": job.monitor_url,
        "workdir": job.workdir,
        "timezone": job.timezone,
        "repeat": job.repeat,
        "enabled_toolsets": job.enabled_toolsets,
        "continuity": job.continuity,
        "context_from": job.context_from,
        "wrap_response": job.wrap_response,
        "last_output_path": job.last_output_path,
        "prompt": job.prompt,
    })
}

/// Parse `/cron add <schedule> | <prompt>`.
pub fn parse_slash_add(input: &str) -> Result<(String, String)> {
    let input = input.trim();
    if input.is_empty() {
        bail!("用法: /cron add <schedule> | <prompt>");
    }
    if let Some((schedule, prompt)) = input.split_once('|') {
        let schedule = schedule.trim();
        let prompt = prompt.trim();
        if schedule.is_empty() || prompt.is_empty() {
            bail!("用法: /cron add <schedule> | <prompt>");
        }
        return Ok((schedule.to_string(), prompt.to_string()));
    }
    let Some((schedule, prompt)) = input.split_once(char::is_whitespace) else {
        bail!("用法: /cron add <schedule> | <prompt>");
    };
    let prompt = prompt.trim();
    if prompt.is_empty() {
        bail!("用法: /cron add <schedule> | <prompt>");
    }
    Ok((schedule.to_string(), prompt.to_string()))
}

pub(crate) fn lock_file(path: &Path) -> Result<std::fs::File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .with_context(|| format!("打开锁文件失败: {}", path.display()))?;
    file.lock()
        .with_context(|| format!("锁定文件失败: {}", path.display()))?;
    Ok(file)
}

pub(crate) fn try_lock_file(path: &Path) -> Result<Option<std::fs::File>> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .with_context(|| format!("打开锁文件失败: {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(err)) => Err(err.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cron::schedule::parse_schedule;
    use crate::paths::PishPaths;

    fn test_paths(root: &Path) -> PishPaths {
        PishPaths {
            home: root.to_path_buf(),
            config: root.join("config.json"),
            db: root.join("state.db"),
            lock: root.join("pish.lock"),
            socket: root.join("pish.sock"),
            logs: root.join("logs"),
            memories: root.join("memories"),
            skills: root.join("skills"),
            attachments: root.join("attachments"),
        }
    }

    fn temp_root(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("pish-{label}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("cron")).unwrap();
        std::fs::create_dir_all(root.join("scripts")).unwrap();
        root
    }

    fn zone() -> JobZone {
        JobZone::from_config(Some("UTC")).unwrap()
    }

    fn new_prompt_job(schedule: &str, prompt: &str) -> NewJob {
        NewJob {
            schedule: schedule.to_string(),
            prompt: Some(prompt.to_string()),
            ..NewJob::default()
        }
    }

    #[test]
    fn legacy_jobs_file_is_migrated() {
        let root = temp_root("legacy-cron");
        let paths = test_paths(&root);
        let legacy = serde_json::json!({
            "jobs": [{
                "name": "daily",
                "schedule": "0 9 * * *",
                "prompt": "do it",
                "deliver": "telegram:42",
                "enabled": true,
                "next_run": "2026-01-01T01:00:00+00:00",
                "last_run": "2025-12-31T01:00:00+00:00",
                "last_status": "ok",
                "last_output": "/tmp/out.md",
                "created_at": "2025-12-01T00:00:00+00:00"
            }]
        });
        std::fs::write(root.join("cron").join("jobs.json"), legacy.to_string()).unwrap();

        let jobs = Jobs::new(&paths, zone());
        let file = jobs.load().unwrap();
        assert_eq!(file.version, 1);
        assert_eq!(file.jobs.len(), 1);
        let job = &file.jobs[0];
        assert_eq!(job.id.len(), 12, "{job:?}");
        assert_eq!(job.schedule.kind(), "cron");
        assert_eq!(job.deliver, "telegram");
        assert_eq!(
            job.next_run_at.as_deref(),
            Some("2026-01-01T01:00:00+00:00")
        );
        assert_eq!(job.last_output_path.as_deref(), Some("/tmp/out.md"));
        assert_eq!(job.last_status.as_deref(), Some("ok"));
        assert_eq!(job.state, "scheduled");

        // Migration is persisted once, and the file now parses as the new shape.
        let raw = std::fs::read_to_string(root.join("cron").join("jobs.json")).unwrap();
        assert!(raw.contains("\"version\": 1"), "{raw}");
        assert!(raw.contains("\"kind\": \"cron\""), "{raw}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn pause_resume_update_and_repeat() {
        let root = temp_root("lifecycle-cron");
        let paths = test_paths(&root);
        let jobs = Jobs::new(&paths, zone());

        let job = create_job(&jobs, false, new_prompt_job("every 10m", "check")).unwrap();
        assert_eq!(job.state, "scheduled");
        assert!(job.next_run_at.is_some());
        assert_eq!(job.repeat.times, None);

        let paused = pause_job(&jobs, &job.id, Some("maintenance".to_string())).unwrap();
        assert!(!paused.enabled);
        assert_eq!(paused.state, "paused");
        assert_eq!(paused.paused_reason.as_deref(), Some("maintenance"));
        assert!(!paused.is_runnable());

        let resumed = resume_job(&jobs, &job.id).unwrap();
        assert!(resumed.enabled);
        assert_eq!(resumed.state, "scheduled");
        assert!(resumed.next_run_at.is_some());

        // once -> recurring clears a times=1 limit.
        let once = create_job(&jobs, false, new_prompt_job("in 1h", "once")).unwrap();
        assert_eq!(once.repeat.times, Some(1));
        let updated = update_job(
            &jobs,
            false,
            &once.id,
            JobPatch {
                schedule: Some("every 5m".to_string()),
                ..JobPatch::default()
            },
        )
        .unwrap();
        assert_eq!(updated.repeat.times, None);
        assert_eq!(updated.schedule.kind(), "interval");

        // one-shot claim is spent after the first dispatch.
        let one_shot = create_job(&jobs, false, new_prompt_job("in 1h", "once")).unwrap();
        assert!(claim_dispatch(&jobs, &one_shot.id).unwrap());
        assert!(!claim_dispatch(&jobs, &one_shot.id).unwrap());
        let stored = jobs.get(&one_shot.id).unwrap().unwrap();
        assert_eq!(stored.state, "completed");
        assert!(!stored.enabled);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn create_rejects_past_one_shot_and_bad_config() {
        let root = temp_root("validate-cron");
        let paths = test_paths(&root);
        let jobs = Jobs::new(&paths, zone());
        let err =
            create_job(&jobs, false, new_prompt_job("2020-01-01T00:00:00", "past")).unwrap_err();
        assert!(err.to_string().contains("一次性时间"), "{err}");

        let mut missing_script = new_prompt_job("every 5m", "run");
        missing_script.no_agent = true;
        let err = create_job(&jobs, false, missing_script).unwrap_err();
        assert!(err.to_string().contains("script"), "{err}");

        let err = create_job(
            &jobs,
            false,
            NewJob {
                schedule: "every 5m".to_string(),
                prompt: Some("hi".to_string()),
                deliver: Some("telegram".to_string()),
                ..NewJob::default()
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("Telegram"), "{err}");

        let err = create_job(
            &jobs,
            false,
            NewJob {
                schedule: "every 5m".to_string(),
                prompt: Some("hi".to_string()),
                timezone: Some("Mars/Olympus".to_string()),
                ..NewJob::default()
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("未知时区"), "{err}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn mark_job_run_tracks_streaks_and_completion() {
        let root = temp_root("mark-cron");
        let paths = test_paths(&root);
        let jobs = Jobs::new(&paths, zone());
        let job = create_job(&jobs, false, new_prompt_job("every 5m", "check")).unwrap();

        let failed = mark_job_run(
            &jobs,
            &job.id,
            RunStamp {
                success: false,
                manual: false,
                ladder_rung: false,
                cancelled: false,
                error: Some("boom"),
                delivery_error: None,
            },
        )
        .unwrap();
        assert_eq!(failed.last_status.as_deref(), Some("error"));
        assert_eq!(failed.failure_streak, 1);
        assert!(failed.last_failure.is_some());
        assert_eq!(failed.repeat.completed, 1);

        let ok = mark_job_run(
            &jobs,
            &job.id,
            RunStamp {
                success: true,
                manual: false,
                ladder_rung: false,
                cancelled: false,
                error: None,
                delivery_error: None,
            },
        )
        .unwrap();
        assert_eq!(ok.last_status.as_deref(), Some("ok"));
        assert_eq!(ok.failure_streak, 0);
        assert!(ok.last_failure.is_some(), "last_failure survives success");

        let delivery = mark_job_run(
            &jobs,
            &job.id,
            RunStamp {
                success: true,
                manual: false,
                ladder_rung: false,
                cancelled: false,
                error: None,
                delivery_error: Some("chat not found"),
            },
        )
        .unwrap();
        assert_eq!(delivery.last_status.as_deref(), Some("delivery_failed"));
        assert_eq!(delivery.failure_streak, 0);
        assert_eq!(
            delivery.last_delivery_error.as_deref(),
            Some("chat not found")
        );

        // A failed run stays `error` even when its notice could not be sent.
        let failed_notice = mark_job_run(
            &jobs,
            &job.id,
            RunStamp {
                success: false,
                manual: false,
                ladder_rung: false,
                cancelled: false,
                error: Some("provider down"),
                delivery_error: Some("telegram unavailable"),
            },
        )
        .unwrap();
        assert_eq!(failed_notice.last_status.as_deref(), Some("error"));
        assert_eq!(failed_notice.failure_streak, 1);
        assert_eq!(
            failed_notice.last_delivery_error.as_deref(),
            Some("telegram unavailable")
        );

        // A manual run does not advance repeat or the next run.
        let before = jobs.get(&job.id).unwrap().unwrap();
        let manual = mark_job_run(
            &jobs,
            &job.id,
            RunStamp {
                success: true,
                manual: true,
                ladder_rung: false,
                cancelled: false,
                error: None,
                delivery_error: None,
            },
        )
        .unwrap();
        assert_eq!(manual.repeat.completed, before.repeat.completed);
        assert_eq!(manual.next_run_at, before.next_run_at);
        assert_eq!(manual.state, before.state);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn advance_skips_jobs_edited_after_scan() {
        let root = temp_root("advance-cron");
        let paths = test_paths(&root);
        let jobs = Jobs::new(&paths, zone());
        let job = create_job(&jobs, false, new_prompt_job("every 5m", "check")).unwrap();
        let next = job.next_run_at.clone().unwrap();
        let fingerprint = job.schedule.fingerprint();

        let skipped = advance_next_runs(
            &jobs,
            &[(job.id.clone(), next.clone(), "interval:999".to_string())],
        )
        .unwrap();
        assert_eq!(skipped, vec![job.id.clone()]);
        assert_eq!(
            jobs.get(&job.id).unwrap().unwrap().next_run_at,
            Some(next.clone())
        );

        let skipped = advance_next_runs(&jobs, &[(job.id.clone(), next, fingerprint)]).unwrap();
        assert!(skipped.is_empty());
        let stored = jobs.get(&job.id).unwrap().unwrap();
        assert_ne!(stored.next_run_at, job.next_run_at);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn summary_lists_active_jobs_and_output_path() {
        let root = temp_root("summary-cron");
        let paths = test_paths(&root);
        let jobs = Jobs::new(&paths, zone());
        let job = create_job(&jobs, false, new_prompt_job("every 5m", "check")).unwrap();
        jobs.update(|all| {
            let record = all.iter_mut().find(|item| item.id == job.id).unwrap();
            record.last_status = Some("ok".to_string());
            record.last_output_path = Some("/tmp/out.md".to_string());
            Ok(())
        })
        .unwrap();
        let text = summary(&jobs, false).unwrap();
        assert!(text.contains(&job.id), "{text}");
        assert!(text.contains("next="), "{text}");
        assert!(text.contains("output=/tmp/out.md"), "{text}");

        pause_job(&jobs, &job.id, None).unwrap();
        assert!(summary(&jobs, false).unwrap().contains("paused"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn legacy_schedule_parse_is_kept_for_doctor() {
        let mut job = CronJob {
            id: "abc".to_string(),
            name: "broken".to_string(),
            prompt: "x".to_string(),
            skills: Vec::new(),
            skill: None,
            schedule: parse_schedule("every 5m", zone()).unwrap(),
            legacy_schedule: Some("每天".to_string()),
            schedule_display: "every 5m".to_string(),
            repeat: Repeat::default(),
            enabled: true,
            state: "error".to_string(),
            paused_at: None,
            paused_reason: None,
            created_at: String::new(),
            next_run_at: None,
            last_run_at: None,
            last_status: None,
            last_error: None,
            last_delivery_error: None,
            last_failure: None,
            failure_streak: 0,
            deliver: "local".to_string(),
            failure_deliver: None,
            catch_up: None,
            wrap_response: None,
            timezone: None,
            grace_minutes: None,
            workdir: None,
            enabled_toolsets: None,
            script: None,
            no_agent: false,
            interpreter: None,
            monitor_script: None,
            monitor_url: None,
            monitor_state: None,
            context_from: Vec::new(),
            continuity: false,
            quota_hold_until: None,
            quota_hold_cron_expr: None,
            unreachable_retry: None,
            last_output_path: None,
        };
        normalize_record(&mut job, zone());
        assert_eq!(job.legacy_schedule.as_deref(), Some("每天"));
        assert_eq!(job.state, "error");
        assert_eq!(job.schedule_display, "every 5m");
    }
}
