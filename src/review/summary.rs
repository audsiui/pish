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
            let count = args
                .get("operations")
                .and_then(Value::as_array)
                .map_or(0, |operations| operations.len());
            Some(format!("{label} +{count} 条"))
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
