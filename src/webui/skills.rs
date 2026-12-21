//! Skill library management for the WebUI settings page.
//!
//! Reads reuse the same scanner, frontmatter parser, linked-file discovery and
//! containment checks as the skills tool; writes reuse `skills_manage` so the
//! WebUI and the agent share one validation contract.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::config::Config;
use crate::paths::PishPaths;
use crate::skill_usage::{self, UsageEntry};
use crate::tools::skills::{self as skill_tools, SkillMeta};
use crate::tools::skills_manage;
use crate::webui::ops::{self, SettingsError};
use crate::webui::protocol::{
    SkillCatalogEntry, SkillCatalogResult, SkillDetail, SkillFileContent, SkillFileInfo,
    SkillUsageInfo,
};

/// Maximum characters returned for a single viewed file. Larger files are
/// truncated for display and treated as read-only in the editor.
const MAX_VIEW_CHARS: usize = skill_tools::MAX_SKILL_VIEW_CHARS;

pub(crate) fn catalog(paths: &PishPaths, running: &Config) -> SkillCatalogResult {
    let auto_load = auto_load_names(paths, running);
    let usage = skill_usage::snapshot(paths);
    let skills = skill_tools::scan_skills(paths)
        .into_iter()
        .map(|meta| {
            let key = relative_dir(paths, &meta.dir);
            let (available, unavailable_reason) = availability(&meta);
            SkillCatalogEntry {
                key,
                name: meta.name.clone(),
                dir_name: meta.dir_name.clone(),
                description: meta.description.clone(),
                category: meta.category.clone(),
                path: meta.dir.display().to_string(),
                platforms: meta.platforms.clone(),
                requires_toolsets: meta.requires_toolsets.clone(),
                fallback_for_toolsets: meta.fallback_for_toolsets.clone(),
                requires_tools: meta.requires_tools.clone(),
                fallback_for_tools: meta.fallback_for_tools.clone(),
                available,
                unavailable_reason,
                auto_load: auto_load.iter().any(|name| name == &meta.name),
                usage: usage_info(usage.get(&meta.name)),
            }
        })
        .collect();
    SkillCatalogResult { skills }
}

pub(crate) fn detail(paths: &PishPaths, running: &Config, name: &str) -> Result<SkillDetail> {
    let meta = skill_tools::resolve_skill(paths, name)?;
    let key = relative_dir(paths, &meta.dir);
    let content = read_skill_md(&meta.dir)?;
    let chars = content.chars().count() as u32;
    let files = file_list(&meta.dir);
    let auto_load = auto_load_names(paths, running);
    let usage = skill_usage::snapshot(paths);
    let (available, unavailable_reason) = availability(&meta);
    Ok(SkillDetail {
        key: key.clone(),
        name: meta.name.clone(),
        dir_name: meta.dir_name.clone(),
        description: meta.description.clone(),
        category: meta.category.clone(),
        path: meta.dir.display().to_string(),
        platforms: meta.platforms.clone(),
        requires_toolsets: meta.requires_toolsets.clone(),
        fallback_for_toolsets: meta.fallback_for_toolsets.clone(),
        requires_tools: meta.requires_tools.clone(),
        fallback_for_tools: meta.fallback_for_tools.clone(),
        available,
        unavailable_reason,
        auto_load: auto_load.iter().any(|item| item == &meta.name),
        usage: usage_info(usage.get(&meta.name)),
        content,
        chars,
        files,
    })
}

pub(crate) fn file(paths: &PishPaths, name: &str, file_path: &str) -> Result<SkillFileContent> {
    let meta = skill_tools::resolve_skill(paths, name)?;
    let file_path = file_path.trim();
    if file_path.is_empty() {
        bail!("文件路径不能为空");
    }
    if file_path == "SKILL.md" {
        let content = read_skill_md(&meta.dir)?;
        let bytes = content.len() as u64;
        let (content, truncated) = truncate_chars(content, MAX_VIEW_CHARS);
        return Ok(SkillFileContent {
            file_path: "SKILL.md".to_string(),
            content,
            bytes,
            binary: false,
            truncated,
        });
    }
    let target = skills_manage::target_file(&meta.dir, file_path)?;
    if !target.is_file() {
        bail!("技能文件不存在: {file_path}");
    }
    let metadata = std::fs::metadata(&target)
        .with_context(|| format!("读取技能文件失败: {}", target.display()))?;
    if metadata.len() > skill_tools::MAX_SKILL_BYTES as u64 {
        bail!("技能文件超过 {} 字节", skill_tools::MAX_SKILL_BYTES);
    }
    let raw = std::fs::read(&target)
        .with_context(|| format!("读取技能文件失败: {}", target.display()))?;
    let bytes = raw.len() as u64;
    match String::from_utf8(raw) {
        Ok(text) => {
            let (content, truncated) = truncate_chars(text, MAX_VIEW_CHARS);
            Ok(SkillFileContent {
                file_path: file_path.replace('\\', "/"),
                content,
                bytes,
                binary: false,
                truncated,
            })
        }
        Err(_) => Ok(SkillFileContent {
            file_path: file_path.replace('\\', "/"),
            content: String::new(),
            bytes,
            binary: true,
            truncated: false,
        }),
    }
}

pub(crate) fn save(
    paths: &PishPaths,
    running: &Config,
    name: &str,
    file_path: Option<&str>,
    content: &str,
) -> Result<SkillDetail> {
    let trimmed = file_path.map(str::trim).unwrap_or("");
    if trimmed.is_empty() || trimmed == "SKILL.md" {
        skills_manage::edit_skill(paths, name, content)?;
    } else {
        skills_manage::write_skill_file(paths, name, trimmed, content)?;
    }
    detail(paths, running, name)
}

pub(crate) fn create(
    paths: &PishPaths,
    running: &Config,
    name: &str,
    category: Option<&str>,
    content: &str,
) -> Result<SkillDetail> {
    let dir = skills_manage::create_skill(paths, name, category, content)?;
    let key = relative_dir(paths, &dir);
    detail(paths, running, &key)
}

pub(crate) fn delete(paths: &PishPaths, running: &Config, name: &str) -> Result<()> {
    let meta = skill_tools::resolve_skill(paths, name)?;
    let key = relative_dir(paths, &meta.dir);
    skills_manage::delete_skill(paths, &key)?;
    // Drop the removed skill from auto_load so config.json never points at a
    // skill that no longer exists. Best effort: deletion already succeeded.
    let current = auto_load_names(paths, running);
    let remaining = current
        .iter()
        .filter(|item| *item != &meta.name && *item != &key)
        .cloned()
        .collect::<Vec<_>>();
    if remaining.len() != current.len() {
        let changes =
            BTreeMap::from([("skills.auto_load".to_string(), serde_json::json!(remaining))]);
        if let Err(err) = ops::update(paths, running, &changes) {
            let message = match err {
                SettingsError::Invalid(message) => message,
                SettingsError::Internal(err) => format!("{err:#}"),
            };
            log::warn!("清理已删除技能的自动加载配置失败: {message}");
        }
    }
    Ok(())
}

fn read_skill_md(dir: &Path) -> Result<String> {
    let path = dir.join("SKILL.md");
    let metadata = std::fs::metadata(&path)
        .with_context(|| format!("读取技能文件失败: {}", path.display()))?;
    if metadata.len() > skill_tools::MAX_SKILL_BYTES as u64 {
        bail!("技能文件超过 {} 字节", skill_tools::MAX_SKILL_BYTES);
    }
    std::fs::read_to_string(&path).with_context(|| format!("读取技能文件失败: {}", path.display()))
}

fn file_list(dir: &Path) -> Vec<SkillFileInfo> {
    let mut files = Vec::new();
    for (group, paths) in skill_tools::linked_files_capped(dir).0 {
        for relative in paths {
            let bytes = std::fs::metadata(dir.join(&relative))
                .map(|metadata| metadata.len())
                .unwrap_or(0);
            files.push(SkillFileInfo {
                path: relative,
                group: group.clone(),
                bytes,
            });
        }
    }
    files
}

fn auto_load_names(paths: &PishPaths, running: &Config) -> Vec<String> {
    Config::load(paths)
        .map(|config| config.skills.auto_load)
        .unwrap_or_else(|_| running.skills.auto_load.clone())
}

fn usage_info(entry: Option<&UsageEntry>) -> SkillUsageInfo {
    match entry {
        Some(entry) => SkillUsageInfo {
            view_count: entry.view_count,
            use_count: entry.use_count,
            last_used_at: entry.last_used_at.clone(),
            created_by: entry.created_by.clone(),
        },
        None => SkillUsageInfo::default(),
    }
}

fn availability(meta: &SkillMeta) -> (bool, Option<String>) {
    if !skill_tools::platform_supported(meta) {
        let wanted = if meta.platforms.is_empty() {
            String::new()
        } else {
            meta.platforms.join(" / ")
        };
        return (
            false,
            Some(format!(
                "仅支持平台：{wanted}（当前 {}）",
                std::env::consts::OS
            )),
        );
    }
    if !skill_tools::conditions_allow(meta, None) {
        let known = crate::tools::toolsets::names()
            .into_iter()
            .collect::<HashSet<_>>();
        let missing = meta
            .requires_toolsets
            .iter()
            .filter(|toolset| !known.contains(toolset.as_str()))
            .map(String::as_str)
            .collect::<Vec<_>>();
        if !missing.is_empty() {
            return (
                false,
                Some(format!("需要未启用的工具集：{}", missing.join("、"))),
            );
        }
        let mut fallback = meta
            .fallback_for_toolsets
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        fallback.extend(meta.fallback_for_tools.iter().map(String::as_str));
        if !fallback.is_empty() {
            return (
                false,
                Some(format!("回退技能：启用 {} 时不加载", fallback.join("、"))),
            );
        }
        return (false, Some("当前会话条件不满足".to_string()));
    }
    (true, None)
}

fn relative_dir(paths: &PishPaths, dir: &Path) -> String {
    dir.strip_prefix(&paths.skills)
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| dir.to_string_lossy().replace('\\', "/"))
}

fn truncate_chars(text: String, max: usize) -> (String, bool) {
    if text.chars().count() <= max {
        return (text, false);
    }
    let cut = text
        .char_indices()
        .nth(max)
        .map(|(index, _)| index)
        .unwrap_or(text.len());
    (text[..cut].to_string(), true)
}
