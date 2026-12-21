//! Best-effort disk hygiene for session-scoped files.
//!
//! Sessions accumulate three kinds of leftovers that no single session's
//! lifecycle owns:
//!
//! * `spill/` files from truncated tool output (cleaned by age),
//! * crash leftovers of the per-command `cmd-*`/`cwd-*`/`env-*` files (the
//!   `env-*` ones contain the full process environment, so they are removed
//!   sooner),
//! * whole `shell/<id>` and `attachments/<id>` directories whose row is gone
//!   (a delete that failed, or a cron session trimmed by retention).
//!
//! Only files older than the grace period are touched: an in-flight command or
//! a freshly created session is never a candidate.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::Result;

use crate::daemon::AppState;
use crate::paths::PishPaths;
use crate::store::Store;

/// Stale per-command files; normally deleted right after the command exits.
const TRANSIENT_MAX_AGE: Duration = Duration::from_secs(60 * 60);
/// A directory without a DB row must be at least this old before removal.
const ORPHAN_MAX_AGE: Duration = Duration::from_secs(60 * 60);
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
/// Spilled subagent summaries/details under `cache/delegation/` are cleaned
/// by age.
const CACHE_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
/// Per-channel notification inbox cap; older rows are pruned on maintenance.
const NOTIFICATION_KEEP_PER_CHANNEL: i64 = 500;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct JanitorReport {
    pub(crate) transient_removed: usize,
    pub(crate) orphan_dirs_removed: usize,
}

impl JanitorReport {
    fn changed(self) -> bool {
        self.transient_removed > 0 || self.orphan_dirs_removed > 0
    }
}

pub(crate) fn shell_root(paths: &PishPaths) -> PathBuf {
    paths.home.join("shell")
}

pub(crate) async fn run(paths: &PishPaths, store: &Store) -> Result<JanitorReport> {
    run_with_ages(paths, store, TRANSIENT_MAX_AGE, ORPHAN_MAX_AGE).await
}

pub(crate) async fn run_with_ages(
    paths: &PishPaths,
    store: &Store,
    transient_age: Duration,
    orphan_age: Duration,
) -> Result<JanitorReport> {
    let mut report = JanitorReport::default();
    let shell_root = shell_root(paths);
    if let Ok(entries) = std::fs::read_dir(&shell_root) {
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let dir = entry.path();
            let id = entry.file_name().to_string_lossy().into_owned();
            crate::spill::prune_spills(&dir.join("spill"));
            report.transient_removed += prune_transient(&dir, transient_age);
            if older_than(&dir, orphan_age)
                && !store.session_exists(&id).await?
                && std::fs::remove_dir_all(&dir).is_ok()
            {
                log::info!("清理孤儿 shell 目录 {}", dir.display());
                report.orphan_dirs_removed += 1;
            }
        }
    }

    let delegation_cache = paths.home.join("cache").join("delegation");
    let removed_cache = prune_cache(&delegation_cache, CACHE_MAX_AGE);
    if removed_cache > 0 {
        log::info!("清理 {removed_cache} 个过期子代理输出缓存");
    }

    match store
        .prune_notifications(NOTIFICATION_KEEP_PER_CHANNEL)
        .await
    {
        Ok(removed) if removed > 0 => {
            log::info!("清理 {removed} 条超出保留窗口的通知");
        }
        Ok(_) => {}
        Err(err) => log::warn!("清理过期通知失败: {err:#}"),
    }

    if let Ok(entries) = std::fs::read_dir(&paths.attachments) {
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let dir = entry.path();
            let id = entry.file_name().to_string_lossy().into_owned();
            if older_than(&dir, orphan_age)
                && !store.session_exists(&id).await?
                && std::fs::remove_dir_all(&dir).is_ok()
            {
                log::info!("清理孤儿附件目录 {}", dir.display());
                report.orphan_dirs_removed += 1;
            }
        }
    }
    Ok(report)
}

fn prune_cache(dir: &Path, max_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_file())
            && older_than(&path, max_age)
            && std::fs::remove_file(&path).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

fn prune_transient(dir: &Path, max_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !(name.starts_with("cmd-") || name.starts_with("cwd-") || name.starts_with("env-")) {
            continue;
        }
        if !older_than(&entry.path(), max_age) {
            continue;
        }
        if std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

fn older_than(path: &Path, age: Duration) -> bool {
    if age.is_zero() {
        return true;
    }
    let Ok(modified) = std::fs::metadata(path).and_then(|meta| meta.modified()) else {
        return false;
    };
    SystemTime::now()
        .duration_since(modified)
        .is_ok_and(|elapsed| elapsed > age)
}

/// Startup + periodic maintenance. Runs once immediately so a long-dead
/// daemon's leftovers go away without waiting for the first interval.
pub(crate) async fn maintenance_loop(state: Arc<AppState>) {
    let paths = state.paths.clone();
    let store = state.sessions.store().clone();
    loop {
        match run(&paths, &store).await {
            Ok(report) if report.changed() => {
                log::info!(
                    "磁盘维护: 清理 {} 个临时文件、{} 个孤儿目录",
                    report.transient_removed,
                    report.orphan_dirs_removed
                );
            }
            Ok(_) => {}
            Err(err) => log::warn!("磁盘维护失败: {err:#}"),
        }
        // Fallback for a session whose turn ended while another task still
        // held its `Arc`: its growth is measured again on the next pass.
        state.sessions.enforce_limits();
        tokio::select! {
            _ = state.shutdown.cancelled() => break,
            _ = tokio::time::sleep(MAINTENANCE_INTERVAL) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_paths(root: &Path) -> PishPaths {
        let home = root.to_path_buf();
        PishPaths {
            config: home.join("config.json"),
            db: home.join("state.db"),
            lock: home.join("pish.lock"),
            socket: home.join("pish.sock"),
            logs: home.join("logs"),
            memories: home.join("memories"),
            skills: home.join("skills"),
            attachments: home.join("attachments"),
            home,
        }
    }

    #[test]
    fn prune_cache_removes_only_expired_files() {
        let dir = std::env::temp_dir().join(format!("pish-janitor-cache-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("old.txt");
        let fresh = dir.join("fresh.txt");
        std::fs::write(&old, "old").unwrap();
        std::fs::write(&fresh, "fresh").unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&old).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(3600))
            .unwrap();
        drop(file);
        assert_eq!(prune_cache(&dir, Duration::from_secs(60)), 1);
        assert!(!old.exists());
        assert!(fresh.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn removes_stale_transients_and_orphan_dirs_only() {
        let root = std::env::temp_dir().join(format!("pish-janitor-{}", uuid::Uuid::new_v4()));
        let paths = test_paths(&root);
        paths.ensure().unwrap();
        let store = Store::open(&paths).await.unwrap();
        store
            .create_session("alive", "t", "m", "system")
            .await
            .unwrap();

        let shell = shell_root(&paths);
        let live = shell.join("alive");
        let dead = shell.join("dead");
        std::fs::create_dir_all(&live).unwrap();
        std::fs::create_dir_all(&dead).unwrap();
        let stale_env = live.join("env-stale");
        std::fs::write(&stale_env, b"SECRET=1").unwrap();
        let stale_cmd = live.join("cmd-stale");
        std::fs::write(&stale_cmd, b"echo").unwrap();
        let kept = live.join("state.json");
        std::fs::write(&kept, b"{}").unwrap();
        std::fs::create_dir_all(paths.attachments.join("dead")).unwrap();
        std::fs::create_dir_all(paths.attachments.join("alive")).unwrap();

        let report = run_with_ages(&paths, &store, Duration::ZERO, Duration::ZERO)
            .await
            .unwrap();
        assert_eq!(report.transient_removed, 2);
        assert!(!stale_env.exists());
        assert!(!stale_cmd.exists());
        assert!(kept.exists(), "the cwd state file is not transient");
        assert!(live.exists(), "a directory with a row survives");
        assert!(!dead.exists(), "an orphan shell dir is removed");
        assert!(paths.attachments.join("alive").exists());
        assert!(!paths.attachments.join("dead").exists());
        assert_eq!(report.orphan_dirs_removed, 2);

        // Too young: nothing is touched.
        let fresh = run_with_ages(
            &paths,
            &store,
            Duration::from_secs(3600),
            Duration::from_secs(3600),
        )
        .await
        .unwrap();
        assert_eq!(fresh, JanitorReport::default());
        let _ = std::fs::remove_dir_all(root);
    }
}
