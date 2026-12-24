//! Named conversation presets.
//!
//! A preset is a user-authored JSON array of simulated user/assistant turns.
//! New user sessions replay those turns before the first real user message;
//! the turns are the session's persona.
//!
//! The file shape is deliberately the smallest one that works:
//!
//! ```json
//! [
//!   {"role": "user", "content": "..."},
//!   {"role": "assistant", "content": "..."}
//! ]
//! ```
//!
//! `reasoning` is optional and maps to the provider's replayable
//! `reasoning_content` field. The shipped default omits it because not every
//! OpenAI-compatible endpoint accepts injected assistant reasoning.

use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::config::Config;
use crate::paths::PishPaths;

/// Config value used when no explicit preset was written.
pub const DEFAULT_NAME: &str = "default";
/// A preset is prompt material, not a media attachment. This leaves room for
/// JSON escaping and multi-byte characters at the 200k-char text budget while
/// still catching accidental log-sized files.
pub const MAX_PRESET_BYTES: u64 = 2 * 1024 * 1024;
/// Total characters across all message bodies and reasoning fields.
pub const MAX_TOTAL_CHARS: usize = 200_000;
/// Per-field ceiling, so one runaway turn cannot consume the whole budget.
pub const MAX_FIELD_CHARS: usize = 200_000;
/// Example dialogues longer than this are almost always an imported transcript.
pub const MAX_MESSAGES: usize = 64;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PresetMessage {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preset {
    pub name: String,
    pub messages: Vec<PresetMessage>,
}

impl Preset {
    /// Path for a validated preset name; never accepts `..` or separators.
    pub fn path(paths: &PishPaths, name: &str) -> Result<PathBuf> {
        validate_name(name)?;
        Ok(paths
            .home
            .join("presets")
            .join(format!("{}.json", name.trim())))
    }

    pub fn load(paths: &PishPaths, name: &str) -> Result<Self> {
        let path = Self::path(paths, name)?;
        let metadata = std::fs::metadata(&path)
            .with_context(|| format!("读取预设失败: {}", path.display()))?;
        if metadata.len() > MAX_PRESET_BYTES {
            bail!("预设 {} 超过 {} 字节上限", path.display(), MAX_PRESET_BYTES);
        }
        let raw = std::fs::read_to_string(&path)
            .with_context(|| format!("读取预设失败: {}", path.display()))?;
        Self::parse(name, &raw).with_context(|| format!("预设格式无效: {}", path.display()))
    }

    pub fn parse(name: &str, raw: &str) -> Result<Self> {
        validate_name(name)?;
        let messages: Vec<PresetMessage> = serde_json::from_str(raw)?;
        if messages.is_empty() {
            bail!("messages 不能为空");
        }
        if messages.len() > MAX_MESSAGES {
            bail!("messages 超过 {} 条上限", MAX_MESSAGES);
        }

        let mut total_chars = 0usize;
        let mut expected = "user";
        for (index, message) in messages.iter().enumerate() {
            if message.role != "user" && message.role != "assistant" {
                bail!(
                    "第 {} 条 role 必须是 user 或 assistant，当前为 {:?}",
                    index + 1,
                    message.role
                );
            }
            if message.role != expected {
                bail!(
                    "第 {} 条 role 必须是 {}，以保持 user/assistant 交替",
                    index + 1,
                    expected
                );
            }
            let content = message.content.trim();
            if content.is_empty() {
                bail!("第 {} 条 content 不能为空", index + 1);
            }
            let content_chars = content.chars().count();
            if content_chars > MAX_FIELD_CHARS {
                bail!(
                    "第 {} 条 content 超过 {} 字符上限",
                    index + 1,
                    MAX_FIELD_CHARS
                );
            }
            total_chars = total_chars.saturating_add(content_chars);

            if let Some(reasoning) = message.reasoning.as_deref() {
                let reasoning_chars = reasoning.trim().chars().count();
                if reasoning_chars > MAX_FIELD_CHARS {
                    bail!(
                        "第 {} 条 reasoning 超过 {} 字符上限",
                        index + 1,
                        MAX_FIELD_CHARS
                    );
                }
                if reasoning_chars > 0 && message.role == "user" {
                    bail!(
                        "第 {} 条是 user，reasoning 只能配置在 assistant 消息上",
                        index + 1
                    );
                }
                total_chars = total_chars.saturating_add(reasoning_chars);
            }
            if total_chars > MAX_TOTAL_CHARS {
                bail!("预设总字符数超过 {} 上限", MAX_TOTAL_CHARS);
            }

            expected = if expected == "user" {
                "assistant"
            } else {
                "user"
            };
        }
        if messages.last().map(|message| message.role.as_str()) != Some("assistant") {
            bail!("最后一条必须是 assistant，真实用户消息才能自然接在后面");
        }

        Ok(Self {
            name: name.trim().to_string(),
            messages,
        })
    }
}

/// Names of valid preset JSON files under `presets/`, sorted.
pub fn names(paths: &PishPaths) -> Vec<String> {
    let dir = paths.home.join("presets");
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => {
            log::warn!("读取预设目录失败 {}: {err}", dir.display());
            return Vec::new();
        }
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || path.extension() != Some(std::ffi::OsStr::new("json")) {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if name == name.trim() && validate_name(name).is_ok() {
            names.push(name.to_string());
        }
    }
    names.sort();
    names
}

/// Validate and atomically write a preset file. Validation runs through the
/// same parser as loading, so the editor cannot save a file that would fail
/// to load later.
pub fn save(paths: &PishPaths, name: &str, messages: &[PresetMessage]) -> Result<Preset> {
    let name = name.trim();
    validate_name(name)?;
    let raw = serde_json::to_string_pretty(messages)?;
    let preset = Preset::parse(name, &raw)?;
    let path = Preset::path(paths, name)?;
    crate::paths::write_private(&path, raw.as_bytes())
        .with_context(|| format!("写入预设失败: {}", path.display()))?;
    Ok(preset)
}

pub fn delete(paths: &PishPaths, name: &str) -> Result<()> {
    let path = Preset::path(paths, name)?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => bail!("预设不存在: {name}"),
        Err(err) => Err(err).with_context(|| format!("删除预设失败: {}", path.display())),
    }
}

/// Load the preset named by config. An empty name means "no preset"; a broken
/// or missing file also yields no persona with a warning instead of blocking
/// the whole Telegram surface.
pub fn load_active(paths: &PishPaths, config: &Config) -> Option<Preset> {
    let name = config.preset.trim();
    if name.is_empty() {
        return None;
    }
    match Preset::load(paths, name) {
        Ok(preset) => Some(preset),
        Err(err) => {
            log::warn!("读取预设 {name} 失败，本次不注入人格: {err:#}");
            None
        }
    }
}

pub fn validate_name(name: &str) -> Result<()> {
    let name = name.trim();
    if name.is_empty() {
        bail!("预设名不能为空");
    }
    if name.len() > 64 {
        bail!("预设名超过 64 字符上限");
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    {
        bail!("预设名只能包含 ASCII 字母、数字、- 和 _");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn paths(root: &std::path::Path) -> PishPaths {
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

    fn valid_json() -> &'static str {
        r#"[
          {"role":"user","content":"你好"},
          {"role":"assistant","content":"你好，我是 pish。"}
        ]"#
    }

    #[test]
    fn parses_a_valid_example_dialogue() {
        let preset = Preset::parse("default", valid_json()).unwrap();
        assert_eq!(preset.name, "default");
        assert_eq!(preset.messages.len(), 2);
        assert_eq!(preset.messages[0].role, "user");
        assert_eq!(preset.messages[1].role, "assistant");
    }

    #[test]
    fn enforces_the_200k_char_text_budget() {
        let build = |content_chars: usize| {
            let messages = vec![
                PresetMessage {
                    role: "user".to_string(),
                    content: "x".repeat(content_chars - 1),
                    reasoning: None,
                },
                PresetMessage {
                    role: "assistant".to_string(),
                    content: "y".to_string(),
                    reasoning: None,
                },
            ];
            serde_json::to_string(&messages).unwrap()
        };

        let preset = Preset::parse("big", &build(MAX_TOTAL_CHARS)).unwrap();
        assert_eq!(preset.messages.len(), 2);

        let err = Preset::parse("big", &build(MAX_TOTAL_CHARS + 1)).unwrap_err();
        assert!(err.to_string().contains("200000"), "{err:#}");
    }

    #[test]
    fn rejects_wrong_roles_and_broken_alternation() {
        let err = Preset::parse("default", r#"[{"role":"system","content":"x"}]"#).unwrap_err();
        assert!(err.to_string().contains("role"), "{err:#}");

        let err = Preset::parse(
            "default",
            r#"[
              {"role":"user","content":"a"},
              {"role":"user","content":"b"},
              {"role":"assistant","content":"c"}
            ]"#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("交替"), "{err:#}");
    }

    #[test]
    fn rejects_reasoning_on_user_turns() {
        let err = Preset::parse(
            "default",
            r#"[
              {"role":"user","content":"a","reasoning":"meta"},
              {"role":"assistant","content":"b"}
            ]"#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("reasoning"), "{err:#}");
        assert!(err.to_string().contains("assistant"), "{err:#}");
    }

    #[test]
    fn rejects_a_preset_that_does_not_end_on_an_assistant_turn() {
        let err = Preset::parse(
            "default",
            r#"[
              {"role":"user","content":"a"},
              {"role":"assistant","content":"b"},
              {"role":"user","content":"c"}
            ]"#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("最后一条"), "{err:#}");
    }

    #[test]
    fn rejects_empty_content_and_unknown_fields() {
        let err = Preset::parse(
            "default",
            r#"[{"role":"user","content":"  "},{"role":"assistant","content":"x"}]"#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("content"), "{err:#}");

        let err = Preset::parse("default", r#"[{"role":"user","content":"x","system":"y"}]"#)
            .unwrap_err();
        assert!(err.to_string().contains("unknown field"), "{err:#}");
    }

    #[test]
    fn validates_names_without_path_separators() {
        assert!(validate_name("default").is_ok());
        assert!(validate_name("role-play_1").is_ok());
        assert!(validate_name("../escape").is_err());
        assert!(validate_name("a/b").is_err());
        assert!(validate_name("").is_err());
    }

    #[test]
    fn loads_a_file_from_the_presets_directory() {
        let root = std::env::temp_dir().join(format!("pish-preset-test-{}", Uuid::new_v4()));
        let paths = paths(&root);
        std::fs::create_dir_all(paths.home.join("presets")).unwrap();
        std::fs::write(
            paths.home.join("presets").join("default.json"),
            valid_json(),
        )
        .unwrap();

        let preset = Preset::load(&paths, "default").unwrap();
        assert_eq!(preset.messages.len(), 2);

        let err = Preset::load(&paths, "../default").unwrap_err();
        assert!(err.to_string().contains("预设名"), "{err:#}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn missing_preset_falls_back_instead_of_panicking() {
        let root = std::env::temp_dir().join(format!("pish-preset-missing-{}", Uuid::new_v4()));
        let paths = paths(&root);
        let config = Config {
            preset: "missing".to_string(),
            ..Config::default()
        };
        assert!(load_active(&paths, &config).is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn empty_config_name_means_no_preset() {
        let root = std::env::temp_dir().join(format!("pish-preset-empty-{}", Uuid::new_v4()));
        let paths = paths(&root);
        let mut config = Config::default();
        config.preset.clear();
        assert!(load_active(&paths, &config).is_none());
        let _ = std::fs::remove_dir_all(root);
    }
}
