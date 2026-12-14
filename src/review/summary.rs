use serde_json::Value;

/// Short user-visible description of one successful review write. Errors and
/// no-op calls return None; read-only calls are not part of the summary.
pub(super) fn summarize_action(name: &str, args: &Value, content: &str) -> Option<String> {
    let result: Value = serde_json::from_str(content).ok()?;
    if result.get("error").is_some() || result.get("success") == Some(&Value::Bool(false)) {
        return None;
    }
    match name {
        "memory" => {
            let target = args
                .get("target")
                .and_then(Value::as_str)
                .unwrap_or("memory");
            let label = if target == "user" {
                "用户画像"
            } else {
                "记忆"
            };
            let operations = args
                .get("operations")
                .and_then(Value::as_array)
                .map_or(&[][..], |operations| operations.as_slice());
            let (mut added, mut patched, mut removed) = (0, 0, 0);
            for operation in operations {
                match operation.get("action").and_then(Value::as_str) {
                    Some("add") => added += 1,
                    Some("patch") => patched += 1,
                    Some("remove") => removed += 1,
                    _ => {}
                }
            }
            let mut parts: Vec<String> = Vec::new();
            if added > 0 {
                parts.push(format!("新增 {added} 条"));
            }
            if patched > 0 {
                parts.push(format!("更新 {patched} 条"));
            }
            if removed > 0 {
                parts.push(format!("删除 {removed} 条"));
            }
            if parts.is_empty() {
                return None;
            }
            Some(format!("{label} {}", parts.join("、")))
        }
        "memory_ref_manage" => {
            let action = args
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("?");
            let label = match action.as_str() {
                "create" => "新增引用",
                "edit" | "patch" | "append" => "更新引用",
                "delete" => "删除引用",
                _ => return None,
            };
            Some(format!("记忆引用 {name} {label}"))
        }
        "skill_manage" => {
            let action = args.get("action").and_then(Value::as_str).unwrap_or("");
            let skill = args.get("name").and_then(Value::as_str).unwrap_or("?");
            let label = match action {
                "create" => "新建",
                "edit" | "patch" => "更新",
                "write_file" => "新增文件",
                "remove_file" => "删除文件",
                "delete" => "删除",
                _ => "更新",
            };
            let file = args
                .get("file_path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty());
            match (action, file) {
                ("write_file" | "remove_file", Some(file)) => {
                    Some(format!("技能 {skill} {label} {file}"))
                }
                _ => Some(format!("技能 {skill} {label}")),
            }
        }
        _ => None,
    }
}

pub(super) fn format_review_summary(actions: &[String]) -> String {
    format!("[自审] {}", actions.join("；"))
}
