use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use super::{ToolRuntime, parse_args, result_json};
use crate::paths::PishPaths;
use crate::session::Session;

/// One limit for every skill file: a CJK or emoji body of 100k *characters*
/// is far more than 100k bytes, so a byte cap that low truncated real skills.
/// `MAX_SKILL_CONTENT_CHARS * 4` must stay below this value.
pub(crate) const MAX_SKILL_BYTES: usize = 1_048_576;
/// Prompt-injected skill bodies and one `skill_view` page are capped
/// separately from the on-disk file limit: a large reference is legitimate,
/// but it must not arrive as one unbounded prompt or tool result.
pub(crate) const MAX_SKILL_PROMPT_CHARS: usize = 100_000;
pub(crate) const MAX_SKILL_VIEW_CHARS: usize = MAX_SKILL_PROMPT_CHARS;
const LINKED_GROUP_LIMIT: usize = 100;
const LINKED_TOTAL_LIMIT: usize = 200;
/// Default description budget for the skills index (`skills.index_desc_limit`).
pub const DEFAULT_DESC_LIMIT: usize = 60;
const EXCLUDED_DIRS: [&str; 4] = ["references", "templates", "assets", "scripts"];
const MAX_SCAN_DEPTH: usize = 6;
/// (subdirectory, extensions, recursive) — order is the linked_files key order.
const LINKED_SPECS: [(&str, &[&str], bool); 4] = [
    ("references", &["md"], false),
    (
        "templates",
        &["md", "py", "yaml", "yml", "json", "tex", "sh"],
        true,
    ),
    ("assets", &[], true),
    ("scripts", &["py", "sh", "bash", "js", "ts", "rb"], false),
];

/// One discovered skill directory.
#[derive(Debug, Clone)]
pub struct SkillMeta {
    pub name: String,
    pub dir_name: String,
    pub description: String,
    pub category: String,
    pub dir: PathBuf,
    pub platforms: Vec<String>,
    pub requires_toolsets: Vec<String>,
    pub fallback_for_toolsets: Vec<String>,
    pub requires_tools: Vec<String>,
    pub fallback_for_tools: Vec<String>,
}

/// Parsed `SKILL.md` frontmatter. Condition lists may live either at the top
/// level or under `metadata.hermes`.
#[derive(Debug, Default, Clone)]
pub struct SkillFront {
    pub name: Option<String>,
    pub description: Option<String>,
    pub platforms: Vec<String>,
    pub requires_toolsets: Vec<String>,
    pub fallback_for_toolsets: Vec<String>,
    pub requires_tools: Vec<String>,
    pub fallback_for_tools: Vec<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SkillViewArgs {
    /// Skill name, or `category/name` when the name alone is ambiguous.
    pub name: String,
    /// Optional linked file path inside the skill directory; defaults to
    /// SKILL.md. Must stay within the skill directory.
    #[serde(default)]
    pub file_path: Option<String>,
    /// Character offset to start reading from (default 0; clamped to the content
    /// length).
    #[serde(default)]
    pub offset: Option<usize>,
    /// Maximum characters to return (default and max 100,000; clamped 1-100,000).
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SkillsListArgs {
    /// Optional category prefix, e.g. `devops` (matches `devops` and nested
    /// categories such as `devops/ci`).
    #[serde(default)]
    pub category: Option<String>,
}

pub async fn skill_view(runtime: &ToolRuntime, args: Value) -> String {
    result_json(skill_inner(runtime, args))
}

fn skill_inner(runtime: &ToolRuntime, args: Value) -> Result<Value> {
    let args: SkillViewArgs = parse_args(args).map_err(anyhow::Error::msg)?;
    let meta = resolve_skill(&runtime.paths, &args.name)?;
    let full = read_skill(&runtime.paths, &args.name, args.file_path.as_deref())?;
    crate::skill_usage::record_view(&runtime.paths, &meta.name);
    let (content, total_chars, offset, returned_chars, truncated, next_offset) =
        paginate_skill_content(&full, args.offset, args.limit);
    let (linked_files, linked_files_truncated) = linked_files_capped(&meta.dir);
    Ok(json!({
        "name": meta.name,
        "description": meta.description,
        "category": meta.category,
        "path": relative_dir(&runtime.paths, &meta.dir),
        "content": content,
        "total_chars": total_chars,
        "offset": offset,
        "returned_chars": returned_chars,
        "truncated": truncated,
        "next_offset": next_offset,
        "linked_files": linked_files,
        "linked_files_truncated": linked_files_truncated,
    }))
}

fn char_byte_index(content: &str, char_offset: usize) -> usize {
    content
        .char_indices()
        .nth(char_offset)
        .map(|(index, _)| index)
        .unwrap_or(content.len())
}

/// Slice `content` by character offsets, bounded by [`MAX_SKILL_VIEW_CHARS`].
/// Returns `(slice, total_chars, offset, returned_chars, truncated, next_offset)`.
pub(crate) fn paginate_skill_content(
    content: &str,
    offset: Option<usize>,
    limit: Option<usize>,
) -> (String, usize, usize, usize, bool, Option<usize>) {
    let total_chars = content.chars().count();
    let offset = offset.unwrap_or(0).min(total_chars);
    let limit = limit
        .unwrap_or(MAX_SKILL_VIEW_CHARS)
        .clamp(1, MAX_SKILL_VIEW_CHARS);
    let take = limit.min(total_chars.saturating_sub(offset));
    let start = char_byte_index(content, offset);
    let end = char_byte_index(content, offset + take);
    let truncated = offset + take < total_chars;
    let next_offset = truncated.then_some(offset + take);
    (
        content[start..end].to_string(),
        total_chars,
        offset,
        take,
        truncated,
        next_offset,
    )
}

pub async fn skills_list(runtime: &ToolRuntime, args: Value) -> String {
    result_json(skills_list_inner(runtime, args))
}

fn skills_list_inner(runtime: &ToolRuntime, args: Value) -> Result<Value> {
    let args: SkillsListArgs = parse_args(args).map_err(anyhow::Error::msg)?;
    let skills = filtered_skills(&runtime.paths, runtime.session.toolsets().as_deref())
        .into_iter()
        .filter(|meta| match args.category.as_deref().map(str::trim) {
            Some(requested) if !requested.is_empty() => {
                meta.category == requested || meta.category.starts_with(&format!("{requested}/"))
            }
            _ => true,
        })
        .map(|meta| {
            json!({
                "name": meta.name,
                "description": meta.description,
                "category": meta.category,
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({ "skills": skills }))
}

/// Read a skill for prompt injection, truncating to [`MAX_SKILL_PROMPT_CHARS`].
///
/// The on-disk limit stays wider so `skill_view` can page through large
/// references; a prompt block cannot be paged, so it gets a bounded prefix.
pub(crate) fn read_skill_for_prompt(
    paths: &PishPaths,
    name: &str,
    file: Option<&str>,
) -> Result<String> {
    let mut content = read_skill(paths, name, file)?;
    let chars = content.chars().count();
    if chars > MAX_SKILL_PROMPT_CHARS {
        let cut = content
            .char_indices()
            .nth(MAX_SKILL_PROMPT_CHARS)
            .map(|(index, _)| index)
            .unwrap_or(content.len());
        content.truncate(cut);
        let file = file.map(str::trim).filter(|value| !value.is_empty());
        let call = match file {
            Some(file) => format!(
                "skill_view(name={name:?}, file_path={file:?}, offset={MAX_SKILL_PROMPT_CHARS})"
            ),
            None => format!("skill_view(name={name:?}, offset={MAX_SKILL_PROMPT_CHARS})"),
        };
        content.push_str(&format!(
            "\n\n[skill truncated: {} characters omitted; read the rest with {call}]",
            chars - MAX_SKILL_PROMPT_CHARS
        ));
    }
    Ok(content)
}

/// Read a skill's SKILL.md (or a linked file) by name. Platform gating applies
/// here so every caller — the tool, Telegram and cron — shares it.
pub fn read_skill(paths: &PishPaths, name: &str, file: Option<&str>) -> Result<String> {
    let meta = resolve_skill(paths, name)?;
    if !platform_supported(&meta) {
        bail!("Skill '{}' is not supported on this platform.", meta.name);
    }
    read_skill_file(&meta.dir, file)
}

pub(crate) fn read_skill_file(base: &Path, file: Option<&str>) -> Result<String> {
    let relative = file.map(str::trim).filter(|value| !value.is_empty());
    let relative = relative.unwrap_or("SKILL.md");
    let relative_path = Path::new(relative);
    if relative_path.is_absolute()
        || relative_path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        bail!("技能文件路径不能跳出技能目录");
    }

    let base = base
        .canonicalize()
        .with_context(|| format!("技能目录不存在: {}", base.display()))?;
    let path = base.join(relative_path);
    let path = path
        .canonicalize()
        .with_context(|| format!("技能文件不存在: {}", path.display()))?;
    if !path.starts_with(&base) {
        bail!("技能文件路径不能跳出技能目录");
    }
    let metadata = std::fs::metadata(&path)?;
    if metadata.len() > MAX_SKILL_BYTES as u64 {
        bail!("技能文件超过 {} 字节", MAX_SKILL_BYTES);
    }
    std::fs::read_to_string(&path).with_context(|| format!("读取技能失败: {}", path.display()))
}

/// Every skill directory under `paths.skills`, sorted by (category, name).
pub fn scan_skills(paths: &PishPaths) -> Vec<SkillMeta> {
    let mut builder = ignore::WalkBuilder::new(&paths.skills);
    builder
        .hidden(true)
        .follow_links(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .max_depth(Some(MAX_SCAN_DEPTH));
    builder.filter_entry(|entry| {
        !EXCLUDED_DIRS
            .iter()
            .any(|excluded| entry.file_name().to_string_lossy() == *excluded)
    });

    let mut skills = Vec::new();
    for entry in builder.build().flatten() {
        if !entry.file_type().is_some_and(|kind| kind.is_file()) || entry.file_name() != "SKILL.md"
        {
            continue;
        }
        let path = entry.path();
        let Some(dir) = path.parent() else {
            continue;
        };
        if dir == paths.skills {
            continue;
        }
        let dir_name = dir
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        if dir_name.is_empty() {
            continue;
        }
        let front = read_front(dir).unwrap_or_default();
        skills.push(SkillMeta {
            name: front
                .name
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| dir_name.clone()),
            dir_name,
            description: front.description.unwrap_or_default(),
            category: category_of(paths, dir),
            dir: dir.to_path_buf(),
            platforms: front.platforms,
            requires_toolsets: front.requires_toolsets,
            fallback_for_toolsets: front.fallback_for_toolsets,
            requires_tools: front.requires_tools,
            fallback_for_tools: front.fallback_for_tools,
        });
    }
    skills.sort_by(|left, right| {
        left.category
            .cmp(&right.category)
            .then(left.name.cmp(&right.name))
    });
    skills
}

/// Skills usable in this session: platform matches and every toolset condition holds.
pub fn filtered_skills(paths: &PishPaths, toolsets: Option<&[String]>) -> Vec<SkillMeta> {
    scan_skills(paths)
        .into_iter()
        .filter(|meta| platform_supported(meta) && conditions_allow(meta, toolsets))
        .collect()
}

pub fn skill_names(paths: &PishPaths) -> Vec<String> {
    scan_skills(paths)
        .into_iter()
        .map(|meta| meta.name)
        .collect()
}

/// Resolve a skill by name, or by `category/dir_name` for ambiguous names.
pub fn resolve_skill(paths: &PishPaths, name: &str) -> Result<SkillMeta> {
    let name = name.trim();
    if name.is_empty() {
        bail!("技能名不能为空");
    }
    let all = scan_skills(paths);
    let matches = match name.rsplit_once('/') {
        Some((category, dir_name)) => all
            .into_iter()
            .filter(|meta| meta.category == category && meta.dir_name == dir_name)
            .collect::<Vec<_>>(),
        None => all
            .into_iter()
            .filter(|meta| meta.name == name || meta.dir_name == name)
            .collect::<Vec<_>>(),
    };
    match matches.as_slice() {
        [] => bail!("技能不存在: {name}"),
        [only] => Ok(only.clone()),
        _ => bail!("技能名有歧义: {name}"),
    }
}

/// Skill names listed in a `<available_skills>` index block.
pub fn names_in_prompt(prompt: &str) -> HashSet<String> {
    const OPEN: &str = "<available_skills>";
    const CLOSE: &str = "</available_skills>";
    let Some(start) = prompt.find(OPEN) else {
        return HashSet::new();
    };
    let rest = &prompt[start + OPEN.len()..];
    let Some(end) = rest.find(CLOSE) else {
        return HashSet::new();
    };
    let mut names = HashSet::new();
    for line in rest[..end].lines() {
        let Some(row) = line.trim().strip_prefix("- ") else {
            continue;
        };
        let name = row.split_once(": ").map(|(name, _)| name).unwrap_or(row);
        let name = name.trim();
        if !name.is_empty() {
            names.insert(name.to_string());
        }
    }
    names
}

/// Note appended to the next request when skills changed after the system
/// prompt was built. Emits at most once per change set.
pub fn index_delta_note(session: &Session, paths: &PishPaths) -> Option<String> {
    let current_skills = filtered_skills(paths, session.toolsets().as_deref());
    let current: HashSet<String> = current_skills
        .iter()
        .map(|meta| meta.name.clone())
        .collect();
    let baseline = match session.skills_baseline() {
        Some(baseline) => baseline,
        None => {
            session.set_skills_baseline(names_in_prompt(&session.system_prompt()));
            return None;
        }
    };
    if baseline == current {
        return None;
    }
    session.set_skills_baseline(current.clone());

    let mut added = current_skills
        .iter()
        .filter(|meta| !baseline.contains(&meta.name))
        .collect::<Vec<_>>();
    added.sort_by(|left, right| {
        left.category
            .cmp(&right.category)
            .then(left.name.cmp(&right.name))
    });
    let mut removed = baseline
        .iter()
        .filter(|name| !current.contains(*name))
        .cloned()
        .collect::<Vec<_>>();
    removed.sort();
    if added.is_empty() && removed.is_empty() {
        return None;
    }

    let mut note = String::from(
        "[System: The skills available in this conversation changed after its system prompt was built.",
    );
    if !added.is_empty() {
        note.push_str(
            "\nNow available (load with skill_view(name) when relevant, like the skills listed in the system prompt):\n",
        );
        for meta in added {
            let description = clip_skill_description(&meta.description, DEFAULT_DESC_LIMIT);
            if description.is_empty() {
                note.push_str(&format!("    - {}\n", meta.name));
            } else {
                note.push_str(&format!("    - {}: {}\n", meta.name, description));
            }
        }
    }
    if !removed.is_empty() {
        note.push_str(&format!("\nNo longer available: {}.", removed.join(", ")));
    }
    let note = format!("{}]", note.trim_end());
    Some(note)
}

/// Fit `desc` to `limit` chars, cutting at a word boundary so the index never
/// shows half a word.
pub fn clip_skill_description(desc: &str, limit: usize) -> String {
    let desc = desc.trim();
    let limit = limit.max(8);
    if desc.chars().count() <= limit {
        return desc.to_string();
    }
    let head: String = desc.chars().take(limit - 2).collect();
    match head.char_indices().rev().find(|(_, ch)| ch.is_whitespace()) {
        Some((index, _)) if index > 0 => {
            let clipped = head[..index].trim_end_matches(|ch: char| {
                ch.is_whitespace()
                    || matches!(
                        ch,
                        '.' | ',' | ';' | ':' | '-' | '\u{2013}' | '\u{2014}' | '(' | '/'
                    )
            });
            format!("{clipped}...")
        }
        _ => {
            let truncated: String = desc.chars().take(limit - 3).collect();
            format!("{truncated}...")
        }
    }
}

/// Files shipped next to SKILL.md, grouped by kind, as skill-relative paths.
/// The second value reports whether any group or the total hit a display cap
/// and was shortened.
pub(crate) fn linked_files_capped(base: &Path) -> (BTreeMap<String, Vec<String>>, bool) {
    let mut groups = BTreeMap::new();
    let mut total = 0usize;
    let mut truncated = false;
    for (group, extensions, recursive) in LINKED_SPECS {
        let dir = base.join(group);
        if total >= LINKED_TOTAL_LIMIT {
            if dir.is_dir() {
                let mut probe = Vec::new();
                collect_linked(base, &dir, extensions, recursive, &mut probe, 1);
                if !probe.is_empty() {
                    truncated = true;
                }
            }
            break;
        }
        if !dir.is_dir() {
            continue;
        }
        let cap = LINKED_GROUP_LIMIT.min(LINKED_TOTAL_LIMIT - total);
        let mut files = Vec::new();
        collect_linked(base, &dir, extensions, recursive, &mut files, cap + 1);
        files.sort();
        if files.len() > cap {
            files.truncate(cap);
            truncated = true;
        }
        if files.is_empty() {
            continue;
        }
        total += files.len();
        groups.insert(group.to_string(), files);
    }
    (groups, truncated)
}

fn collect_linked(
    base: &Path,
    dir: &Path,
    extensions: &[&str],
    recursive: bool,
    files: &mut Vec<String>,
    limit: usize,
) {
    if files.len() >= limit {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries = entries.flatten().collect::<Vec<_>>();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        if files.len() >= limit {
            return;
        }
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if recursive {
                collect_linked(base, &path, extensions, recursive, files, limit);
            }
            continue;
        }
        if !extensions.is_empty() {
            let matches = path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| {
                    extensions
                        .iter()
                        .any(|wanted| wanted.eq_ignore_ascii_case(extension))
                });
            if !matches {
                continue;
            }
        }
        let Ok(relative) = path.strip_prefix(base) else {
            continue;
        };
        files.push(relative.to_string_lossy().replace('\\', "/"));
    }
}

#[derive(Clone)]
struct CachedFront {
    modified: Option<std::time::SystemTime>,
    len: u64,
    front: SkillFront,
}

static FRONT_CACHE: LazyLock<Mutex<HashMap<PathBuf, CachedFront>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn read_front(dir: &Path) -> Option<SkillFront> {
    let path = dir.join("SKILL.md");
    let metadata = std::fs::metadata(&path).ok()?;
    if metadata.len() > MAX_SKILL_BYTES as u64 {
        return None;
    }
    let modified = metadata.modified().ok();
    let len = metadata.len();
    if modified.is_some() {
        let cache = FRONT_CACHE.lock().expect("lock poisoned");
        if let Some(cached) = cache.get(&path)
            && cached.modified == modified
            && cached.len == len
        {
            return Some(cached.front.clone());
        }
    }
    let text = std::fs::read_to_string(&path).ok()?;
    let front = parse_frontmatter(&text);
    if modified.is_some() {
        FRONT_CACHE.lock().expect("lock poisoned").insert(
            path,
            CachedFront {
                modified,
                len,
                front: front.clone(),
            },
        );
    }
    Some(front)
}

fn category_of(paths: &PishPaths, dir: &Path) -> String {
    let Ok(relative) = dir.strip_prefix(&paths.skills) else {
        return "general".to_string();
    };
    let mut parts = relative
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_string_lossy().to_string()),
            _ => None,
        })
        .collect::<Vec<_>>();
    parts.pop();
    if parts.is_empty() {
        "general".to_string()
    } else {
        parts.join("/")
    }
}

pub(crate) fn platform_supported(meta: &SkillMeta) -> bool {
    meta.platforms.is_empty()
        || meta
            .platforms
            .iter()
            .any(|platform| platform.eq_ignore_ascii_case(std::env::consts::OS))
}

pub(crate) fn conditions_allow(meta: &SkillMeta, toolsets: Option<&[String]>) -> bool {
    let selected: HashSet<&str> = match toolsets {
        None => crate::tools::toolsets::names().into_iter().collect(),
        Some(list) => list.iter().map(String::as_str).collect(),
    };
    if !meta
        .requires_toolsets
        .iter()
        .all(|name| selected.contains(name.as_str()))
    {
        return false;
    }
    if meta
        .fallback_for_toolsets
        .iter()
        .any(|name| selected.contains(name.as_str()))
    {
        return false;
    }
    if !meta
        .requires_tools
        .iter()
        .all(|tool| crate::tools::toolsets::allows(toolsets, tool))
    {
        return false;
    }
    if meta
        .fallback_for_tools
        .iter()
        .any(|tool| crate::tools::toolsets::allows(toolsets, tool))
    {
        return false;
    }
    true
}

fn relative_dir(paths: &PishPaths, dir: &Path) -> String {
    dir.strip_prefix(&paths.skills)
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| dir.to_string_lossy().replace('\\', "/"))
}

/// Parse YAML frontmatter into name, description and toolset conditions.
/// Malformed YAML falls back to simple `key: value` lines.
pub fn parse_frontmatter(text: &str) -> SkillFront {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    if lines.next().map(str::trim) == Some("---") {
        let mut yaml = String::new();
        let mut closed = false;
        for line in lines {
            if line.trim() == "---" {
                closed = true;
                break;
            }
            yaml.push_str(line);
            yaml.push('\n');
        }
        if closed
            && let Ok(value) = serde_yaml::from_str::<serde_yaml::Value>(&yaml)
            && let Some(mapping) = value.as_mapping()
        {
            return SkillFront {
                name: mapping_str(mapping, "name"),
                description: mapping_str(mapping, "description"),
                platforms: mapping_list(mapping, "platforms"),
                requires_toolsets: mapping_list(mapping, "requires_toolsets"),
                fallback_for_toolsets: mapping_list(mapping, "fallback_for_toolsets"),
                requires_tools: mapping_list(mapping, "requires_tools"),
                fallback_for_tools: mapping_list(mapping, "fallback_for_tools"),
            };
        }
    }

    // Tolerant fallback for malformed YAML or legacy `name: ...` files.
    let mut front = SkillFront::default();
    for line in text.lines().take(20) {
        if let Some(value) = line.strip_prefix("name:") {
            front.name = Some(value.trim().trim_matches('"').to_string());
        } else if let Some(value) = line.strip_prefix("description:") {
            front.description = Some(value.trim().trim_matches('"').to_string());
        }
    }
    front
}

fn mapping_str(mapping: &serde_yaml::Mapping, key: &str) -> Option<String> {
    mapping
        .get(serde_yaml::Value::String(key.to_string()))
        .and_then(serde_yaml::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
}

fn mapping_list(mapping: &serde_yaml::Mapping, key: &str) -> Vec<String> {
    let top = mapping.get(serde_yaml::Value::String(key.to_string()));
    let nested = mapping
        .get(serde_yaml::Value::String("metadata".to_string()))
        .and_then(serde_yaml::Value::as_mapping)
        .and_then(|metadata| metadata.get(serde_yaml::Value::String("hermes".to_string())))
        .and_then(serde_yaml::Value::as_mapping)
        .and_then(|hermes| hermes.get(serde_yaml::Value::String(key.to_string())));
    let Some(value) = top.or(nested) else {
        return Vec::new();
    };
    let values: Vec<&serde_yaml::Value> = match value {
        serde_yaml::Value::Sequence(items) => items.iter().collect(),
        other => vec![other],
    };
    values
        .into_iter()
        .filter_map(serde_yaml::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn test_paths(root: &Path) -> PishPaths {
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

    fn write_skill(paths: &PishPaths, relative: &str, frontmatter: &str) {
        let dir = paths.skills.join(relative);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\n{frontmatter}\n---\nbody"),
        )
        .unwrap();
    }

    #[test]
    fn skills_list_returns_metadata() {
        let root = std::env::temp_dir().join(format!("pish-skill-list-{}", Uuid::new_v4()));
        let skills = test_paths(&root);
        write_skill(
            &skills,
            "alpha",
            "name: alpha-skill\ndescription: does alpha",
        );

        let metas = scan_skills(&skills);
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].name, "alpha-skill");
        assert_eq!(metas[0].description, "does alpha");
        assert_eq!(metas[0].category, "general");
        assert_eq!(skill_names(&skills), vec!["alpha-skill".to_string()]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn prompt_skill_read_truncates_at_the_prompt_budget() {
        let root = std::env::temp_dir().join(format!("pish-skill-prompt-{}", Uuid::new_v4()));
        let skills = test_paths(&root);
        let dir = skills.skills.join("huge");
        std::fs::create_dir_all(&dir).unwrap();
        let body = "字".repeat(MAX_SKILL_PROMPT_CHARS + 10);
        let content = format!("---\nname: huge\ndescription: huge body\n---\n{body}末尾标记");
        std::fs::write(dir.join("SKILL.md"), &content).unwrap();

        let full = read_skill(&skills, "huge", None).unwrap();
        assert!(full.contains("末尾标记"), "the full read keeps the tail");
        let prompt = read_skill_for_prompt(&skills, "huge", None).unwrap();
        assert!(
            !prompt.contains("末尾标记"),
            "the prompt read drops the tail"
        );
        assert!(prompt.contains("[skill truncated:"), "{prompt}");
        assert!(
            prompt.contains("offset=100000"),
            "the marker must explain how to page: {prompt}"
        );
        assert!(
            prompt.chars().count() <= MAX_SKILL_PROMPT_CHARS + 200,
            "the marker must not defeat the budget"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn skill_view_pagination_slices_by_chars() {
        let content = "甲乙丙丁戊己庚辛壬癸";
        let (first, total, offset, returned, truncated, next) =
            paginate_skill_content(content, None, Some(4));
        assert_eq!(first, "甲乙丙丁");
        assert_eq!(total, 10);
        assert_eq!(offset, 0);
        assert_eq!(returned, 4);
        assert!(truncated);
        assert_eq!(next, Some(4));

        let (second, _, offset, returned, truncated, next) =
            paginate_skill_content(content, next, Some(4));
        assert_eq!(second, "戊己庚辛");
        assert_eq!(offset, 4);
        assert_eq!(returned, 4);
        assert!(truncated);
        assert_eq!(next, Some(8));

        let (tail, _, _, _, truncated, next) = paginate_skill_content(content, next, Some(4));
        assert_eq!(tail, "壬癸");
        assert!(!truncated);
        assert!(next.is_none());

        // Default cap bounds a large body; offset past EOF is empty.
        let huge = "x".repeat(MAX_SKILL_VIEW_CHARS + 5);
        let (page, total, _, returned, truncated, next) = paginate_skill_content(&huge, None, None);
        assert_eq!(total, MAX_SKILL_VIEW_CHARS + 5);
        assert_eq!(returned, MAX_SKILL_VIEW_CHARS);
        assert_eq!(page.chars().count(), MAX_SKILL_VIEW_CHARS);
        assert!(truncated);
        assert_eq!(next, Some(MAX_SKILL_VIEW_CHARS));
        let (empty, _, offset, returned, truncated, next) =
            paginate_skill_content("abc", Some(99), None);
        assert!(empty.is_empty());
        assert_eq!((offset, returned, truncated, next), (3, 0, false, None));
    }

    #[test]
    fn cjk_skill_body_over_100k_bytes_is_readable() {
        let root = std::env::temp_dir().join(format!("pish-skill-cjk-{}", Uuid::new_v4()));
        let skills = test_paths(&root);
        let dir = skills.skills.join("cjk");
        std::fs::create_dir_all(&dir).unwrap();
        let content = format!(
            "---\nname: cjk\ndescription: cjk body\n---\n{}末尾标记",
            "中".repeat(40_000)
        );
        assert!(
            content.len() > 100_000,
            "the body must exceed the old cap: {} bytes",
            content.len()
        );
        std::fs::write(dir.join("SKILL.md"), &content).unwrap();
        let read = read_skill(&skills, "cjk", None).unwrap();
        assert_eq!(read, content);
        assert!(read.contains("末尾标记"), "the whole body must come back");

        let support = dir.join("references");
        std::fs::create_dir_all(&support).unwrap();
        let support_content = "参".repeat(150_000);
        std::fs::write(support.join("big.md"), &support_content).unwrap();
        let read = read_skill(&skills, "cjk", Some("references/big.md")).unwrap();
        assert_eq!(read, support_content);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn scan_is_recursive_and_skips_support_dirs() {
        let root = std::env::temp_dir().join(format!("pish-skill-scan-{}", Uuid::new_v4()));
        let skills = test_paths(&root);
        write_skill(&skills, "alpha", "name: alpha\ndescription: top");
        write_skill(&skills, "devops/beta", "name: beta\ndescription: nested");
        write_skill(
            &skills,
            "devops/ci/gamma",
            "name: gamma\ndescription: deeper",
        );
        // Usage accounting lives in a hidden dot-file: never listed as a skill.
        std::fs::write(skills.skills.join(".usage.json"), "{}").unwrap();
        // A SKILL.md inside references/ is documentation, not a skill.
        let docs = skills.skills.join("alpha/references");
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::write(docs.join("SKILL.md"), "---\nname: bogus\n---\nbody").unwrap();

        let metas = scan_skills(&skills);
        let names = metas
            .iter()
            .map(|meta| (meta.category.as_str(), meta.name.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            vec![
                ("devops", "beta"),
                ("devops/ci", "gamma"),
                ("general", "alpha")
            ]
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn frontmatter_reads_conditions_from_both_levels() {
        let front = parse_frontmatter(
            "---\nname: a\ndescription: |\n  multi\n  line\nrequires_toolsets: [file]\nmetadata:\n  hermes:\n    platforms: [windows]\n    fallback_for_tools: [terminal]\ntools:\n---\nbody",
        );
        assert_eq!(front.name.as_deref(), Some("a"));
        assert_eq!(front.description.as_deref(), Some("multi\nline"));
        assert_eq!(front.requires_toolsets, vec!["file".to_string()]);
        assert_eq!(front.platforms, vec!["windows".to_string()]);
        assert_eq!(front.fallback_for_tools, vec!["terminal".to_string()]);
        assert!(front.requires_tools.is_empty());
    }

    #[test]
    fn filtered_skills_respects_requires_and_fallback_toolsets() {
        let root = std::env::temp_dir().join(format!("pish-skill-filter-{}", Uuid::new_v4()));
        let skills = test_paths(&root);
        write_skill(
            &skills,
            "needs-term",
            "name: needs-term\nrequires_toolsets: [terminal]",
        );
        write_skill(
            &skills,
            "fallback",
            "name: fallback\nfallback_for_toolsets: [terminal]",
        );
        write_skill(
            &skills,
            "needs-tool",
            "name: needs-tool\nrequires_tools: [search_files]",
        );
        write_skill(&skills, "always", "name: always");

        // Without the terminal toolset the terminal-bearing skill is hidden, and
        // the skill that only exists as a fallback for it stays visible.
        let file_only = vec!["file".to_string()];
        let names = filtered_skills(&skills, Some(&file_only))
            .into_iter()
            .map(|meta| meta.name)
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            vec![
                "always".to_string(),
                "fallback".to_string(),
                "needs-tool".to_string()
            ]
        );

        let terminal_only = vec!["terminal".to_string()];
        let names = filtered_skills(&skills, Some(&terminal_only))
            .into_iter()
            .map(|meta| meta.name)
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["always".to_string(), "needs-term".to_string()]);

        let names = filtered_skills(&skills, None)
            .into_iter()
            .map(|meta| meta.name)
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            vec![
                "always".to_string(),
                "needs-term".to_string(),
                "needs-tool".to_string()
            ],
            "fallback skills hide when their toolset is selected"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn skill_view_reports_linked_files() {
        let root = std::env::temp_dir().join(format!("pish-skill-linked-{}", Uuid::new_v4()));
        let skills = test_paths(&root);
        let dir = skills.skills.join("doc-skill");
        std::fs::create_dir_all(dir.join("references")).unwrap();
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        std::fs::create_dir_all(dir.join("assets").join("nested")).unwrap();
        std::fs::write(dir.join("SKILL.md"), "---\nname: doc-skill\n---\nbody").unwrap();
        std::fs::write(dir.join("references").join("api.md"), "api details").unwrap();
        std::fs::write(dir.join("references").join("notes.txt"), "ignored").unwrap();
        std::fs::write(dir.join("scripts").join("check.sh"), "true").unwrap();
        std::fs::write(dir.join("assets").join("nested").join("logo.png"), "png").unwrap();

        let meta = resolve_skill(&skills, "doc-skill").unwrap();
        let (linked, truncated) = linked_files_capped(&meta.dir);
        assert!(!truncated);
        assert_eq!(
            linked["references"],
            vec!["references/api.md".to_string()],
            "{linked:?}"
        );
        assert_eq!(linked["scripts"], vec!["scripts/check.sh".to_string()]);
        assert_eq!(linked["assets"], vec!["assets/nested/logo.png".to_string()]);
        assert!(
            !linked.contains_key("templates"),
            "empty groups are dropped: {linked:?}"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn linked_files_reports_cap_truncation() {
        let root = std::env::temp_dir().join(format!("pish-skill-linked-cap-{}", Uuid::new_v4()));
        let dir = root.join("doc-skill");
        std::fs::create_dir_all(dir.join("references")).unwrap();
        for index in 0..101 {
            std::fs::write(dir.join("references").join(format!("f{index:03}.md")), "x").unwrap();
        }
        let (linked, truncated) = linked_files_capped(&dir);
        assert!(truncated);
        assert_eq!(linked["references"].len(), LINKED_GROUP_LIMIT);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn skill_view_platform_mismatch_is_rejected() {
        let root = std::env::temp_dir().join(format!("pish-skill-platform-{}", Uuid::new_v4()));
        let skills = test_paths(&root);
        write_skill(&skills, "mac-only", "name: mac-only\nplatforms: [macos]");
        write_skill(&skills, "here", "name: here\nplatforms: [linux, windows]");

        let err = read_skill(&skills, "mac-only", None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("not supported on this platform"), "{err}");
        assert!(read_skill(&skills, "here", None).is_ok());
        let names = filtered_skills(&skills, None)
            .into_iter()
            .map(|meta| meta.name)
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["here".to_string()]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn resolve_skill_reports_ambiguity_and_category_paths() {
        let root = std::env::temp_dir().join(format!("pish-skill-resolve-{}", Uuid::new_v4()));
        let skills = test_paths(&root);
        write_skill(&skills, "one/dup", "name: dup");
        write_skill(&skills, "two/dup", "name: dup");

        let err = resolve_skill(&skills, "dup").unwrap_err().to_string();
        assert!(err.contains("技能名有歧义"), "{err}");
        assert!(resolve_skill(&skills, "one/dup").is_ok());
        assert!(resolve_skill(&skills, "three/dup").is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn yaml_frontmatter_and_fallback_metadata() {
        let root = std::env::temp_dir().join(format!("pish-skill-meta-{}", Uuid::new_v4()));
        let skills = test_paths(&root);
        let yaml_dir = skills.skills.join("yaml");
        std::fs::create_dir_all(&yaml_dir).unwrap();
        std::fs::write(
            yaml_dir.join("SKILL.md"),
            "---\nname: yaml-skill\ndescription: |\n  multi line\n  description\n---\nbody",
        )
        .unwrap();

        let fallback_dir = skills.skills.join("fallback");
        std::fs::create_dir_all(&fallback_dir).unwrap();
        std::fs::write(
            fallback_dir.join("SKILL.md"),
            "name: fallback-skill\ndescription: legacy style\n",
        )
        .unwrap();

        let named_dir = skills.skills.join("directory-name");
        std::fs::create_dir_all(&named_dir).unwrap();
        std::fs::write(
            named_dir.join("SKILL.md"),
            "---\nname: loadable-name\ndescription: test\n---\nbody",
        )
        .unwrap();

        let metas = scan_skills(&skills);
        let facts = metas
            .iter()
            .map(|meta| {
                (
                    meta.dir_name.as_str(),
                    meta.name.as_str(),
                    meta.description.as_str(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            facts,
            vec![
                ("fallback", "fallback-skill", "legacy style"),
                ("directory-name", "loadable-name", "test"),
                ("yaml", "yaml-skill", "multi line\ndescription"),
            ]
        );
        let content = read_skill(&skills, "loadable-name", None).unwrap();
        assert!(content.contains("body"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn names_in_prompt_reads_the_index_block() {
        let prompt = "## Skills\n\n<available_skills>\n  devops:\n    - beta: nested thing\n    - gamma\n\ngeneral:\n  - alpha: top\n</available_skills>\n\nOnly proceed.";
        let names = names_in_prompt(prompt);
        assert!(names.contains("beta"), "{names:?}");
        assert!(names.contains("gamma"), "{names:?}");
        assert!(names.contains("alpha"), "{names:?}");
        assert_eq!(names.len(), 3);
        assert!(names_in_prompt("no index here").is_empty());
    }

    async fn test_session(
        paths: &PishPaths,
        root: &Path,
        prompt: &str,
    ) -> std::sync::Arc<crate::session::Session> {
        let store = crate::store::Store::open(paths).await.unwrap();
        let manager = crate::session::SessionManager::new(
            store,
            root.join("ws"),
            root.join("shell"),
            root.join("attachments"),
        );
        manager.create("m", prompt.to_string()).await.unwrap()
    }

    #[tokio::test]
    async fn index_delta_note_is_emitted_once() {
        let root = std::env::temp_dir().join(format!("pish-skill-delta-{}", Uuid::new_v4()));
        let skills = test_paths(&root);
        skills.ensure().unwrap();
        write_skill(&skills, "a", "name: a\ndescription: first");
        let prompt = "## Skills\n\n<available_skills>\n  - a: first\n</available_skills>\n";
        let session = test_session(&skills, &root, prompt).await;

        // The first call only reads the baseline out of the stored prompt.
        assert!(index_delta_note(&session, &skills).is_none());
        assert_eq!(
            session.skills_baseline(),
            Some(HashSet::from(["a".to_string()])),
            "baseline comes from the prompt's index"
        );

        write_skill(&skills, "b", "name: b\ndescription: second");
        let note = index_delta_note(&session, &skills).expect("an addition must notify");
        assert!(note.contains("    - b: second"), "{note}");
        assert!(!note.contains("No longer available"), "{note}");
        assert!(index_delta_note(&session, &skills).is_none(), "only once");

        std::fs::remove_dir_all(skills.skills.join("b")).unwrap();
        let note = index_delta_note(&session, &skills).expect("a removal must notify");
        assert!(note.contains("No longer available: b."), "{note}");
        assert!(!note.contains("Now available"), "{note}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn clip_skill_description_cuts_at_word_boundary() {
        assert_eq!(clip_skill_description("short one", 60), "short one");
        let clipped = clip_skill_description(
            "Search arXiv papers by keyword, author, or identifier quickly",
            20,
        );
        assert!(clipped.ends_with("..."), "{clipped}");
        assert!(clipped.chars().count() <= 20, "{clipped}");
        let word = clip_skill_description("supercalifragilisticexpialidocious", 20);
        assert_eq!(word, "supercalifragilis...");
        assert!(word.chars().count() <= 20, "{word}");
    }
}
