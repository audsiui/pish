//! Memory and preset management for the WebUI settings page.
//!
//! Memory writes go through the same locks, budgets, drift guards and backups
//! as the memory tool. Preset writes are validated by `Preset::parse` before
//! touching disk.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::config::Config;
use crate::memory::{self, MemoryTarget};
use crate::paths::PishPaths;
use crate::preset::{Preset, PresetMessage};
use crate::tools::memory_refs::{self, MAX_REF_BYTES};
use crate::tools::memory_refs_manage::{self, MemoryRefManageArgs};
use crate::webui::ops::{self, SettingsError};
use crate::webui::protocol::{
    MemoryFileInfo, MemoryRefDetail, MemoryRefInfo, MemorySnapshot, PresetDetail, PresetInfo,
    PresetMessageInfo, PresetsListResult,
};

fn memory_error(err: memory::MemoryError) -> anyhow::Error {
    anyhow::anyhow!(err.message)
}

pub(crate) fn memory_snapshot(paths: &PishPaths) -> Result<MemorySnapshot> {
    let memory = memory_file_info(paths, MemoryTarget::Memory)?;
    let user = memory_file_info(paths, MemoryTarget::User)?;
    let refs = memory_refs::scan_refs(paths)
        .into_iter()
        .map(|meta| {
            let bytes = std::fs::metadata(&meta.path)
                .map(|metadata| metadata.len())
                .unwrap_or(0);
            MemoryRefInfo {
                name: meta.name,
                description: meta.description,
                bytes,
            }
        })
        .collect();
    Ok(MemorySnapshot {
        memory,
        user,
        refs,
        refs_dir: paths.memory_refs().display().to_string(),
        max_ref_bytes: MAX_REF_BYTES as u64,
    })
}

fn memory_file_info(paths: &PishPaths, target: MemoryTarget) -> Result<MemoryFileInfo> {
    let entries = memory::entries(paths, target).map_err(memory_error)?;
    Ok(MemoryFileInfo {
        target: target.as_str().to_string(),
        filename: target.filename().to_string(),
        path: paths.memories.join(target.filename()).display().to_string(),
        chars: memory::entries_char_count(&entries) as u32,
        limit: target.char_limit() as u32,
        entries,
    })
}

pub(crate) fn memory_save(
    paths: &PishPaths,
    target: &str,
    entries: &[String],
) -> Result<MemorySnapshot> {
    let target = MemoryTarget::parse(target)?;
    memory::replace_entries(paths, target, entries).map_err(memory_error)?;
    memory_snapshot(paths)
}

pub(crate) fn memory_ref_detail(paths: &PishPaths, name: &str) -> Result<MemoryRefDetail> {
    let (meta, body) = memory_refs::read_ref(paths, name)?;
    Ok(MemoryRefDetail {
        name: meta.name,
        description: meta.description,
        content: body,
    })
}

pub(crate) fn memory_ref_save(
    paths: &PishPaths,
    name: &str,
    description: &str,
    content: &str,
) -> Result<MemorySnapshot> {
    let action = if memory_refs::ref_exists(paths, name) {
        "edit"
    } else {
        "create"
    };
    memory_refs_manage::manage(
        paths,
        &MemoryRefManageArgs {
            action: action.to_string(),
            name: name.to_string(),
            description: Some(description.to_string()),
            content: Some(content.to_string()),
            old_string: None,
            new_string: None,
            replace_all: None,
        },
    )?;
    memory_snapshot(paths)
}

pub(crate) fn memory_ref_delete(paths: &PishPaths, name: &str) -> Result<MemorySnapshot> {
    memory_refs_manage::manage(
        paths,
        &MemoryRefManageArgs {
            action: "delete".to_string(),
            name: name.to_string(),
            description: None,
            content: None,
            old_string: None,
            new_string: None,
            replace_all: None,
        },
    )?;
    memory_snapshot(paths)
}

/// The preset configured on disk (what the next start will use), falling back
/// to the running config when config.json cannot be read.
fn configured_preset(paths: &PishPaths, running: &Config) -> String {
    Config::load(paths)
        .map(|config| config.preset)
        .unwrap_or_else(|_| running.preset.clone())
}

pub(crate) fn presets_list(paths: &PishPaths, running: &Config) -> PresetsListResult {
    let active = configured_preset(paths, running);
    let active = active.trim().to_string();
    let presets = crate::preset::names(paths)
        .into_iter()
        .map(|name| match Preset::load(paths, &name) {
            Ok(preset) => PresetInfo {
                message_count: preset.messages.len() as u32,
                chars: preset
                    .messages
                    .iter()
                    .map(|message| {
                        message.content.chars().count()
                            + message
                                .reasoning
                                .as_deref()
                                .map(|reasoning| reasoning.chars().count())
                                .unwrap_or(0)
                    })
                    .sum::<usize>() as u32,
                active: name == active,
                name,
                error: None,
            },
            Err(err) => PresetInfo {
                message_count: 0,
                chars: 0,
                active: name == active,
                name,
                error: Some(format!("{err:#}")),
            },
        })
        .collect();
    PresetsListResult {
        presets,
        active,
        restart_required: ops::restart_required(paths, running),
    }
}

pub(crate) fn preset_detail(paths: &PishPaths, name: &str) -> Result<PresetDetail> {
    let preset = Preset::load(paths, name)?;
    Ok(PresetDetail {
        name: preset.name,
        messages: preset
            .messages
            .into_iter()
            .map(|message| PresetMessageInfo {
                role: message.role,
                content: message.content,
                reasoning: message.reasoning,
            })
            .collect(),
    })
}

pub(crate) fn preset_save(
    paths: &PishPaths,
    running: &Config,
    name: &str,
    messages: &[PresetMessageInfo],
) -> Result<PresetsListResult> {
    let messages = messages
        .iter()
        .map(|message| PresetMessage {
            role: message.role.clone(),
            content: message.content.clone(),
            reasoning: message.reasoning.clone(),
        })
        .collect::<Vec<_>>();
    crate::preset::save(paths, name, &messages)?;
    Ok(presets_list(paths, running))
}

pub(crate) fn preset_delete(
    paths: &PishPaths,
    running: &Config,
    name: &str,
) -> Result<PresetsListResult> {
    let name = name.trim();
    let active = configured_preset(paths, running);
    if !name.is_empty() && name == active.trim() {
        anyhow::bail!("不能删除当前激活的预设 {name}；请先切换或停用预设");
    }
    crate::preset::delete(paths, name)?;
    Ok(presets_list(paths, running))
}

pub(crate) fn preset_activate(
    paths: &PishPaths,
    running: &Config,
    name: &str,
) -> Result<PresetsListResult> {
    let name = name.trim();
    if !name.is_empty() {
        Preset::load(paths, name).with_context(|| format!("无法激活预设 {name}"))?;
    }
    let changes = BTreeMap::from([("preset".to_string(), Value::String(name.to_string()))]);
    ops::update(paths, running, &changes).map_err(|err| match err {
        SettingsError::Invalid(message) => anyhow::anyhow!(message),
        SettingsError::Internal(err) => err,
    })?;
    Ok(presets_list(paths, running))
}
