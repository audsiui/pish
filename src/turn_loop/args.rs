//! Shared handling for tool-call argument text: fence stripping, object
//! parsing and the canonical form used to detect duplicate calls.

use std::borrow::Cow;

use serde_json::Value;

/// Strip a Markdown code fence the model wrapped around a JSON argument block.
pub(crate) fn strip_code_fence(raw: &str) -> &str {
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

/// Parse one tool-call argument string into a JSON object. Empty arguments
/// mean an empty object; anything else that is not an object is an error.
pub(crate) fn parse_object(raw: &str) -> Result<Value, String> {
    let text = strip_code_fence(raw.trim());
    if text.is_empty() {
        return Ok(Value::Object(Default::default()));
    }
    let value: Value =
        serde_json::from_str(text).map_err(|err| format!("arguments parse failed: {err}"))?;
    if !value.is_object() {
        return Err("arguments must be a JSON object".to_string());
    }
    Ok(value)
}

/// Canonical form used as the duplicate-call key. Valid objects are
/// reserialized with sorted keys; anything else falls back to the trimmed wire
/// text so exact malformed duplicates can still be detected.
pub(crate) fn canonical(raw: &str) -> Cow<'_, str> {
    let text = strip_code_fence(raw.trim());
    if text.is_empty() {
        return Cow::Borrowed("{}");
    }
    match serde_json::from_str::<Value>(text) {
        Ok(value) if value.is_object() => {
            Cow::Owned(serde_json::to_string(&value).unwrap_or_else(|_| text.to_string()))
        }
        _ => Cow::Borrowed(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fenced_and_empty_arguments() {
        assert_eq!(
            parse_object("```json\n{\"path\":\"a\"}\n```").unwrap()["path"],
            "a"
        );
        assert_eq!(parse_object("").unwrap(), serde_json::json!({}));
        assert!(parse_object("[1]").unwrap_err().contains("JSON object"));
    }

    #[test]
    fn canonicalizes_key_order_and_whitespace() {
        assert_eq!(
            canonical(r#"{ "b": 2, "a": 1 }"#).as_ref(),
            r#"{"a":1,"b":2}"#
        );
        assert_eq!(canonical("").as_ref(), "{}");
    }

    #[test]
    fn keeps_malformed_text_for_exact_duplicate_detection() {
        assert_eq!(canonical(" {oops ").as_ref(), "{oops");
    }
}
