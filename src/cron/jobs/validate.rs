use anyhow::{Result, bail};
use std::path::{Path, PathBuf};

use crate::tools::toolsets;

use super::lifecycle::TelegramChannel;
use super::record::CronJob;

pub(crate) fn validate_job(
    job: &CronJob,
    all: &[CronJob],
    telegram: TelegramChannel,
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
        if value == "telegram" && !telegram.is_configured() {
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
