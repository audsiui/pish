//! Conservative, schema-guided repair of string-typed tool arguments.
//!
//! Models routinely emit `"42"` for an integer, `"true"` for a boolean or a
//! JSON-encoded string for an array/object. Only unambiguous values are
//! converted; everything else keeps the model's original value so the tool's
//! own validation still reports the real error.

use serde_json::{Number, Value};

/// Coerce `args` against one tool's parameter schema. A schema without
/// `properties` (or arguments that are not an object) is a no-op.
pub(crate) fn coerce_args(schema: &Value, args: &mut Value) {
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return;
    };
    let Some(args) = args.as_object_mut() else {
        return;
    };
    for (key, value) in args.iter_mut() {
        if let Some(property) = properties.get(key) {
            coerce_value(schema, property, value, 0);
        }
    }
}

fn coerce_value(root: &Value, schema: &Value, value: &mut Value, depth: usize) {
    if depth > 3 {
        return;
    }
    let schema = resolve_ref(root, schema);
    match value {
        Value::String(text) => {
            let Some(kind) = expected_type(schema) else {
                return;
            };
            let Some(mut replacement) = coerce_string(text, kind) else {
                return;
            };
            coerce_value(root, schema, &mut replacement, depth + 1);
            *value = replacement;
        }
        Value::Array(items) => {
            if expected_type(schema) != Some("array") {
                return;
            }
            if let Some(items_schema) = schema.get("items") {
                for item in items {
                    coerce_value(root, items_schema, item, depth + 1);
                }
            }
        }
        Value::Object(fields) => {
            if expected_type(schema) != Some("object") {
                return;
            }
            let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
                return;
            };
            for (key, property) in properties {
                if let Some(field) = fields.get_mut(key) {
                    coerce_value(root, property, field, depth + 1);
                }
            }
        }
        _ => {}
    }
}

fn coerce_string(text: &str, kind: &str) -> Option<Value> {
    match kind {
        "boolean" => match text.trim().to_ascii_lowercase().as_str() {
            "true" => Some(Value::Bool(true)),
            "false" => Some(Value::Bool(false)),
            _ => None,
        },
        "integer" => text
            .trim()
            .parse::<i64>()
            .ok()
            .map(Value::from)
            .or_else(|| text.trim().parse::<u64>().ok().map(Value::from)),
        "number" => text
            .trim()
            .parse::<f64>()
            .ok()
            .and_then(Number::from_f64)
            .map(Value::Number),
        "array" => serde_json::from_str::<Value>(text)
            .ok()
            .filter(Value::is_array),
        "object" => serde_json::from_str::<Value>(text)
            .ok()
            .filter(Value::is_object),
        _ => None,
    }
}

/// The single JSON type a schema expects. Nullable unions and a single-branch
/// `anyOf`/`oneOf` collapse to that type; genuinely ambiguous unions return
/// `None` so no value is guessed.
fn expected_type(schema: &Value) -> Option<&str> {
    match schema.get("type") {
        Some(Value::String(kind)) => Some(kind.as_str()),
        Some(Value::Array(kinds)) => {
            let mut kinds = kinds
                .iter()
                .filter_map(Value::as_str)
                .filter(|kind| *kind != "null");
            let first = kinds.next()?;
            kinds.next().is_none().then_some(first)
        }
        _ => ["anyOf", "oneOf"].iter().find_map(|key| {
            let variants = schema.get(*key)?.as_array()?;
            let mut kinds = variants
                .iter()
                .filter_map(expected_type)
                .filter(|kind| *kind != "null");
            let first = kinds.next()?;
            kinds.next().is_none().then_some(first)
        }),
    }
}

fn resolve_ref<'a>(root: &'a Value, mut schema: &'a Value) -> &'a Value {
    for _ in 0..4 {
        let Some(reference) = schema.get("$ref").and_then(Value::as_str) else {
            break;
        };
        let Some(target) = lookup(root, reference) else {
            break;
        };
        schema = target;
    }
    schema
}

fn lookup<'a>(root: &'a Value, reference: &str) -> Option<&'a Value> {
    let path = reference.strip_prefix("#/")?;
    let mut current = root;
    for token in path.split('/') {
        let token = token.replace("~1", "/").replace("~0", "~");
        current = current.get(token.as_str())?;
    }
    Some(current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn coerces_scalars_containers_and_local_refs() {
        let schema = json!({
            "type": "object",
            "properties": {
                "timeout": {"type": "integer"},
                "background": {"type": "boolean"},
                "ratio": {"type": "number"},
                "todos": {"type": "array", "items": {"$ref": "#/$defs/Todo"}},
                "meta": {"type": "object", "properties": {"count": {"type": "integer"}}}
            },
            "$defs": {
                "Todo": {
                    "type": "object",
                    "properties": {"id": {"type": "string"}, "count": {"type": "integer"}}
                }
            }
        });
        let mut args = json!({
            "timeout": "42",
            "background": "TRUE",
            "ratio": "1.5",
            "todos": "[{\"id\":\"a\",\"count\":\"2\"}]",
            "meta": "{\"count\":\"3\"}"
        });
        coerce_args(&schema, &mut args);
        assert_eq!(args["timeout"], json!(42));
        assert_eq!(args["background"], json!(true));
        assert_eq!(args["ratio"], json!(1.5));
        assert_eq!(args["todos"], json!([{"id": "a", "count": 2}]));
        assert_eq!(args["meta"], json!({"count": 3}));
    }

    #[test]
    fn leaves_ambiguous_or_invalid_values_alone() {
        let schema = json!({
            "type": "object",
            "properties": {
                "timeout": {"type": "integer"},
                "choice": {"type": ["boolean", "integer"]},
                "path": {"type": "string"}
            }
        });
        let mut args = json!({"timeout": "soon", "choice": "1", "path": "42"});
        coerce_args(&schema, &mut args);
        assert_eq!(args["timeout"], json!("soon"));
        assert_eq!(args["choice"], json!("1"));
        assert_eq!(args["path"], json!("42"));
    }

    #[test]
    fn nullable_union_picks_the_non_null_type() {
        let schema = json!({
            "type": "object",
            "properties": {"notify": {"type": ["boolean", "null"]}}
        });
        let mut args = json!({"notify": "false"});
        coerce_args(&schema, &mut args);
        assert_eq!(args["notify"], json!(false));
    }
}
