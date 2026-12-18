//! `skill_manage`: the write side of the skill library. Every mutation is
//! validated (name shape, category depth, frontmatter, path containment, size)
//! and applied atomically per operation.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use super::{ToolRuntime, parse_args, tool_error};
use crate::paths::{self as pish_paths, PishPaths};
use crate::tools::skills;

pub(crate) const MAX_NAME_LEN: usize = 64;
pub(crate) const MAX_DESCRIPTION_LEN: usize = 1024;
pub(crate) const MAX_SKILL_CONTENT_CHARS: usize = 100_000;
pub(crate) const ALLOWED_SUBDIRS: [&str; 4] = ["references", "templates", "scripts", "assets"];
const MAX_CATEGORY_DEPTH: usize = 2;

/// Serialize every mutation: two concurrent creates would otherwise interleave
/// directory creation with the existence check.
static SKILL_WRITE_LOCK: Mutex<()> = Mutex::new(());
static NAME_PATTERN: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[a-z0-9][a-z0-9._-]{0,63}$").expect("技能名正则非法"));

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SkillManageArgs {
    /// create | edit | patch | write_file | remove_file | delete
    /// (case-insensitive). Required: create/edit need content (create also uses
    /// name and optional category); patch needs non-empty old_string;
    /// write_file needs file_path and file_content; remove_file needs file_path;
    /// delete needs name.
    pub action: String,
    /// Skill name. create requires 1-64 chars starting with a lowercase letter
    /// or digit, then only lowercase letters, digits, '.', '_' or '-'. Existing
    /// skills resolve by name, or by `category/name` when the name is ambiguous.
    pub name: String,
    /// Full SKILL.md content for create/edit (max 100,000 chars). Frontmatter
    /// name must equal the skill name and description must be non-empty (hard
    /// max 1024 chars; keep <=60 for listings).
    #[serde(default)]
    pub content: Option<String>,
    /// create only: optional category path with at most 2 segments, each matching
    /// the skill-name character rules (e.g. devops or devops/ci).
    #[serde(default)]
    pub category: Option<String>,
    /// Support file path relative to the skill directory, e.g. references/api.md.
    /// Required for write_file/remove_file; optional for patch (defaults to
    /// SKILL.md; may also be SKILL.md explicitly). Must start with references/,
    /// templates/, scripts/ or assets/; no absolute paths, '..', or escapes.
    #[serde(default)]
    pub file_path: Option<String>,
    /// write_file only: file content, at most 1,048,576 bytes (1 MiB).
    #[serde(default)]
    pub file_content: Option<String>,
    /// patch only: non-empty exact text to find in the target file (SKILL.md by
    /// default). Fails if missing; must be unique unless replace_all=true.
    #[serde(default)]
    pub old_string: Option<String>,
    /// patch only: replacement text; omit or pass an empty string to delete the
    /// matched text.
    #[serde(default)]
    pub new_string: Option<String>,
    /// patch only: replace every occurrence instead of failing when old_string
    /// matches more than once (default false).
    #[serde(default)]
    pub replace_all: Option<bool>,
}

pub async fn skill_manage(runtime: &ToolRuntime, args: Value) -> String {
    let args: SkillManageArgs = match parse_args(args) {
        Ok(args) => args,
        Err(err) => return tool_error(err),
    };
    match manage(&runtime.paths, &args) {
        Ok(done) => {
            crate::skill_usage::record_manage(&runtime.paths, &done.name, &done.action);
            log::info!(
                "技能管理: 会话={} 操作={} 名称={} 路径={}",
                runtime.session.id,
                done.action,
                done.name,
                done.path,
            );
            json!({
                "success": true,
                "action": done.action,
                "name": done.name,
                "path": done.path,
            })
            .to_string()
        }
        Err(err) => tool_error(format!("{err:#}")),
    }
}

struct Done {
    action: String,
    name: String,
    path: String,
}

fn manage(paths: &PishPaths, args: &SkillManageArgs) -> Result<Done> {
    let _guard = SKILL_WRITE_LOCK.lock().expect("lock poisoned");
    let action = args.action.trim().to_ascii_lowercase();
    match action.as_str() {
        "create" => {
            let content = args
                .content
                .as_deref()
                .context("create 需要 content（完整 SKILL.md）")?;
            let dir = create_skill(paths, &args.name, args.category.as_deref(), content)?;
            Ok(done(&action, &args.name, paths, &dir))
        }
        "edit" => {
            let content = args
                .content
                .as_deref()
                .context("edit 需要 content（完整 SKILL.md）")?;
            let dir = edit_skill(paths, &args.name, content)?;
            Ok(done(&action, &args.name, paths, &dir))
        }
        "patch" => {
            let old = args.old_string.as_deref().unwrap_or("");
            let new = args.new_string.as_deref().unwrap_or("");
            let dir = patch_skill(
                paths,
                &args.name,
                old,
                new,
                args.file_path.as_deref(),
                args.replace_all.unwrap_or(false),
            )?;
            Ok(done(&action, &args.name, paths, &dir))
        }
        "write_file" => {
            let file_path = args
                .file_path
                .as_deref()
                .context("write_file 需要 file_path")?;
            let content = args
                .file_content
                .as_deref()
                .context("write_file 需要 file_content")?;
            let dir = write_skill_file(paths, &args.name, file_path, content)?;
            Ok(done(&action, &args.name, paths, &dir))
        }
        "remove_file" => {
            let file_path = args
                .file_path
                .as_deref()
                .context("remove_file 需要 file_path")?;
            let dir = remove_skill_file(paths, &args.name, file_path)?;
            Ok(done(&action, &args.name, paths, &dir))
        }
        "delete" => {
            let dir = delete_skill(paths, &args.name)?;
            Ok(done(&action, &args.name, paths, &dir))
        }
        other => bail!(
            "未知 action: {other}（可用 create / edit / patch / write_file / remove_file / delete）"
        ),
    }
}

fn done(action: &str, name: &str, paths: &PishPaths, dir: &Path) -> Done {
    Done {
        action: action.to_string(),
        name: name.to_string(),
        path: dir
            .strip_prefix(&paths.skills)
            .map(|relative| relative.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| dir.to_string_lossy().replace('\\', "/")),
    }
}

pub(crate) fn create_skill(
    paths: &PishPaths,
    name: &str,
    category: Option<&str>,
    content: &str,
) -> Result<PathBuf> {
    let name = validate_name(name)?;
    let category = validate_category(category)?;
    validate_content(&name, content)?;
    let dir = skill_dir(paths, &name, category.as_deref());
    if dir.exists() {
        bail!("技能已存在: {name}");
    }
    write_skill_md(&dir, content)?;
    Ok(dir)
}

pub(crate) fn edit_skill(paths: &PishPaths, name: &str, content: &str) -> Result<PathBuf> {
    let meta = skills::resolve_skill(paths, name)?;
    validate_content(&meta.name, content)?;
    write_skill_md(&meta.dir, content)?;
    Ok(meta.dir)
}

pub(crate) fn patch_skill(
    paths: &PishPaths,
    name: &str,
    old: &str,
    new: &str,
    file_path: Option<&str>,
    replace_all: bool,
) -> Result<PathBuf> {
    if old.is_empty() {
        bail!("patch 需要非空 old_string");
    }
    let meta = skills::resolve_skill(paths, name)?;
    let relative = file_path.map(str::trim).filter(|value| !value.is_empty());
    let label = relative.unwrap_or("SKILL.md");
    let target = match relative {
        // The model may name SKILL.md explicitly after a read-before-write check.
        Some("SKILL.md") => meta.dir.join("SKILL.md"),
        Some(relative) => target_file(&meta.dir, relative)?,
        None => meta.dir.join("SKILL.md"),
    };
    let text = std::fs::read_to_string(&target)
        .with_context(|| format!("读取技能文件失败: {}", target.display()))?;
    let count = text.matches(old).count();
    if count == 0 {
        bail!("old_string not found in {label}");
    }
    if count > 1 && !replace_all {
        bail!("old_string is ambiguous; pass replace_all=true or include more context");
    }
    let updated = if replace_all {
        text.replace(old, new)
    } else {
        text.replacen(old, new, 1)
    };
    let is_skill_md = relative.is_none() || relative == Some("SKILL.md");
    if is_skill_md {
        if updated.chars().count() > MAX_SKILL_CONTENT_CHARS {
            bail!("技能内容超过 {MAX_SKILL_CONTENT_CHARS} 字符");
        }
    } else if updated.len() > skills::MAX_SKILL_BYTES {
        bail!("技能文件超过 {} 字节", skills::MAX_SKILL_BYTES);
    }
    pish_paths::write_private(&target, updated.as_bytes())
        .with_context(|| format!("写入技能文件失败: {}", target.display()))?;
    Ok(meta.dir)
}

pub(crate) fn write_skill_file(
    paths: &PishPaths,
    name: &str,
    file_path: &str,
    content: &str,
) -> Result<PathBuf> {
    if content.len() > skills::MAX_SKILL_BYTES {
        bail!("技能文件超过 {} 字节", skills::MAX_SKILL_BYTES);
    }
    let meta = skills::resolve_skill(paths, name)?;
    let target = target_file(&meta.dir, file_path)?;
    pish_paths::write_private(&target, content.as_bytes())
        .with_context(|| format!("写入技能文件失败: {}", target.display()))?;
    Ok(meta.dir)
}

pub(crate) fn remove_skill_file(paths: &PishPaths, name: &str, file_path: &str) -> Result<PathBuf> {
    let meta = skills::resolve_skill(paths, name)?;
    let target = target_file(&meta.dir, file_path)?;
    if !target.is_file() {
        bail!("技能文件不存在: {}", file_path.trim());
    }
    std::fs::remove_file(&target)
        .with_context(|| format!("删除技能文件失败: {}", target.display()))?;
    Ok(meta.dir)
}

pub(crate) fn delete_skill(paths: &PishPaths, name: &str) -> Result<PathBuf> {
    let meta = skills::resolve_skill(paths, name)?;
    let root = paths
        .skills
        .canonicalize()
        .with_context(|| format!("技能目录不存在: {}", paths.skills.display()))?;
    let dir = meta
        .dir
        .canonicalize()
        .with_context(|| format!("技能目录不存在: {}", meta.dir.display()))?;
    if !dir.starts_with(&root) || dir == root {
        bail!("技能目录不在技能库内，拒绝删除: {}", dir.display());
    }
    std::fs::remove_dir_all(&dir).with_context(|| format!("删除技能失败: {}", dir.display()))?;
    Ok(meta.dir)
}

pub(crate) fn validate_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        bail!("name 不能为空");
    }
    if name.chars().count() > MAX_NAME_LEN {
        bail!("name 不能超过 {MAX_NAME_LEN} 个字符");
    }
    if !NAME_PATTERN.is_match(name) {
        bail!("name 必须是小写字母/数字开头，且只含小写字母、数字、'.'、'_'、'-': {name}");
    }
    Ok(name.to_string())
}

fn validate_category(category: Option<&str>) -> Result<Option<String>> {
    let Some(category) = category.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let segments = category
        .split('/')
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    if segments.len() > MAX_CATEGORY_DEPTH {
        bail!("category 最多 {MAX_CATEGORY_DEPTH} 段: {category}");
    }
    for segment in &segments {
        if !NAME_PATTERN.is_match(segment) {
            bail!("category 段非法: {segment}");
        }
    }
    Ok(Some(segments.join("/")))
}

fn skill_dir(paths: &PishPaths, name: &str, category: Option<&str>) -> PathBuf {
    let mut dir = paths.skills.clone();
    if let Some(category) = category {
        for segment in category.split('/') {
            dir.push(segment);
        }
    }
    dir.push(name);
    dir
}

fn write_skill_md(dir: &Path, content: &str) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("创建技能目录失败: {}", dir.display()))?;
    pish_paths::restrict_dir(dir);
    if let Some(parent) = dir.parent() {
        pish_paths::restrict_dir(parent);
    }
    let path = dir.join("SKILL.md");
    pish_paths::write_private(&path, content.as_bytes())
        .with_context(|| format!("写入技能失败: {}", path.display()))?;
    Ok(())
}

/// Frontmatter rules shared by create and edit.
fn validate_content(name: &str, content: &str) -> Result<()> {
    if content.chars().count() > MAX_SKILL_CONTENT_CHARS {
        bail!("技能内容超过 {MAX_SKILL_CONTENT_CHARS} 字符");
    }
    let front = skills::parse_frontmatter(content);
    let front_name = front.name.unwrap_or_default();
    if front_name != name {
        bail!("frontmatter name 必须等于技能名 {name}（当前: {front_name}）");
    }
    let description = front.description.unwrap_or_default();
    if description.trim().is_empty() {
        bail!("frontmatter description 不能为空");
    }
    if description.chars().count() > MAX_DESCRIPTION_LEN {
        bail!("frontmatter description 不能超过 {MAX_DESCRIPTION_LEN} 个字符");
    }
    Ok(())
}

/// Resolve a support-file path inside a skill directory, refusing traversal and
/// anything outside the four support directories.
pub(crate) fn target_file(base: &Path, file_path: &str) -> Result<PathBuf> {
    let file_path = file_path.trim();
    if file_path.is_empty() {
        bail!("file_path 不能为空");
    }
    let relative = Path::new(file_path);
    if relative.is_absolute() {
        bail!("file_path 必须相对于技能目录且不能包含 ..");
    }
    let mut segments = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(name) => segments.push(name.to_string_lossy().to_string()),
            Component::CurDir => {}
            _ => bail!("file_path 必须相对于技能目录且不能包含 .."),
        }
    }
    let Some(first) = segments.first() else {
        bail!("file_path 不能为空");
    };
    if !ALLOWED_SUBDIRS.contains(&first.as_str()) {
        bail!(
            "file_path 必须以 {} 开头: {file_path}",
            ALLOWED_SUBDIRS.join(" / ")
        );
    }
    let mut target = base.to_path_buf();
    for segment in &segments {
        target.push(segment);
    }
    let base = base
        .canonicalize()
        .with_context(|| format!("技能目录不存在: {}", base.display()))?;
    if target.exists() {
        let target = target
            .canonicalize()
            .with_context(|| format!("技能文件不存在: {file_path}"))?;
        if !target.starts_with(&base) {
            bail!("技能文件路径不能跳出技能目录");
        }
        return Ok(target);
    }
    let mut ancestor = target.parent();
    while let Some(dir) = ancestor {
        if dir.exists() {
            let canonical = dir
                .canonicalize()
                .with_context(|| format!("技能目录不存在: {}", dir.display()))?;
            if !canonical.starts_with(&base) {
                bail!("技能文件路径不能跳出技能目录");
            }
            break;
        }
        ancestor = dir.parent();
    }
    Ok(target)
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

    fn skill_md(name: &str, description: &str) -> String {
        format!(
            "---\nname: {name}\ndescription: {description}\n---\n\n# Rust review\n\nStep one.\n"
        )
    }

    #[test]
    fn skill_manage_create_patch_write_delete_roundtrip() {
        let root = std::env::temp_dir().join(format!("pish-manage-{}", Uuid::new_v4()));
        let paths = test_paths(&root);
        std::fs::create_dir_all(&paths.skills).unwrap();

        let dir = create_skill(
            &paths,
            "rust-review",
            Some("devops"),
            &skill_md("rust-review", "Review Rust."),
        )
        .unwrap();
        assert!(dir.join("SKILL.md").is_file());
        assert_eq!(
            dir.strip_prefix(&paths.skills)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/"),
            "devops/rust-review"
        );
        assert!(
            create_skill(
                &paths,
                "rust-review",
                Some("devops"),
                &skill_md("rust-review", "x")
            )
            .is_err()
        );

        patch_skill(
            &paths,
            "rust-review",
            "Step one.",
            "Step one: cargo clippy.",
            None,
            false,
        )
        .unwrap();
        let text = std::fs::read_to_string(dir.join("SKILL.md")).unwrap();
        assert!(text.contains("Step one: cargo clippy."), "{text}");

        write_skill_file(&paths, "rust-review", "references/api.md", "api notes").unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("references/api.md")).unwrap(),
            "api notes"
        );

        remove_skill_file(&paths, "rust-review", "references/api.md").unwrap();
        assert!(!dir.join("references/api.md").exists());

        delete_skill(&paths, "rust-review").unwrap();
        assert!(!dir.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn patch_support_file_uses_the_byte_limit_not_the_skill_char_limit() {
        let root = std::env::temp_dir().join(format!("pish-manage-big-{}", Uuid::new_v4()));
        let paths = test_paths(&root);
        std::fs::create_dir_all(&paths.skills).unwrap();
        create_skill(&paths, "big", None, &skill_md("big", "Big refs.")).unwrap();
        let content = format!("{}UNIQUE{}", "a".repeat(60_000), "b".repeat(60_000));
        write_skill_file(&paths, "big", "references/big.md", &content).unwrap();
        patch_skill(
            &paths,
            "big",
            "UNIQUE",
            "PATCHED",
            Some("references/big.md"),
            false,
        )
        .unwrap();
        let updated =
            std::fs::read_to_string(paths.skills.join("big").join("references/big.md")).unwrap();
        assert!(updated.contains("PATCHED"));
        assert!(updated.len() > 100_000);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn skill_manage_rejects_path_traversal_and_bad_name() {
        let root = std::env::temp_dir().join(format!("pish-manage-bad-{}", Uuid::new_v4()));
        let paths = test_paths(&root);
        std::fs::create_dir_all(&paths.skills).unwrap();
        create_skill(&paths, "guard", None, &skill_md("guard", "Guards paths.")).unwrap();

        assert!(create_skill(&paths, "../../x", None, &skill_md("rust-review", "x")).is_err());
        assert!(create_skill(&paths, "Bad Name", None, &skill_md("rust-review", "x")).is_err());
        assert!(write_skill_file(&paths, "guard", "../x", "body").is_err());
        assert!(write_skill_file(&paths, "guard", "src/x", "body").is_err());
        assert!(write_skill_file(&paths, "guard", "/abs/x", "body").is_err());
        assert!(remove_skill_file(&paths, "guard", "references/missing.md").is_err());
        assert!(
            create_skill(&paths, "no-desc", None, "---\nname: no-desc\n---\nbody").is_err(),
            "a skill without a description must be refused"
        );
        assert!(
            create_skill(&paths, "mismatch", None, &skill_md("rust-review", "x")).is_err(),
            "frontmatter name must match the skill name"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn support_file_rejects_windows_prefix_and_root_forms() {
        let root = std::env::temp_dir().join(format!("pish-manage-paths-{}", Uuid::new_v4()));
        let paths = test_paths(&root);
        std::fs::create_dir_all(&paths.skills).unwrap();
        create_skill(&paths, "guard", None, &skill_md("guard", "Guards paths.")).unwrap();

        for bad in [
            r"\references\x.md",
            r"C:references\x.md",
            "references/../x.md",
        ] {
            assert!(
                write_skill_file(&paths, "guard", bad, "body").is_err(),
                "path must be rejected: {bad}"
            );
        }
        assert!(write_skill_file(&paths, "guard", "./references/ok.md", "body").is_ok());
        assert!(paths.skills.join("guard/references/ok.md").is_file());
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn support_file_rejects_symlinked_parent_dir() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!("pish-manage-link-{}", Uuid::new_v4()));
        let paths = test_paths(&root);
        std::fs::create_dir_all(&paths.skills).unwrap();
        create_skill(&paths, "guard", None, &skill_md("guard", "Guards paths.")).unwrap();
        let outside = root.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        symlink(&outside, paths.skills.join("guard/references")).unwrap();

        let err = write_skill_file(&paths, "guard", "references/escape.md", "body")
            .unwrap_err()
            .to_string();
        assert!(err.contains("跳出技能目录"), "{err}");
        assert!(!outside.join("escape.md").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn patch_reports_missing_and_ambiguous_matches() {
        let root = std::env::temp_dir().join(format!("pish-manage-patch-{}", Uuid::new_v4()));
        let paths = test_paths(&root);
        std::fs::create_dir_all(&paths.skills).unwrap();
        create_skill(
            &paths,
            "rust-review",
            None,
            &format!(
                "{}\nrepeat me\nrepeat me with more text\n",
                skill_md("rust-review", "d")
            ),
        )
        .unwrap();

        let err = patch_skill(&paths, "rust-review", "absent", "x", None, false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("not found"), "{err}");
        let err = patch_skill(&paths, "rust-review", "repeat me", "x", None, false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("ambiguous"), "{err}");
        patch_skill(&paths, "rust-review", "repeat me", "x", None, true).unwrap();
        let text = std::fs::read_to_string(paths.skills.join("rust-review/SKILL.md")).unwrap();
        assert_eq!(text.matches("repeat me").count(), 0, "{text}");
        let _ = std::fs::remove_dir_all(root);
    }
}
