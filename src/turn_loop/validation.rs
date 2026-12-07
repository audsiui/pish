use std::collections::HashSet;
use uuid::Uuid;

use crate::provider::ToolCall;

#[derive(Debug, Clone)]
pub(crate) struct ValidCall {
    pub id: String,
    pub name: String,
    pub args: serde_json::Value,
}

#[derive(Debug, Clone)]
pub(crate) struct InvalidCall {
    pub id: String,
    pub name: String,
    pub error: String,
}

#[derive(Debug, Default)]
pub(crate) struct ValidatedBatch {
    pub valid: Vec<ValidCall>,
    pub invalid: Vec<InvalidCall>,
}

/// Validate tool calls before anything executes.
///
/// An invalid call is answered with a tool-role error instead of being run, so
/// the model can correct itself on the next round.
pub(crate) fn validate(calls: &[ToolCall], allowed_tool_names: &HashSet<String>) -> ValidatedBatch {
    let mut batch = ValidatedBatch::default();
    let mut seen = HashSet::new();
    for (index, call) in calls.iter().enumerate() {
        let id = if call.id.trim().is_empty() {
            format!("call-{index}-{}", Uuid::new_v4())
        } else {
            call.id.clone()
        };
        if !seen.insert(id.clone()) {
            batch.invalid.push(InvalidCall {
                id,
                name: call.name.clone(),
                error: "duplicate tool_call_id".to_string(),
            });
            continue;
        }
        if call.name.trim().is_empty() {
            batch.invalid.push(InvalidCall {
                id,
                name: call.name.clone(),
                error: "unknown tool: ".to_string(),
            });
            continue;
        }
        if !allowed_tool_names.contains(call.name.as_str()) {
            batch.invalid.push(InvalidCall {
                id,
                name: call.name.clone(),
                error: format!("unknown tool: {}", call.name),
            });
            continue;
        }
        match parse_arguments(&call.arguments) {
            Ok(args) => {
                batch.valid.push(ValidCall {
                    id,
                    name: call.name.clone(),
                    args,
                });
            }
            Err(error) => batch.invalid.push(InvalidCall {
                id,
                name: call.name.clone(),
                error,
            }),
        }
    }
    batch
}

fn parse_arguments(raw: &str) -> Result<serde_json::Value, String> {
    let text = strip_code_fence(raw.trim());
    if text.is_empty() {
        return Ok(serde_json::json!({}));
    }
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|err| format!("arguments parse failed: {err}"))?;
    if !value.is_object() {
        return Err("arguments must be a JSON object".to_string());
    }
    Ok(value)
}

fn strip_code_fence(raw: &str) -> &str {
    let Some(rest) = raw.strip_prefix("```") else {
        return raw;
    };
    let rest = rest
        .strip_prefix("json")
        .or_else(|| rest.strip_prefix("JSON"))
        .unwrap_or(rest);
    let rest = match rest.find('\n') {
        Some(position) => &rest[position + 1..],
        None => rest,
    };
    let rest = rest.trim_end();
    rest.strip_suffix("```").map(str::trim_end).unwrap_or(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed(names: &[&str]) -> HashSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    fn call(id: &str, name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            name: name.to_string(),
            arguments: arguments.to_string(),
        }
    }

    #[test]
    fn rejects_bad_json_and_non_objects() {
        let batch = validate(
            &[
                call("1", "read_file", "{\"path\":"),
                call("2", "read_file", "[\"x\"]"),
                call("3", "read_file", "\"text\""),
            ],
            &allowed(&["read_file"]),
        );
        assert!(batch.valid.is_empty());
        assert_eq!(batch.invalid.len(), 3);
        assert!(batch.invalid[0].error.contains("arguments parse failed"));
        assert!(batch.invalid[1].error.contains("JSON object"));
    }

    #[test]
    fn rejects_unknown_tools_and_duplicate_ids() {
        let batch = validate(
            &[
                call("dup", "read_file", "{}"),
                call("dup", "read_file", "{}"),
                call("x", "no_such_tool", "{}"),
            ],
            &allowed(&["read_file"]),
        );
        assert_eq!(batch.valid.len(), 1);
        assert_eq!(batch.invalid.len(), 2);
        assert_eq!(batch.invalid[0].error, "duplicate tool_call_id");
        assert_eq!(batch.invalid[1].error, "unknown tool: no_such_tool");
    }

    #[test]
    fn accepts_fenced_and_empty_arguments() {
        let batch = validate(
            &[
                call("1", "read_file", "```json\n{\"path\":\"a\"}\n```"),
                call("2", "read_file", ""),
            ],
            &allowed(&["read_file"]),
        );
        assert_eq!(batch.valid.len(), 2);
        assert_eq!(batch.valid[0].args["path"], "a");
        assert_eq!(batch.valid[1].args, serde_json::json!({}));
    }
}
