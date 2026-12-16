use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use super::{ToolRuntime, parse_args, result_json, skills, skills_manage, toolsets};
use crate::paths::PishPaths;
use crate::session::Session;

/// A single reference body may not exceed this size; refs are exact details,
/// not documents.
pub const MAX_REF_BYTES: usize = 100_000;
/// Default description budget for the reference index.
pub const DEFAULT_REF_DESC_LIMIT: usize = 60;

/// One reference discovered in `refs/`.
#[derive(Debug, Clone)]
pub struct MemoryRefMeta {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct MemoryViewArgs {
    /// Reference name (file stem of `refs/<name>.md`).
    pub name: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct MemoryRefsListArgs {}

struct CachedRefDesc {
    modified: Option<std::time::SystemTime>,
    len: u64,
    description: String,
}

static REF_DESC_CACHE: LazyLock<Mutex<HashMap<PathBuf, CachedRefDesc>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Every valid reference file in the flat `refs/` directory, sorted by name.
pub fn scan_refs(paths: &PishPaths) -> Vec<MemoryRefMeta> {
    let dir = paths.memory_refs();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => {
            log::warn!("读取记忆引用目录失败 {}: {err}", dir.display());
            return Vec::new();
        }
    };
    let mut refs = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                log::warn!("读取记忆引用目录项失败 {}: {err}", dir.display());
                continue;
            }
        };
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        if file_type.is_symlink() || !file_type.is_file() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        if file_name.starts_with('.') {
            continue;
        }
        if Path::new(file_name).extension() != Some(std::ffi::OsStr::new("md")) {
            continue;
        }
        let Some(name) = Path::new(file_name)
            .file_stem()
            .and_then(|stem| stem.to_str())
        else {
            continue;
        };
        let Ok(name) = skills_manage::validate_name(name) else {
            continue;
        };
        // The index, list and resolve_ref must agree on the exact file name;
        // a whitespace or case variant would be listed but never resolvable.
        if file_name != format!("{name}.md").as_str() {
            continue;
        }
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        if metadata.len() > MAX_REF_BYTES as u64 {
            continue;
        }
        let path = entry.path();
        let len = metadata.len();
        let modified = metadata.modified().ok();
        let mut cached_description = None;
        if modified.is_some() {
            let cache = REF_DESC_CACHE.lock().expect("lock poisoned");
            if let Some(cached) = cache.get(&path)
                && cached.modified == modified
                && cached.len == len
            {
                cached_description = Some(cached.description.clone());
            }
        }
        let description = match cached_description {
            Some(description) => description,
            None => {
                let text = match std::fs::read_to_string(&path) {
                    Ok(text) => text,
                    Err(_) => continue,
                };
                let description = skills::parse_frontmatter(&text)
                    .description
                    .unwrap_or_default();
                if modified.is_some() {
                    REF_DESC_CACHE.lock().expect("lock poisoned").insert(
                        path.clone(),
                        CachedRefDesc {
                            modified,
                            len,
                            description: description.clone(),
                        },
                    );
                }
                description
            }
        };
        refs.push(MemoryRefMeta {
            name,
            description,
            path,
        });
    }
    refs.sort_by(|left, right| left.name.cmp(&right.name));
    refs
}

/// Resolve one reference name to its canonical file inside the refs directory.
pub fn resolve_ref(paths: &PishPaths, name: &str) -> Result<MemoryRefMeta> {
    let name = skills_manage::validate_name(name)?;
    let missing = || format!("记忆引用不存在: {name}（可用 memory_refs_list() 查看）");
    let dir = paths.memory_refs();
    if !dir.is_dir() {
        bail!("{}", missing());
    }
    let canonical_dir = dir.canonicalize().with_context(missing)?;
    let file_name = format!("{name}.md");
    // Match the exact directory entry rather than the platform's
    // case-insensitive lookup, so scan_refs and resolve_ref agree.
    let present = std::fs::read_dir(&canonical_dir)
        .with_context(missing)?
        .filter_map(|entry| entry.ok())
        .any(|entry| entry.file_name() == std::ffi::OsStr::new(&file_name));
    if !present {
        bail!("{}", missing());
    }
    let path = canonical_dir.join(&file_name);
    if !path.is_file() {
        bail!("{}", missing());
    }
    let path = path.canonicalize().with_context(missing)?;
    if !path.starts_with(&canonical_dir) {
        bail!("记忆引用路径不能跳出引用目录: {}", path.display());
    }
    let metadata = std::fs::metadata(&path)
        .with_context(|| format!("读取记忆引用失败: {}", path.display()))?;
    if metadata.len() > MAX_REF_BYTES as u64 {
        bail!("记忆引用超过 {MAX_REF_BYTES} 字节");
    }
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("读取记忆引用失败: {}", path.display()))?;
    let description = skills::parse_frontmatter(&text)
        .description
        .unwrap_or_default();
    Ok(MemoryRefMeta {
        name,
        description,
        path,
    })
}

pub fn ref_exists(paths: &PishPaths, name: &str) -> bool {
    resolve_ref(paths, name).is_ok()
}

/// Load the meta and the verbatim body (frontmatter and one blank line after
/// it removed).
pub fn read_ref(paths: &PishPaths, name: &str) -> Result<(MemoryRefMeta, String)> {
    let meta = resolve_ref(paths, name)?;
    let text = std::fs::read_to_string(&meta.path)
        .with_context(|| format!("读取记忆引用失败: {}", meta.path.display()))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let body = strip_frontmatter(text).to_string();
    Ok((meta, body))
}

/// Reference name -> clipped description rows listed in an
/// `<available_memory_refs>` index block.
pub fn names_in_prompt(prompt: &str) -> HashMap<String, String> {
    let mut rows = HashMap::new();
    let Some(body) = ref_index_body(prompt) else {
        return rows;
    };
    for line in body.lines() {
        let Some(row) = line.trim().strip_prefix("- ") else {
            continue;
        };
        // The truncated-index footer is not a reference name.
        if row.starts_with('[') {
            continue;
        }
        let (name, description) = row.split_once(": ").unwrap_or((row, ""));
        let name = name.trim();
        if !name.is_empty() {
            rows.insert(name.to_string(), description.trim().to_string());
        }
    }
    rows
}

fn ref_index_body(prompt: &str) -> Option<&str> {
    const OPEN: &str = "<available_memory_refs>";
    const CLOSE: &str = "</available_memory_refs>";
    let start = prompt.find(OPEN)? + OPEN.len();
    let rest = &prompt[start..];
    let end = rest.find(CLOSE)?;
    Some(&rest[..end])
}

fn index_is_truncated(prompt: &str) -> bool {
    ref_index_body(prompt).is_some_and(|body| {
        body.lines()
            .any(|line| line.trim_start().starts_with("- [index truncated"))
    })
}

/// Note appended to the next request when refs changed after the system prompt
/// was built. Emits at most once per change set.
pub fn index_delta_note(
    session: &Session,
    paths: &PishPaths,
    desc_limit: usize,
    max_chars: usize,
) -> Option<String> {
    // A session that cannot load refs must not be told they changed: the hint
    // would name an unavailable tool, and the child prompt intentionally has no
    // memory blocks.
    if session.is_subagent() || !toolsets::allows(session.toolsets().as_deref(), "memory_view") {
        return None;
    }
    let desc_limit = desc_limit.clamp(20, 200);
    let max_chars = max_chars.max(1);
    let current_refs = scan_refs(paths);
    let current: HashMap<String, String> = current_refs
        .iter()
        .map(|meta| {
            (
                meta.name.clone(),
                skills::clip_skill_description(&meta.description, desc_limit),
            )
        })
        .collect();
    let baseline = match session.memory_refs_baseline() {
        Some(baseline) => baseline,
        None => {
            let prompt = session.system_prompt();
            let mut seeded = names_in_prompt(&prompt);
            if index_is_truncated(&prompt) {
                // The prompt hides refs that did not fit its budget. They are
                // not new; fill them from the current set so the next check
                // does not report them as additions.
                for (name, description) in &current {
                    seeded
                        .entry(name.clone())
                        .or_insert_with(|| description.clone());
                }
            }
            session.set_memory_refs_baseline(seeded);
            return None;
        }
    };
    if baseline == current {
        return None;
    }
    session.set_memory_refs_baseline(current.clone());

    let mut added: Vec<(&str, &str)> = current
        .iter()
        .filter(|&(name, _)| !baseline.contains_key(name))
        .map(|(name, description)| (name.as_str(), description.as_str()))
        .collect();
    added.sort_unstable();
    let mut updated: Vec<(&str, &str)> = current
        .iter()
        .filter(|&(name, description)| {
            baseline
                .get(name)
                .is_some_and(|previous| previous != description)
        })
        .map(|(name, description)| (name.as_str(), description.as_str()))
        .collect();
    updated.sort_unstable();
    let mut removed: Vec<&str> = baseline
        .keys()
        .filter(|&name| !current.contains_key(name))
        .map(String::as_str)
        .collect();
    removed.sort_unstable();
    if added.is_empty() && updated.is_empty() && removed.is_empty() {
        return None;
    }

    let mut note = String::from(
        "[System: The memory references available in this conversation changed after its system prompt was built.",
    );
    let mut used = 0usize;
    let mut omitted = false;
    if !added.is_empty() {
        note.push_str(
            "\nNow available (load with memory_view(name) when relevant, like the refs listed in the system prompt):\n",
        );
        for (name, description) in &added {
            if !push_note_row(&mut note, &mut used, max_chars, name, description) {
                omitted = true;
                break;
            }
        }
    }
    if !updated.is_empty() && !omitted {
        note.push_str(
            "\nDescriptions changed (load with memory_view(name) for the current text):\n",
        );
        for (name, description) in &updated {
            if !push_note_row(&mut note, &mut used, max_chars, name, description) {
                omitted = true;
                break;
            }
        }
    }
    if omitted {
        note.push_str("    - [more changes; call memory_refs_list() for the complete list]\n");
    }
    if !removed.is_empty() {
        const MAX_REMOVED_LISTED: usize = 20;
        let shown = removed.len().min(MAX_REMOVED_LISTED);
        note.push_str("\nNo longer available: ");
        note.push_str(&removed[..shown].join(", "));
        if removed.len() > shown {
            note.push_str(&format!(", ... ({} more)", removed.len() - shown));
        }
        note.push('.');
    }
    let note = format!("{}]", note.trim_end());
    Some(note)
}

fn push_note_row(
    note: &mut String,
    used: &mut usize,
    max_chars: usize,
    name: &str,
    description: &str,
) -> bool {
    let line = if description.is_empty() {
        format!("    - {name}")
    } else {
        format!("    - {name}: {description}")
    };
    let cost = line.chars().count() + 1;
    if used.saturating_add(cost) > max_chars {
        return false;
    }
    *used += cost;
    note.push_str(&line);
    note.push('\n');
    true
}

pub async fn memory_view(runtime: &ToolRuntime, args: Value) -> String {
    result_json(memory_view_inner(&runtime.paths, args))
}

pub async fn memory_refs_list(runtime: &ToolRuntime, args: Value) -> String {
    result_json(memory_refs_list_inner(&runtime.paths, args))
}

fn memory_view_inner(paths: &PishPaths, args: Value) -> Result<Value> {
    let args: MemoryViewArgs = parse_args(args).map_err(anyhow::Error::msg)?;
    let (meta, content) = read_ref(paths, &args.name)?;
    Ok(json!({
        "name": meta.name,
        "description": meta.description,
        "path": relative_path(paths, &meta.path, &meta.name),
        "content": content,
    }))
}

fn memory_refs_list_inner(paths: &PishPaths, args: Value) -> Result<Value> {
    let _args: MemoryRefsListArgs = parse_args(args).map_err(anyhow::Error::msg)?;
    let refs = scan_refs(paths)
        .into_iter()
        .map(|meta| json!({ "name": meta.name, "description": meta.description }))
        .collect::<Vec<_>>();
    Ok(json!({ "refs": refs }))
}

/// Path relative to `paths.memories`, with `/` separators. A canonicalized
/// Windows path may carry an extended-length prefix that does not strip, so
/// fall back to the flat ref layout.
fn relative_path(paths: &PishPaths, path: &Path, name: &str) -> String {
    match path.strip_prefix(&paths.memories) {
        Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
        Err(_) => format!("refs/{name}.md"),
    }
}

/// Body after an optional YAML frontmatter block; the file itself when it has
/// none. Removes at most one blank line directly after the closing `---`.
fn strip_frontmatter(text: &str) -> &str {
    let mut chunks = text.split_inclusive('\n');
    let Some(first) = chunks.next() else {
        return text;
    };
    if first.trim() != "---" {
        return text;
    }
    let mut offset = first.len();
    for chunk in chunks {
        offset += chunk.len();
        if chunk.trim() == "---" {
            let mut body = &text[offset..];
            if let Some(rest) = body
                .strip_prefix("\r\n")
                .or_else(|| body.strip_prefix('\n'))
            {
                body = rest;
            }
            return body;
        }
    }
    // No closing delimiter: the whole file is the body.
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::prompt::build_system_prompt;
    use std::path::Path;
    use std::sync::Arc;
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

    fn write_ref(paths: &PishPaths, name: &str, description: &str, body: &str) {
        let dir = paths.memory_refs();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{name}.md")),
            format!("---\nname: {name}\ndescription: {description}\n---\n\n{body}"),
        )
        .unwrap();
    }

    async fn test_manager(paths: &PishPaths, root: &Path) -> crate::session::SessionManager {
        let store = crate::store::Store::open(paths).await.unwrap();
        crate::session::SessionManager::new(
            store,
            root.join("ws"),
            root.join("shell"),
            root.join("attachments"),
        )
    }

    async fn test_session(
        paths: &PishPaths,
        root: &Path,
        prompt: &str,
    ) -> Arc<crate::session::Session> {
        test_manager(paths, root)
            .await
            .create("m", prompt.to_string())
            .await
            .unwrap()
    }

    #[test]
    fn memory_refs_index_keeps_body_out_and_view_returns_it() {
        let root = std::env::temp_dir().join(format!("pish-refs-index-{}", Uuid::new_v4()));
        let paths = test_paths(&root);
        std::fs::create_dir_all(&root).unwrap();
        write_ref(
            &paths,
            "deploy-prod",
            "生产部署主机与回滚（deploy/prod）",
            "dssh 登录 10.0.0.5，回滚用 ./rollback.sh --host 10.0.0.5",
        );
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let prompt = build_system_prompt(
            &paths,
            &Config::default(),
            &workspace,
            "model-x",
            None,
            None,
        );

        assert!(prompt.contains("## Memory references"), "{prompt}");
        assert!(prompt.contains("<available_memory_refs>"), "{prompt}");
        assert!(
            prompt.contains("生产部署主机与回滚（deploy/prod）"),
            "{prompt}"
        );
        assert!(!prompt.contains("10.0.0.5"), "body leaked:\n{prompt}");

        let view = memory_view_inner(&paths, json!({"name": "deploy-prod"})).unwrap();
        let content = view["content"].as_str().unwrap_or_default();
        assert!(content.contains("10.0.0.5"), "{view}");
        assert_eq!(view["path"], "refs/deploy-prod.md");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn memory_refs_index_truncates_and_points_to_list() {
        let root = std::env::temp_dir().join(format!("pish-refs-truncate-{}", Uuid::new_v4()));
        let paths = test_paths(&root);
        std::fs::create_dir_all(&root).unwrap();
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        write_ref(
            &paths,
            "alpha",
            "first reference description that is long enough to eat the budget",
            "a body",
        );
        write_ref(
            &paths,
            "beta",
            "second reference description that is long enough to eat the budget",
            "b body",
        );
        write_ref(
            &paths,
            "gamma",
            "third reference description that is long enough to eat the budget",
            "c body",
        );
        let mut config = Config::default();
        config.memory.ref_index_max_chars = 80;
        let prompt = build_system_prompt(&paths, &config, &workspace, "model-x", None, None);

        assert!(
            prompt.contains("call memory_refs_list() for the complete list"),
            "{prompt}"
        );
        assert!(prompt.contains("  - alpha: "), "{prompt}");
        assert!(
            !prompt.contains("gamma"),
            "every ref fit the budget:\n{prompt}"
        );
        assert!(!prompt.contains("c body"), "body leaked:\n{prompt}");

        let list = memory_refs_list_inner(&paths, json!({})).unwrap();
        let names = list["refs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["name"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["alpha", "beta", "gamma"]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn names_in_prompt_reads_the_ref_index_block() {
        let prompt = "## Memory references\n\n<available_memory_refs>\n  - beta: nested thing\n  - gamma\n  - [index truncated — call memory_refs_list() for the complete list]\n</available_memory_refs>\n\nOnly proceed.";
        let rows = names_in_prompt(prompt);
        assert_eq!(rows.get("beta").map(String::as_str), Some("nested thing"));
        assert_eq!(rows.get("gamma").map(String::as_str), Some(""));
        assert_eq!(rows.len(), 2, "footer is not a name: {rows:?}");
        assert!(names_in_prompt("no index here").is_empty());
    }

    #[tokio::test]
    async fn memory_refs_delta_note_is_emitted_once() {
        let root = std::env::temp_dir().join(format!("pish-refs-delta-{}", Uuid::new_v4()));
        let paths = test_paths(&root);
        paths.ensure().unwrap();
        write_ref(&paths, "a", "first", "body a");
        let prompt = "## Memory references\n\n<available_memory_refs>\n  - a: first\n</available_memory_refs>\n";
        let session = test_session(&paths, &root, prompt).await;

        // The first call only reads the baseline out of the stored prompt.
        assert!(index_delta_note(&session, &paths, 60, 2_000).is_none());
        assert_eq!(
            session.memory_refs_baseline(),
            Some(HashMap::from([("a".to_string(), "first".to_string())])),
            "baseline comes from the prompt's index"
        );

        write_ref(&paths, "b", "second", "body b");
        let note = index_delta_note(&session, &paths, 60, 2_000).expect("an addition must notify");
        assert!(note.contains("Now available"), "{note}");
        assert!(note.contains("    - b: second"), "{note}");
        assert!(!note.contains("No longer available"), "{note}");
        assert!(
            index_delta_note(&session, &paths, 60, 2_000).is_none(),
            "only once"
        );

        std::fs::remove_file(paths.memory_refs().join("b.md")).unwrap();
        let note = index_delta_note(&session, &paths, 60, 2_000).expect("a removal must notify");
        assert!(note.contains("No longer available: b."), "{note}");
        assert!(!note.contains("Now available"), "{note}");

        // A description-only change alters the index key without changing names.
        write_ref(&paths, "a", "first updated", "body a");
        let note = index_delta_note(&session, &paths, 60, 2_000)
            .expect("a description change must notify");
        assert!(note.contains("Descriptions changed"), "{note}");
        assert!(note.contains("    - a: first updated"), "{note}");
        assert!(!note.contains("Now available"), "{note}");
        assert!(index_delta_note(&session, &paths, 60, 2_000).is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn truncated_index_does_not_report_hidden_refs_as_changes() {
        let root = std::env::temp_dir().join(format!("pish-refs-truncated-{}", Uuid::new_v4()));
        let paths = test_paths(&root);
        paths.ensure().unwrap();
        write_ref(&paths, "alpha", "first", "a body");
        write_ref(&paths, "beta", "second", "b body");
        write_ref(&paths, "gamma", "third", "c body");
        let prompt = "## Memory references\n\n<available_memory_refs>\n  - alpha: first\n  - beta: second\n  - [index truncated — call memory_refs_list() for the complete list]\n</available_memory_refs>\n";
        let session = test_session(&paths, &root, prompt).await;

        assert!(index_delta_note(&session, &paths, 60, 400).is_none());
        let baseline = session.memory_refs_baseline().unwrap();
        assert_eq!(baseline.len(), 3, "hidden refs are seeded: {baseline:?}");
        assert!(
            index_delta_note(&session, &paths, 60, 400).is_none(),
            "hidden refs are not additions"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn delta_note_rows_are_budgeted() {
        let root = std::env::temp_dir().join(format!("pish-refs-budget-{}", Uuid::new_v4()));
        let paths = test_paths(&root);
        paths.ensure().unwrap();
        let session = test_session(&paths, &root, "no ref index yet").await;
        assert!(index_delta_note(&session, &paths, 60, 60).is_none());

        write_ref(
            &paths,
            "alpha",
            "a description long enough to exceed the budget",
            "a",
        );
        write_ref(
            &paths,
            "beta",
            "b description long enough to exceed the budget",
            "b",
        );
        let note = index_delta_note(&session, &paths, 60, 60).expect("additions must notify");
        assert!(note.contains("more changes"), "{note}");
        assert!(
            !note.contains("    - beta: "),
            "later rows are omitted after the budget: {note}"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn delta_note_skips_sessions_that_cannot_load_refs() {
        let root = std::env::temp_dir().join(format!("pish-refs-gate-{}", Uuid::new_v4()));
        let paths = test_paths(&root);
        paths.ensure().unwrap();
        write_ref(&paths, "a", "first", "body a");
        let manager = test_manager(&paths, &root).await;
        let workspace = root.join("ws");

        let limited = manager
            .create_with_kind(
                "m",
                "system".to_string(),
                workspace.clone(),
                Some(vec!["file".to_string()]),
                "",
                "user",
            )
            .await
            .unwrap();
        assert!(index_delta_note(&limited, &paths, 60, 2_000).is_none());
        assert!(
            limited.memory_refs_baseline().is_none(),
            "gated before seeding"
        );

        let subagent = manager
            .create_with_kind("m", "system".to_string(), workspace, None, "", "subagent")
            .await
            .unwrap();
        assert!(index_delta_note(&subagent, &paths, 60, 2_000).is_none());
        assert!(subagent.memory_refs_baseline().is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn strip_frontmatter_removes_one_blank_line_only() {
        assert_eq!(strip_frontmatter("plain body"), "plain body");
        assert_eq!(strip_frontmatter("---\nname: x\n---\n\nBody\n"), "Body\n");
        assert_eq!(strip_frontmatter("---\nname: x\n---\nBody"), "Body");
        assert_eq!(strip_frontmatter("---\nname: x\n---\n\n\nBody"), "\nBody");
        assert_eq!(strip_frontmatter("\u{feff}plain"), "\u{feff}plain");
    }

    #[test]
    fn resolve_ref_rejects_missing_escaping_and_oversize() {
        let root = std::env::temp_dir().join(format!("pish-refs-resolve-{}", Uuid::new_v4()));
        let paths = test_paths(&root);
        write_ref(&paths, "ok", "fine", "body");
        assert_eq!(resolve_ref(&paths, "ok").unwrap().name, "ok");
        assert!(
            !resolve_ref(&paths, "missing")
                .unwrap_err()
                .to_string()
                .contains("io error"),
            "missing error is the literal message"
        );
        assert!(resolve_ref(&paths, "Bad Name").is_err());
        let big = format!(
            "---\nname: big\ndescription: big\n---\n\n{}",
            "x".repeat(MAX_REF_BYTES)
        );
        std::fs::write(paths.memory_refs().join("big.md"), big).unwrap();
        assert!(resolve_ref(&paths, "big").is_err());
        assert!(!ref_exists(&paths, "big"));

        std::fs::write(
            paths.memory_refs().join("upper.MD"),
            "---\nname: upper\ndescription: upper\n---\n\nbody",
        )
        .unwrap();
        assert!(resolve_ref(&paths, "upper").is_err());
        assert!(
            scan_refs(&paths).iter().all(|meta| meta.name != "upper"),
            "case variant must not enter the index"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
