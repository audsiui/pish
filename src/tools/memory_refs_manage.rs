use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::sync::Mutex;

use super::memory_refs::{self, MemoryRefMeta};
use super::{ToolRuntime, parse_args, result_json, skills_manage};
use crate::paths::{PishPaths, restrict_dir, write_private};

const MAX_REF_DESCRIPTION_CHARS: usize = 200;
const MAX_REF_CONTENT_CHARS: usize = 20_000;

/// Writers compose frontmatter + body and rename atomically; serialize them so
/// two concurrent patches cannot lose one update.
static MEMORY_REF_WRITE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct MemoryRefManageArgs {
    /// create | edit | patch | append | delete
    pub action: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub old_string: Option<String>,
    #[serde(default)]
    pub new_string: Option<String>,
    #[serde(default)]
    pub replace_all: Option<bool>,
}

pub async fn memory_ref_manage(runtime: &ToolRuntime, args: Value) -> String {
    let args: MemoryRefManageArgs = match parse_args(args) {
        Ok(args) => args,
        Err(err) => return super::tool_error(err),
    };
    result_json(manage(&runtime.paths, &args))
}

pub(crate) fn manage(paths: &PishPaths, args: &MemoryRefManageArgs) -> Result<Value> {
    let action = args.action.trim().to_ascii_lowercase();
    if !matches!(
        action.as_str(),
        "create" | "edit" | "patch" | "append" | "delete"
    ) {
        bail!(
            "未知 action: {}（可用 create / edit / patch / append / delete）",
            args.action.trim()
        );
    }
    let name = skills_manage::validate_name(&args.name)?;
    let _guard = MEMORY_REF_WRITE_LOCK.lock().expect("lock poisoned");

    match action.as_str() {
        "create" => {
            let description = required_description(args)?;
            let content = args.content.as_deref().context("create 需要 content")?;
            if content.trim_start().starts_with("---") {
                bail!("content 是正文，不要包含 frontmatter；description 用单独参数");
            }
            let body = validate_body(content)?;
            let path = paths.memory_refs().join(format!("{name}.md"));
            if std::fs::symlink_metadata(&path).is_ok() {
                if memory_refs::ref_exists(paths, &name) {
                    bail!("记忆引用已存在: {name}；改用 edit/patch/append");
                }
                bail!(
                    "同名文件已存在但无法作为引用读取（可能损坏、非 UTF-8 或超过 {} 字节）: refs/{name}.md；请先修复或手动删除",
                    memory_refs::MAX_REF_BYTES
                );
            }
            write_ref(paths, &name, &description, &body)?;
        }
        "edit" => {
            let meta = memory_refs::resolve_ref(paths, &name)?;
            let content = args.content.as_deref().context("edit 需要 content")?;
            let description = match args
                .description
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                Some(description) => validate_description(description)?,
                None => meta.description,
            };
            let body = validate_body(content)?;
            write_ref(paths, &meta.name, &description, &body)?;
        }
        "patch" => {
            let old_string = args
                .old_string
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .context("patch 需要非空的 old_string")?;
            let (meta, body) = memory_refs::read_ref(paths, &name)?;
            let matches = body.matches(old_string).count();
            if matches == 0 {
                bail!("old_string not found in refs/{name}.md");
            }
            if matches > 1 && args.replace_all != Some(true) {
                bail!("old_string is ambiguous; pass replace_all=true or include more context");
            }
            let new_string = args.new_string.as_deref().unwrap_or("");
            let updated = if args.replace_all == Some(true) {
                body.replace(old_string, new_string)
            } else {
                body.replacen(old_string, new_string, 1)
            };
            validate_body_size(&updated)?;
            write_ref(paths, &meta.name, &meta.description, &updated)?;
        }
        "append" => {
            let content = args.content.as_deref().context("append 需要 content")?;
            let (meta, body) = memory_refs::read_ref(paths, &name)?;
            let updated = if body.trim().is_empty() {
                content.trim_end().to_string()
            } else {
                format!("{}\n\n{}", body.trim_end(), content.trim_end())
            };
            validate_body_size(&updated)?;
            write_ref(paths, &meta.name, &meta.description, &updated)?;
        }
        "delete" => {
            let meta = memory_refs::resolve_ref(paths, &name)?;
            std::fs::remove_file(&meta.path)
                .with_context(|| format!("删除记忆引用失败: {}", meta.path.display()))?;
        }
        _ => unreachable!("action was validated above"),
    }

    Ok(json!({
        "success": true,
        "action": action,
        "name": name,
        "path": format!("refs/{name}.md"),
    }))
}

fn required_description(args: &MemoryRefManageArgs) -> Result<String> {
    let description = args
        .description
        .as_deref()
        .context("create 需要 description")?;
    validate_description(description)
}

fn validate_description(description: &str) -> Result<String> {
    let description = description.trim();
    if description.is_empty() {
        bail!("description 不能为空");
    }
    if description.chars().count() > MAX_REF_DESCRIPTION_CHARS {
        bail!("description 不能超过 {MAX_REF_DESCRIPTION_CHARS} 个字符");
    }
    if description.contains('\n') || description.contains('\r') {
        bail!("description 必须是单行");
    }
    Ok(description.to_string())
}

fn validate_body(content: &str) -> Result<String> {
    if content.trim().is_empty() {
        bail!("content 不能为空");
    }
    validate_body_size(content)?;
    Ok(content.to_string())
}

fn validate_body_size(content: &str) -> Result<()> {
    if content.trim().is_empty() {
        bail!("content 不能为空");
    }
    if content.chars().count() > MAX_REF_CONTENT_CHARS {
        bail!("content 不能超过 {MAX_REF_CONTENT_CHARS} 个字符");
    }
    Ok(())
}

fn write_ref(
    paths: &PishPaths,
    name: &str,
    description: &str,
    body: &str,
) -> Result<MemoryRefMeta> {
    let front = serde_yaml::to_string(&json!({
        "name": name,
        "description": description,
    }))
    .context("序列化记忆引用 frontmatter 失败")?;
    let content = format!("---\n{front}---\n\n{}", body.trim_end());
    let dir = paths.memory_refs();
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("创建记忆引用目录失败: {}", dir.display()))?;
    restrict_dir(&dir);
    let path = dir.join(format!("{name}.md"));
    write_private(&path, content.as_bytes())
        .with_context(|| format!("写入记忆引用失败: {}", path.display()))?;
    Ok(MemoryRefMeta {
        name: name.to_string(),
        description: description.to_string(),
        path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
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

    fn args(action: &str, name: &str) -> MemoryRefManageArgs {
        MemoryRefManageArgs {
            action: action.to_string(),
            name: name.to_string(),
            description: None,
            content: None,
            old_string: None,
            new_string: None,
            replace_all: None,
        }
    }

    #[test]
    fn memory_ref_manage_roundtrip() {
        let root = std::env::temp_dir().join(format!("pish-refs-manage-{}", Uuid::new_v4()));
        let paths = test_paths(&root);

        // create
        let mut create = args("create", "deploy");
        create.description = Some("生产部署主机与回滚".to_string());
        create.content =
            Some("host: 10.0.0.5\nrollback: ./rollback.sh --host 10.0.0.9".to_string());
        let created = manage(&paths, &create).unwrap();
        assert_eq!(created["success"], true);
        assert_eq!(created["name"], "deploy");
        assert_eq!(created["path"], "refs/deploy.md");
        assert_eq!(created["action"], "create");

        let (_, body) = memory_refs::read_ref(&paths, "deploy").unwrap();
        assert!(body.contains("10.0.0.5"), "{body}");

        // patch one exact value
        let mut patch = args("patch", "deploy");
        patch.old_string = Some("10.0.0.5".to_string());
        patch.new_string = Some("10.0.0.6".to_string());
        let patched = manage(&paths, &patch).unwrap();
        assert_eq!(patched["success"], true);
        let (_, body) = memory_refs::read_ref(&paths, "deploy").unwrap();
        assert!(!body.contains("10.0.0.5"), "{body}");
        assert!(body.contains("10.0.0.6"), "{body}");

        // ambiguous patch is refused unless replace_all is set
        let mut ambiguous = args("patch", "deploy");
        ambiguous.old_string = Some("rollback".to_string());
        ambiguous.new_string = Some("revert".to_string());
        let err = manage(&paths, &ambiguous).unwrap_err().to_string();
        assert!(err.contains("old_string is ambiguous"), "{err}");
        ambiguous.replace_all = Some(true);
        let replaced = manage(&paths, &ambiguous).unwrap();
        assert_eq!(replaced["success"], true);

        // append
        let mut append = args("append", "deploy");
        append.content = Some("notes: prefer the blue pool first".to_string());
        let appended = manage(&paths, &append).unwrap();
        assert_eq!(appended["success"], true);
        let (_, body) = memory_refs::read_ref(&paths, "deploy").unwrap();
        assert!(body.contains("prefer the blue pool first"), "{body}");

        // edit description + body
        let mut edit = args("edit", "deploy");
        edit.description = Some("部署主机、回滚与蓝池优先".to_string());
        edit.content = Some("verbatim body v2".to_string());
        let edited = manage(&paths, &edit).unwrap();
        assert_eq!(edited["success"], true);
        let (meta, body) = memory_refs::read_ref(&paths, "deploy").unwrap();
        assert_eq!(meta.description, "部署主机、回滚与蓝池优先");
        assert_eq!(body, "verbatim body v2");

        // delete
        let deleted = manage(&paths, &args("delete", "deploy")).unwrap();
        assert_eq!(deleted["success"], true);
        assert_eq!(deleted["action"], "delete");
        let err = memory_refs::read_ref(&paths, "deploy")
            .unwrap_err()
            .to_string();
        assert!(err.contains("记忆引用不存在: deploy"), "{err}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn create_rejects_duplicates_frontmatter_and_bad_names() {
        let root = std::env::temp_dir().join(format!("pish-refs-create-{}", Uuid::new_v4()));
        let paths = test_paths(&root);
        let mut create = args("create", "one");
        create.description = Some("desc".to_string());
        create.content = Some("body".to_string());
        assert_eq!(manage(&paths, &create).unwrap()["success"], true);

        let mut duplicate = args("create", "one");
        duplicate.description = Some("desc2".to_string());
        duplicate.content = Some("body2".to_string());
        let err = manage(&paths, &duplicate).unwrap_err().to_string();
        assert!(err.contains("记忆引用已存在: one"), "{err}");

        let mut frontmatter = args("create", "two");
        frontmatter.description = Some("desc".to_string());
        frontmatter.content = Some("---\nname: two\n---\nbody".to_string());
        let err = manage(&paths, &frontmatter).unwrap_err().to_string();
        assert!(err.contains("不要包含 frontmatter"), "{err}");

        let mut newline = args("create", "three");
        newline.description = Some("two\nlines".to_string());
        newline.content = Some("body".to_string());
        assert!(manage(&paths, &newline).is_err());

        let mut bad_name = args("create", "Bad Name");
        bad_name.description = Some("desc".to_string());
        bad_name.content = Some("body".to_string());
        assert!(manage(&paths, &bad_name).is_err());

        let err = manage(&paths, &args("rename", "x"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("未知 action: rename"), "{err}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn create_refuses_to_overwrite_unreadable_or_oversize_ref() {
        let root = std::env::temp_dir().join(format!("pish-refs-overwrite-{}", Uuid::new_v4()));
        let paths = test_paths(&root);
        let dir = paths.memory_refs();
        std::fs::create_dir_all(&dir).unwrap();
        let big = format!(
            "---\nname: big\ndescription: big\n---\n\n{}",
            "x".repeat(memory_refs::MAX_REF_BYTES)
        );
        std::fs::write(dir.join("big.md"), &big).unwrap();

        let mut create = args("create", "big");
        create.description = Some("new".to_string());
        create.content = Some("new body".to_string());
        let err = manage(&paths, &create).unwrap_err().to_string();
        assert!(err.contains("无法作为引用读取"), "{err}");
        assert_eq!(
            std::fs::read_to_string(dir.join("big.md")).unwrap(),
            big,
            "create must not overwrite the unreadable file"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
