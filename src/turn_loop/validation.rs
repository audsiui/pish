use super::args;
use super::coerce;
use crate::provider::ToolCall;
use crate::tools::ToolCatalog;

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
    pub content: serde_json::Value,
}

#[derive(Debug, Default)]
pub(crate) struct ValidatedBatch {
    pub valid: Vec<ValidCall>,
    pub invalid: Vec<InvalidCall>,
}

/// Validate normalized tool calls before anything executes.
///
/// `normalize` has already repaired names, dropped duplicates and made ids
/// unique; this pass decides what can run and coerces arguments against the
/// tool schema. An invalid call is answered with a tool-role error instead of
/// being run, so the model can correct itself on the next round.
pub(crate) fn validate(calls: &[ToolCall], catalog: &ToolCatalog) -> ValidatedBatch {
    let mut batch = ValidatedBatch::default();
    for call in calls {
        let id = call.id.clone();
        if call.name.trim().is_empty() {
            batch.invalid.push(InvalidCall {
                id,
                name: call.name.clone(),
                content: serde_json::json!({"error": "unknown tool: "}),
            });
            continue;
        }
        if !catalog.contains(&call.name) {
            batch.invalid.push(InvalidCall {
                id,
                name: call.name.clone(),
                content: serde_json::json!({
                    "error": format!("unknown tool: {}", call.name),
                    "available": catalog.names_sorted(),
                }),
            });
            continue;
        }
        match args::parse_object(&call.arguments) {
            Ok(mut value) => {
                if let Some(schema) = catalog.schema(&call.name) {
                    coerce::coerce_args(schema, &mut value);
                }
                batch.valid.push(ValidCall {
                    id,
                    name: call.name.clone(),
                    args: value,
                });
            }
            Err(error) => batch.invalid.push(InvalidCall {
                id,
                name: call.name.clone(),
                content: serde_json::json!({"error": error}),
            }),
        }
    }
    batch
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ToolCall;
    use crate::tools::ToolCatalog;
    use serde_json::json;

    fn catalog(names: &[&str]) -> ToolCatalog {
        ToolCatalog::test_catalog(names)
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
            &catalog(&["read_file"]),
        );
        assert!(batch.valid.is_empty());
        assert_eq!(batch.invalid.len(), 3);
        assert!(
            batch.invalid[0].content["error"]
                .as_str()
                .unwrap()
                .contains("arguments parse failed")
        );
        assert!(
            batch.invalid[1].content["error"]
                .as_str()
                .unwrap()
                .contains("JSON object")
        );
    }

    #[test]
    fn rejects_unknown_tools_with_available_names() {
        let batch = validate(
            &[
                call("ok", "read_file", "{}"),
                call("x", "no_such_tool", "{}"),
            ],
            &catalog(&["read_file"]),
        );
        assert_eq!(batch.valid.len(), 1);
        assert_eq!(batch.invalid.len(), 1);
        assert_eq!(
            batch.invalid[0].content["error"],
            json!("unknown tool: no_such_tool")
        );
        assert_eq!(batch.invalid[0].content["available"], json!(["read_file"]));
    }

    #[test]
    fn accepts_fenced_and_empty_arguments() {
        let batch = validate(
            &[
                call("1", "read_file", "```json\n{\"path\":\"a\"}\n```"),
                call("2", "read_file", ""),
            ],
            &catalog(&["read_file"]),
        );
        assert_eq!(batch.valid.len(), 2);
        assert_eq!(batch.valid[0].args["path"], "a");
        assert_eq!(batch.valid[1].args, serde_json::json!({}));
    }

    #[test]
    fn coerces_string_arguments_against_the_schema() {
        let catalog = ToolCatalog::test_catalog(&["terminal"]).with_schema(
            "terminal",
            json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string"},
                    "timeout": {"type": "integer"}
                }
            }),
        );
        let batch = validate(
            &[call("1", "terminal", r#"{"command":"ls","timeout":"42"}"#)],
            &catalog,
        );
        assert_eq!(batch.valid.len(), 1);
        assert_eq!(batch.valid[0].args["command"], "ls");
        assert_eq!(batch.valid[0].args["timeout"], json!(42));
    }

    #[test]
    fn coerces_against_the_real_generated_schema() {
        let definitions = crate::tools::definitions_for(None, &[]).unwrap();
        let catalog = ToolCatalog::from_definitions(&definitions);
        let batch = validate(
            &[call(
                "1",
                "terminal",
                r#"{"command":"ls","timeout":"1","background":"true"}"#,
            )],
            &catalog,
        );
        assert_eq!(batch.valid.len(), 1);
        assert_eq!(batch.valid[0].args["timeout"], json!(1));
        assert_eq!(batch.valid[0].args["background"], json!(true));
    }
}
