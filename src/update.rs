use anyhow::{Context, Result, bail};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::time::Duration;

use self_update::backends::github::{ReleaseList, Update};
use self_update::update::{Release, ReleaseAsset};

use crate::paths::PishPaths;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateCache {
    #[serde(default)]
    pub checked_at: Option<String>,
    #[serde(default)]
    pub latest_version: Option<String>,
    #[serde(default)]
    pub release_url: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateInfo {
    pub available: bool,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub release_url: Option<String>,
    pub checked_at: Option<String>,
    pub error: Option<String>,
}

pub fn load_info(paths: &PishPaths) -> UpdateInfo {
    let cache = load_cache(paths);
    info_from_cache(&cache)
}

pub fn cache_fresh(paths: &PishPaths) -> bool {
    cache_fresh_at(&load_cache(paths), chrono::Utc::now())
}

fn cache_fresh_at(cache: &UpdateCache, now: chrono::DateTime<chrono::Utc>) -> bool {
    if cache.error.is_some() {
        return false;
    }
    let Some(checked_at) = cache.checked_at.as_deref() else {
        return false;
    };
    let Ok(checked) = chrono::DateTime::parse_from_rfc3339(checked_at) else {
        return false;
    };
    let elapsed = now.signed_duration_since(checked.with_timezone(&chrono::Utc));
    elapsed >= chrono::Duration::zero() && elapsed < chrono::Duration::hours(24)
}

pub fn check(repo: &str) -> Result<(String, Option<String>)> {
    let (owner, name) = split_repo(repo)?;
    let releases = ReleaseList::configure()
        .repo_owner(owner)
        .repo_name(name)
        .timeout(Duration::from_secs(30))
        .build()
        .context("构造 GitHub release 查询失败")?
        .fetch()
        .context("查询 GitHub release 失败")?;

    let latest = releases
        .all()
        .iter()
        .filter_map(|release| {
            let version = Version::parse(release.version().trim_start_matches('v')).ok()?;
            version.pre.is_empty().then_some((version, release))
        })
        .max_by(|left, right| left.0.cmp(&right.0))
        .map(|(_, release)| release)
        .context("没有找到 stable release")?;

    ensure_release_asset(latest)?;

    Ok((
        latest.version().trim_start_matches('v').to_string(),
        latest.release_notes_url().map(ToString::to_string),
    ))
}

const APP: &str = "pish";

pub(crate) fn ensure_managed_install(force: bool) -> Result<()> {
    if force {
        return Ok(());
    }
    let exe = std::env::current_exe().context("无法定位当前可执行文件")?;
    if is_dev_build_path(&exe) {
        bail!(
            "当前运行的是开发构建（{}）；请使用安装器安装的 pish，或加 --force 强制更新",
            exe.display()
        );
    }
    Ok(())
}

fn is_dev_build_path(path: &std::path::Path) -> bool {
    let mut saw_target = false;
    for component in path.components() {
        let Some(text) = component.as_os_str().to_str() else {
            continue;
        };
        if text.eq_ignore_ascii_case("target") {
            saw_target = true;
        } else if saw_target && matches!(text, "debug" | "release" | "dist") {
            return true;
        }
    }
    false
}

fn archive_suffix() -> &'static str {
    if cfg!(windows) { ".zip" } else { ".tar.xz" }
}

fn expected_asset_name(target: &str) -> String {
    format!("{APP}-{target}{}", archive_suffix())
}

fn select_archive(assets: &[ReleaseAsset], target: &str) -> Option<ReleaseAsset> {
    let expected = expected_asset_name(target);
    assets
        .iter()
        .find(|asset| asset.name() == expected)
        .cloned()
}

fn bin_path_in_archive(target: &str) -> String {
    if cfg!(windows) {
        format!("{APP}{}", std::env::consts::EXE_SUFFIX)
    } else {
        format!("{APP}-{target}/{APP}")
    }
}

fn ensure_release_asset(release: &Release) -> Result<()> {
    let target = self_update::get_target();
    let expected = expected_asset_name(target);
    select_archive(release.assets(), target).with_context(|| {
        format!(
            "release {} 没有当前平台压缩包；期望资产名为 {expected}。请检查 Release 附件命名。",
            release.version()
        )
    })?;
    Ok(())
}

pub fn check_and_cache(paths: &PishPaths, repo: &str) -> Result<UpdateInfo> {
    let checked_at = chrono::Utc::now().to_rfc3339();
    match check(repo) {
        Ok((latest, url)) => {
            let cache = UpdateCache {
                checked_at: Some(checked_at),
                latest_version: Some(latest),
                release_url: url,
                error: None,
            };
            save_cache(paths, &cache)?;
            Ok(info_from_cache(&cache))
        }
        Err(err) => {
            let cache = UpdateCache {
                checked_at: Some(checked_at),
                latest_version: None,
                release_url: None,
                error: Some(format!("{err:#}")),
            };
            let _ = save_cache(paths, &cache);
            Err(err)
        }
    }
}

pub fn install(repo: &str, force: bool) -> Result<Option<String>> {
    ensure_managed_install(force)?;
    let (owner, name) = split_repo(repo)?;
    let target = self_update::get_target().to_string();
    let archive_path = bin_path_in_archive(&target);
    let matcher_target = target.clone();
    let status = Update::configure()
        .repo_owner(owner)
        .repo_name(name)
        .bin_name(APP)
        .bin_path_in_archive(archive_path)
        .asset_matcher(move |assets| select_archive(assets, &matcher_target))
        .current_version(env!("CARGO_PKG_VERSION"))
        .unattended()
        // 默认无超时：慢网下 daemon 退出后 helper 会一直挂着不回报。
        .timeout(Duration::from_secs(300))
        .build()
        .context("构造更新器失败")?
        .update()
        .context("下载或安装更新失败")?;
    Ok(status
        .is_updated()
        .then(|| status.version().trim_start_matches('v').to_string()))
}

pub fn record_installed(paths: &PishPaths, version: &str) -> Result<()> {
    let cache = UpdateCache {
        checked_at: Some(chrono::Utc::now().to_rfc3339()),
        latest_version: Some(version.trim_start_matches('v').to_string()),
        release_url: None,
        error: None,
    };
    save_cache(paths, &cache)
}

fn info_from_cache(cache: &UpdateCache) -> UpdateInfo {
    let current = env!("CARGO_PKG_VERSION");
    let latest = cache.latest_version.clone();
    let available = latest
        .as_deref()
        .and_then(|version| Version::parse(version.trim_start_matches('v')).ok())
        .and_then(|latest| Version::parse(current).ok().map(|current| latest > current))
        .unwrap_or(false);
    UpdateInfo {
        available,
        current_version: current.to_string(),
        latest_version: latest,
        release_url: cache.release_url.clone(),
        checked_at: cache.checked_at.clone(),
        error: cache.error.clone(),
    }
}

fn split_repo(repo: &str) -> Result<(&str, &str)> {
    let parts = repo.trim().split('/').collect::<Vec<_>>();
    if parts.len() != 2 || parts.iter().any(|part| part.is_empty()) {
        bail!("update_repo 必须是 GitHub 的 owner/name 格式: {repo}");
    }
    Ok((parts[0], parts[1]))
}

fn cache_path(paths: &PishPaths) -> std::path::PathBuf {
    paths.home.join("update.json")
}

fn load_cache(paths: &PishPaths) -> UpdateCache {
    let path = cache_path(paths);
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
        Err(_) => UpdateCache::default(),
    }
}

fn save_cache(paths: &PishPaths, cache: &UpdateCache) -> Result<()> {
    let path = cache_path(paths);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::File::create(&path)
        .with_context(|| format!("写入更新缓存失败: {}", path.display()))?;
    file.write_all(serde_json::to_string_pretty(cache)?.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_asset_must_be_target_archive() {
        let target = self_update::get_target();
        let expected = expected_asset_name(target);
        let release = Release::builder()
            .version("1.0.0")
            .asset(ReleaseAsset::new(
                expected.clone(),
                "https://example.com/pish-archive",
            ))
            .build()
            .unwrap();
        assert!(ensure_release_asset(&release).is_ok());
        assert_eq!(
            select_archive(release.assets(), target).unwrap().name(),
            expected.as_str()
        );

        let bare = Release::builder()
            .version("1.0.0")
            .asset(ReleaseAsset::new(
                format!("pish-{target}{}", std::env::consts::EXE_SUFFIX),
                "https://example.com/pish",
            ))
            .build()
            .unwrap();
        assert!(ensure_release_asset(&bare).is_err(), "裸二进制不应通过校验");

        let checksum = Release::builder()
            .version("1.0.0")
            .asset(ReleaseAsset::new(
                format!("{expected}.sha256"),
                "https://example.com/pish.sha256",
            ))
            .build()
            .unwrap();
        assert!(
            ensure_release_asset(&checksum).is_err(),
            "checksum 资产不应通过校验"
        );
    }

    #[test]
    fn dev_build_paths_are_rejected() {
        assert!(is_dev_build_path(std::path::Path::new(
            "C:/work/pish/target/debug/pish.exe"
        )));
        assert!(is_dev_build_path(std::path::Path::new(
            "/work/pish/target/x86_64-unknown-linux-gnu/release/pish"
        )));
        assert!(!is_dev_build_path(std::path::Path::new(
            "/home/me/.pish/bin/pish"
        )));
    }

    #[test]
    fn cache_comparison_marks_newer_version() {
        let cache = UpdateCache {
            checked_at: Some(chrono::Utc::now().to_rfc3339()),
            latest_version: Some("999.0.0".to_string()),
            release_url: None,
            error: None,
        };
        let info = info_from_cache(&cache);
        assert!(info.available);
        assert_eq!(info.latest_version.as_deref(), Some("999.0.0"));
    }

    #[test]
    fn failed_cache_is_not_treated_as_fresh() {
        let now = chrono::Utc::now();
        let cache = UpdateCache {
            checked_at: Some(now.to_rfc3339()),
            latest_version: None,
            release_url: None,
            error: Some("network timeout".to_string()),
        };
        assert!(!cache_fresh_at(&cache, now));
    }

    #[test]
    fn successful_cache_stays_fresh_for_a_day() {
        let now = chrono::Utc::now();
        let cache = UpdateCache {
            checked_at: Some(now.to_rfc3339()),
            latest_version: Some("1.2.3".to_string()),
            release_url: None,
            error: None,
        };
        assert!(cache_fresh_at(&cache, now));
        assert!(cache_fresh_at(&cache, now + chrono::Duration::hours(23)));
        assert!(!cache_fresh_at(&cache, now + chrono::Duration::hours(25)));
    }
}
