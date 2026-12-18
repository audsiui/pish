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
use crate::memory_bank::MemoryBank;
use crate::paths::PishPaths;
use crate::preset::{Preset, PresetMessage};
use crate::webui::ops::{self, SettingsError};
use crate::webui::protocol::{
    MemoryEntryDetail, MemoryEntryInfo, MemoryFileInfo, MemorySnapshot, PresetDetail, PresetInfo,
    PresetMessageInfo, PresetsListResult,
};

fn memory_error(err: memory::MemoryError) -> anyhow::Error {
    anyhow::anyhow!(err.message)
}

fn unix_to_iso(timestamp: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(timestamp, 0)
        .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_default()
}

pub(crate) async fn memory_snapshot(
    bank: &MemoryBank,
    paths: &PishPaths,
    embedding_enabled: bool,
) -> Result<MemorySnapshot> {
    let memory = memory_file_info(paths, MemoryTarget::Memory)?;
    let user = memory_file_info(paths, MemoryTarget::User)?;
    let entries = bank
        .list()
        .await?
        .into_iter()
        .map(|entry| MemoryEntryInfo {
            name: entry.name,
            description: entry.description,
            bytes: entry.bytes,
            updated_at: unix_to_iso(entry.updated_at),
        })
        .collect();
    Ok(MemorySnapshot {
        memory,
        user,
        entries,
        db_path: bank.db_path().display().to_string(),
        embedding_enabled,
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

pub(crate) async fn memory_save(
    bank: &MemoryBank,
    paths: &PishPaths,
    embedding_enabled: bool,
    target: &str,
    entries: &[String],
) -> Result<MemorySnapshot> {
    let target = MemoryTarget::parse(target)?;
    memory::replace_entries(paths, target, entries).map_err(memory_error)?;
    log::info!(
        "WebUI 保存记忆: 目标={} 条目数={}",
        target.as_str(),
        entries.len()
    );
    memory_snapshot(bank, paths, embedding_enabled).await
}

pub(crate) async fn memory_entry_detail(
    bank: &MemoryBank,
    name: &str,
) -> Result<MemoryEntryDetail> {
    let entry = bank
        .get(name)
        .await?
        .with_context(|| format!("记忆条目不存在: {}", name.trim()))?;
    Ok(MemoryEntryDetail {
        name: entry.name,
        description: entry.description,
        content: entry.content,
        updated_at: unix_to_iso(entry.updated_at),
    })
}

pub(crate) async fn memory_entry_save(
    bank: &MemoryBank,
    name: &str,
    description: &str,
    content: &str,
) -> Result<()> {
    if bank.exists(name).await {
        bank.edit(name, Some(description), content).await?;
        log::info!("WebUI 编辑记忆条目: 名称={name}");
    } else {
        bank.create(name, description, content, None).await?;
        log::info!("WebUI 创建记忆条目: 名称={name}");
    }
    Ok(())
}

pub(crate) async fn memory_entry_delete(bank: &MemoryBank, name: &str) -> Result<()> {
    bank.delete(name).await?;
    log::info!("WebUI 删除记忆条目: 名称={name}");
    Ok(())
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
