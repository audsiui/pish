//! Skill usage counters, kept next to the skills themselves so they travel with
//! the library. A hidden dot-file, so the skill scan never mistakes it for a skill.

use std::collections::BTreeMap;
use std::sync::Mutex;

use crate::paths::{self, PishPaths};

#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct UsageEntry {
    #[serde(default)]
    pub(crate) view_count: u64,
    #[serde(default)]
    pub(crate) use_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_used_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) created_by: Option<String>,
}

#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
struct UsageFile {
    #[serde(default)]
    skills: BTreeMap<String, UsageEntry>,
}

/// Read-only snapshot of every skill's usage counters. A missing or malformed
/// usage file degrades to an empty map; display must never fail over accounting.
pub(crate) fn snapshot(paths: &PishPaths) -> BTreeMap<String, UsageEntry> {
    let _guard = USAGE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = usage_path(paths);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return BTreeMap::new();
    };
    serde_json::from_str::<UsageFile>(&text)
        .map(|usage| usage.skills)
        .unwrap_or_default()
}

static USAGE_LOCK: Mutex<()> = Mutex::new(());

fn usage_path(paths: &PishPaths) -> std::path::PathBuf {
    paths.skills.join(".usage.json")
}

/// Record one `skill_view` of `name`. Failures only log: accounting must never
/// change a tool result.
pub fn record_view(paths: &PishPaths, name: &str) {
    update(paths, name, |entry| {
        entry.view_count += 1;
    });
}

/// Record one successful `skill_manage` operation on `name`.
pub fn record_manage(paths: &PishPaths, name: &str, action: &str) {
    update(paths, name, |entry| {
        entry.use_count += 1;
        if action == "create" {
            entry.created_by = Some("agent".to_string());
        }
    });
}

fn update(paths: &PishPaths, name: &str, mutate: impl FnOnce(&mut UsageEntry)) {
    let name = name.trim();
    if name.is_empty() {
        return;
    }
    let _guard = USAGE_LOCK.lock().expect("lock poisoned");
    let path = usage_path(paths);
    let mut usage = match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<UsageFile>(&text) {
            Ok(usage) => usage,
            Err(err) => {
                log::warn!("技能使用统计解析失败，重新开始: {err}");
                UsageFile::default()
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => UsageFile::default(),
        Err(err) => {
            log::warn!("读取技能使用统计失败 {}: {err}", path.display());
            return;
        }
    };
    let entry = usage.skills.entry(name.to_string()).or_default();
    mutate(entry);
    entry.last_used_at =
        Some(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
    match serde_json::to_string_pretty(&usage) {
        Ok(raw) => {
            if let Err(err) = paths::write_private(&path, raw.as_bytes()) {
                log::warn!("写入技能使用统计失败 {}: {err:#}", path.display());
            }
        }
        Err(err) => log::warn!("序列化技能使用统计失败: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn test_paths(root: &std::path::Path) -> PishPaths {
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

    #[test]
    fn usage_counts_views_and_creates() {
        let root = std::env::temp_dir().join(format!("pish-usage-{}", Uuid::new_v4()));
        let paths = test_paths(&root);
        std::fs::create_dir_all(&paths.skills).unwrap();

        record_view(&paths, "alpha");
        record_view(&paths, "alpha");
        record_manage(&paths, "alpha", "create");
        record_manage(&paths, "alpha", "patch");

        let raw = std::fs::read_to_string(usage_path(&paths)).unwrap();
        let usage: UsageFile = serde_json::from_str(&raw).unwrap();
        let entry = &usage.skills["alpha"];
        assert_eq!(entry.view_count, 2);
        assert_eq!(entry.use_count, 2);
        assert_eq!(entry.created_by.as_deref(), Some("agent"));
        assert!(entry.last_used_at.is_some(), "{raw}");
        let _ = std::fs::remove_dir_all(root);
    }
}
