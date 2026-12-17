use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

use crate::cron::schedule::JobZone;
use crate::paths::{PishPaths, write_private};

use super::record::{CronJob, CronJobsFile, default_version, is_legacy_job, normalize_record};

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
        let before = serde_json::to_string(&file)?;
        let result = action(&mut file.jobs)?;
        let after = serde_json::to_string(&file)?;
        if after != before {
            self.save_unlocked(&file)?;
        }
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
        Self::resolve_in(&file.jobs, needle, None)
    }

    /// Resolve a job visible to one channel, so names and ids from another
    /// channel are neither matched nor echoed in ambiguity errors.
    pub fn resolve_for_channel(&self, id_or_name: &str, channel: &str) -> Result<CronJob> {
        let needle = id_or_name.trim();
        if needle.is_empty() {
            bail!("job id 不能为空");
        }
        let file = self.load()?;
        Self::resolve_in(&file.jobs, needle, Some(channel))
    }

    fn resolve_in(all: &[CronJob], needle: &str, channel: Option<&str>) -> Result<CronJob> {
        let visible = || {
            all.iter()
                .filter(|job| channel.is_none_or(|channel| job.origin_channel == channel))
        };
        if let Some(job) = visible().find(|job| job.id == needle) {
            return Ok(job.clone());
        }
        let matches: Vec<&CronJob> = visible().filter(|job| job.name == needle).collect();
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
