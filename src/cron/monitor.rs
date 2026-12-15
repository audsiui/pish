//! Monitor sources: run a script or fetch a URL, hash the output, and describe
//! what changed since the last run.

use anyhow::{Context, Result, bail};
use futures::StreamExt;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

use crate::cron::jobs::CronJob;
use crate::cron::script::run_script;

const URL_TIMEOUT: Duration = Duration::from_secs(30);
const URL_MAX_REDIRECTS: usize = 5;
const URL_MAX_BYTES: usize = 256 * 1024;
const DIFF_MAX_CHARS: usize = 4000;
const OUTPUT_MAX_CHARS: usize = 8000;

#[derive(Debug, Clone)]
pub struct MonitorOutcome {
    pub ok: bool,
    pub changed: bool,
    pub first_run: bool,
    pub context_block: Option<String>,
    pub output: String,
    pub hash: String,
    pub error: Option<String>,
}

/// Where the previous monitor output is kept for diffing.
pub fn snapshot_path(output_root: &Path, job_id: &str) -> PathBuf {
    output_root.join(job_id).join("monitor_last_output.txt")
}

/// Run the job's monitor source and compare it with the previous output.
pub async fn check_monitor(
    job: &CronJob,
    scripts_dir: &Path,
    previous: Option<&str>,
    timeout: Option<Duration>,
    cancel: &CancellationToken,
) -> MonitorOutcome {
    let fetched = match (job.monitor_url.as_deref(), job.monitor_script.as_deref()) {
        (Some(url), _) => fetch_url(url).await,
        (None, Some(script)) => {
            let output = run_script(
                scripts_dir,
                script,
                job.workdir.as_deref().map(Path::new),
                job.interpreter.as_deref(),
                timeout,
                cancel,
            )
            .await;
            match output {
                Ok(output) if output.success => Ok(output.stdout),
                Ok(output) => Err(anyhow::anyhow!(
                    "monitor 脚本失败: {}",
                    output.combined.trim()
                )),
                Err(err) => Err(err),
            }
        }
        (None, None) => Err(anyhow::anyhow!("monitor 未配置来源")),
    };

    let output = match fetched {
        Ok(output) => output,
        Err(err) => {
            return MonitorOutcome {
                ok: false,
                changed: false,
                first_run: false,
                context_block: None,
                output: String::new(),
                hash: String::new(),
                error: Some(format!("{err:#}")),
            };
        }
    };
    let hash = output_hash(&output);
    let first_run = previous.is_none();
    let changed = first_run || previous.is_some_and(|old| output_hash(old) != hash);
    if !changed {
        return MonitorOutcome {
            ok: true,
            changed: false,
            first_run: false,
            context_block: None,
            output,
            hash,
            error: None,
        };
    }

    let block = if first_run {
        format!(
            "## MONITOR BASELINE\n\n{}",
            truncate_chars(output.trim(), OUTPUT_MAX_CHARS)
        )
    } else {
        let previous = previous.unwrap_or_default();
        let diff = similar::TextDiff::from_lines(previous, &output)
            .unified_diff()
            .header("previous", "current")
            .to_string();
        let diff = if diff.chars().count() > DIFF_MAX_CHARS {
            format!(
                "{}\n... [diff truncated]",
                diff.chars().take(DIFF_MAX_CHARS).collect::<String>()
            )
        } else {
            diff
        };
        format!(
            "## MONITOR CHANGE DETECTED\n\n```diff\n{}\n```\n\n### Current output\n\n{}",
            diff.trim_end(),
            truncate_chars(output.trim(), OUTPUT_MAX_CHARS)
        )
    };
    MonitorOutcome {
        ok: true,
        changed: true,
        first_run,
        context_block: Some(block),
        output,
        hash,
        error: None,
    }
}

pub fn output_hash(output: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(output.as_bytes());
    crate::cron::store::hex(&hasher.finalize())
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    format!(
        "{}\n... [truncated]",
        text.chars().take(max).collect::<String>()
    )
}

async fn fetch_url(url: &str) -> Result<String> {
    let client = reqwest::Client::builder()
        .timeout(URL_TIMEOUT)
        .redirect(reqwest::redirect::Policy::limited(URL_MAX_REDIRECTS))
        .user_agent("pish-cron-monitor")
        .build()
        .context("创建 monitor HTTP 客户端失败")?;
    let response = client
        .get(url)
        .send()
        .await
        .context("monitor URL 请求失败")?;
    let status = response.status();
    if !status.is_success() {
        bail!("monitor URL 返回 {status}");
    }
    if let Some(length) = response.content_length()
        && length > URL_MAX_BYTES as u64
    {
        bail!("monitor URL 响应过大（{length} 字节，上限 {URL_MAX_BYTES}）");
    }
    let mut buffer: Vec<u8> = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("读取 monitor URL 响应失败")?;
        let remaining = URL_MAX_BYTES.saturating_sub(buffer.len());
        if chunk.len() >= remaining {
            buffer.extend_from_slice(&chunk[..remaining]);
            break;
        }
        buffer.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&buffer).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cron::jobs::CronJob;
    use crate::cron::schedule::{JobZone, parse_schedule};

    fn base_job(script: &str) -> CronJob {
        CronJob {
            id: "job-monitor".to_string(),
            name: "watch".to_string(),
            prompt: "report".to_string(),
            skills: Vec::new(),
            skill: None,
            schedule: parse_schedule("every 5m", JobZone::Local).unwrap(),
            legacy_schedule: None,
            schedule_display: "every 5m".to_string(),
            repeat: Default::default(),
            enabled: true,
            state: "scheduled".to_string(),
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
            origin_channel: "local".to_string(),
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
            monitor_script: Some(script.to_string()),
            monitor_url: None,
            monitor_state: None,
            context_from: Vec::new(),
            continuity: false,
            quota_hold_until: None,
            quota_hold_cron_expr: None,
            unreachable_retry: None,
            last_output_path: None,
        }
    }

    #[tokio::test]
    async fn monitor_unchanged_suppresses_then_changed_injects_diff() {
        let dir = std::env::temp_dir().join(format!("pish-monitor-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let state_file = dir.join("state.txt");
        std::fs::write(&state_file, "a\n").unwrap();
        let script = if cfg!(windows) {
            let script = dir.join("monitor.ps1");
            std::fs::write(
                &script,
                format!("Get-Content -LiteralPath '{}'\n", state_file.display()),
            )
            .unwrap();
            script
        } else {
            let script = dir.join("monitor.sh");
            std::fs::write(
                &script,
                format!("#!/usr/bin/env bash\ncat '{}'\n", state_file.display()),
            )
            .unwrap();
            script
        };
        let job = base_job(&script.display().to_string());
        let cancel = CancellationToken::new();

        let first = check_monitor(&job, &dir, None, Some(Duration::from_secs(60)), &cancel).await;
        assert!(first.ok, "{first:?}");
        assert!(first.first_run);
        assert!(first.changed);
        assert!(
            first
                .context_block
                .as_deref()
                .unwrap()
                .contains("MONITOR BASELINE")
        );

        let unchanged = check_monitor(
            &job,
            &dir,
            Some(&first.output),
            Some(Duration::from_secs(60)),
            &cancel,
        )
        .await;
        assert!(unchanged.ok, "{unchanged:?}");
        assert!(!unchanged.changed);
        assert!(unchanged.context_block.is_none());

        std::fs::write(&state_file, "a\nb\n").unwrap();
        let changed = check_monitor(
            &job,
            &dir,
            Some(&first.output),
            Some(Duration::from_secs(60)),
            &cancel,
        )
        .await;
        assert!(changed.ok, "{changed:?}");
        assert!(changed.changed);
        let block = changed.context_block.unwrap();
        assert!(block.contains("MONITOR CHANGE DETECTED"), "{block}");
        assert!(block.contains("+b"), "{block}");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn failing_monitor_reports_error_without_change() {
        let dir = std::env::temp_dir().join(format!("pish-monitor-fail-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = if cfg!(windows) {
            let script = dir.join("fail.ps1");
            std::fs::write(&script, "exit 2\n").unwrap();
            script
        } else {
            let script = dir.join("fail.sh");
            std::fs::write(&script, "#!/usr/bin/env bash\nexit 2\n").unwrap();
            script
        };
        let job = base_job(&script.display().to_string());
        let outcome = check_monitor(
            &job,
            &dir,
            Some("old"),
            Some(Duration::from_secs(60)),
            &CancellationToken::new(),
        )
        .await;
        assert!(!outcome.ok);
        assert!(!outcome.changed);
        assert!(outcome.error.unwrap().contains("monitor 脚本失败"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn snapshot_path_is_per_job() {
        let path = snapshot_path(Path::new("/tmp/out"), "abc");
        assert!(path.ends_with("abc/monitor_last_output.txt"));
    }
}
