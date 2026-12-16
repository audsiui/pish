/// Every tool belongs to exactly one toolset. `cron` jobs may select a subset;
/// plain sessions always get all of them.
pub const TOOLSETS: [(&str, &[&str]); 11] = [
    ("terminal", &["terminal", "process"]),
    (
        "file",
        &[
            "read_file",
            "write_file",
            "patch",
            "list_files",
            "search_files",
        ],
    ),
    ("session", &["session_search", "session_delete"]),
    ("skills", &["skill_view", "skills_list", "skill_manage"]),
    (
        "memory",
        &[
            "memory",
            "memory_search",
            "memory_view",
            "memory_list",
            "memory_manage",
        ],
    ),
    ("todo", &["todo_list"]),
    ("vision", &["view_image"]),
    ("messaging", &["send_file"]),
    ("cronjob", &["cronjob_manage"]),
    ("delegation", &["delegate_task"]),
    ("clarify", &["clarify"]),
];

/// Names of every known toolset, for error messages.
pub fn names() -> Vec<&'static str> {
    TOOLSETS.iter().map(|(name, _)| *name).collect()
}

/// Which toolset owns `tool`, if any.
pub fn toolset_of(tool: &str) -> Option<&'static str> {
    TOOLSETS
        .iter()
        .find(|(_, tools)| tools.contains(&tool))
        .map(|(name, _)| *name)
}

/// Validate a list of toolset names.
pub fn resolve(names: &[String]) -> Result<Vec<String>, String> {
    let mut resolved = Vec::with_capacity(names.len());
    for name in names {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        if !TOOLSETS.iter().any(|(known, _)| *known == name) {
            return Err(format!(
                "未知 toolset: {name}（可用: {}）",
                self::names().join(", ")
            ));
        }
        if !resolved.iter().any(|seen| seen == name) {
            resolved.push(name.to_string());
        }
    }
    Ok(resolved)
}

/// Whether `tool` is enabled by an optional toolset selection.
pub fn allows(toolsets: Option<&[String]>, tool: &str) -> bool {
    match toolsets {
        None => true,
        Some(list) => toolset_of(tool).is_some_and(|name| list.iter().any(|item| item == name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_toolset_name_is_valid_and_unique() {
        let mut seen = std::collections::HashSet::new();
        for (name, tools) in TOOLSETS {
            assert!(seen.insert(name), "duplicate toolset: {name}");
            assert!(!tools.is_empty(), "{name} has no tools");
        }
        assert_eq!(names().len(), TOOLSETS.len());
        assert!(names().contains(&"delegation"));
    }

    #[test]
    fn resolve_rejects_unknown_names() {
        assert_eq!(
            resolve(&["file".to_string(), "file".to_string()]).unwrap(),
            vec!["file".to_string()]
        );
        let err = resolve(&["nope".to_string()]).unwrap_err();
        assert!(err.contains("未知 toolset"), "{err}");
        assert!(err.contains("terminal"), "{err}");
    }

    #[test]
    fn allows_matches_selected_toolsets() {
        let file = vec!["file".to_string()];
        assert!(allows(Some(&file), "read_file"));
        assert!(!allows(Some(&file), "terminal"));
        assert!(allows(None, "terminal"));
        assert!(!allows(Some(&[]), "read_file"));
    }
}
