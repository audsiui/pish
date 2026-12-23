use openai_dive::v1::error::APIError;

use crate::usage::TokenUsage;

/// Why a stream stopped. Mirrors the OpenAI wire values plus a catch-all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinishReason {
    Stop,
    Length,
    ToolCalls,
    ContentFilter,
    Other(String),
}

impl FinishReason {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Stop => "stop",
            Self::Length => "length",
            Self::ToolCalls => "tool_calls",
            Self::ContentFilter => "content_filter",
            Self::Other(value) => value,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatErrorKind {
    Interrupted,
    Timeout,
    Transport,
    Api,
    Stream,
    Unknown,
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ChatError {
    pub kind: ChatErrorKind,
    pub message: String,
    pub status: Option<u16>,
    /// True once visible text or tool-call fragments reached the turn. Retrying
    /// after that would duplicate output, so the retry policy refuses.
    pub emitted: bool,
    /// Usage reported before the request ended. A cancelled or timed-out stream
    /// may have consumed tokens without producing an `AssistantTurn`.
    pub usage: Option<TokenUsage>,
}

impl ChatError {
    pub fn interrupted() -> Self {
        Self {
            kind: ChatErrorKind::Interrupted,
            message: "对话已中断".to_string(),
            status: None,
            emitted: false,
            usage: None,
        }
    }

    #[cfg(test)]
    pub fn is_retryable(&self) -> bool {
        match self.kind {
            ChatErrorKind::Interrupted => false,
            ChatErrorKind::Timeout | ChatErrorKind::Transport | ChatErrorKind::Stream => true,
            ChatErrorKind::Api => self.status.map(is_retryable_status).unwrap_or(false),
            ChatErrorKind::Unknown => false,
        }
    }
}

/// Map openai_dive's error enum onto the transport-neutral policy the turn loop
/// has always used. The variants carry no status code except `UnknownError`, so
/// the status is reconstructed from the variant; `ServerError` is reserved by
/// the crate for reqwest transport failures, not HTTP 5xx.
pub(super) fn chat_error(err: APIError, emitted: bool) -> ChatError {
    match err {
        APIError::AuthenticationError(body) => api_error(401, body, emitted),
        APIError::BadRequestError(body) => api_error(400, body, emitted),
        APIError::PermissionError(body) => api_error(403, body, emitted),
        APIError::NotFoundError(body) => api_error(404, body, emitted),
        APIError::GoneError(body) => api_error(410, body, emitted),
        APIError::RateLimitError(body) => api_error(429, body, emitted),
        APIError::InvalidRequestError(body) => api_error(400, body, emitted),
        APIError::UnknownError(status, body) => {
            if status >= 100 {
                api_error(status, body, emitted)
            } else {
                ChatError {
                    kind: ChatErrorKind::Unknown,
                    message: api_body(&body),
                    status: None,
                    emitted,
                    usage: None,
                }
            }
        }
        APIError::ServerError(message) => {
            let lower = message.to_ascii_lowercase();
            let kind = if lower.contains("timed out") || lower.contains("timeout") {
                ChatErrorKind::Timeout
            } else {
                ChatErrorKind::Transport
            };
            ChatError {
                kind,
                message,
                status: None,
                emitted,
                usage: None,
            }
        }
        APIError::StreamError(message) => stream_error(message, emitted),
        APIError::ParseError(message) | APIError::FileError(message) => ChatError {
            kind: ChatErrorKind::Unknown,
            message,
            status: None,
            emitted,
            usage: None,
        },
        APIError::WebSocketError(message) => ChatError {
            kind: ChatErrorKind::Unknown,
            message,
            status: None,
            emitted,
            usage: None,
        },
    }
}

/// Errors delivered inside an SSE stream can carry a real provider error
/// payload (`context_length_exceeded`, quota, auth, rate limit). openai_dive
/// flattens that into `StreamError(text)`; recover the category so the retry
/// policy does not mistake it for a transport interruption.
fn stream_error(message: String, emitted: bool) -> ChatError {
    let lower = message.to_ascii_lowercase();
    let status = if lower.contains("context_length_exceeded")
        || lower.contains("context length")
        || lower.contains("maximum context")
        || lower.contains("too many tokens")
        || lower.contains("prompt is too long")
        || lower.contains("exceeds the context window")
        || lower.contains("reduce the length of the messages")
    {
        Some(400)
    } else if lower.contains("insufficient_quota")
        || lower.contains("insufficient quota")
        || lower.contains("exceeded your current quota")
        || lower.contains("rate_limit_exceeded")
        || lower.contains("rate limit")
        || lower.contains("too many requests")
        || [
            "余额不足",
            "额度不足",
            "配额不足",
            "配额已用尽",
            "额度已用尽",
            "额度已用完",
            "今日额度",
        ]
        .iter()
        .any(|needle| message.contains(needle))
    {
        Some(429)
    } else if lower.contains("invalid_api_key")
        || lower.contains("invalid api key")
        || lower.contains("authentication_error")
    {
        Some(401)
    } else {
        None
    };
    match status {
        Some(status) => ChatError {
            kind: ChatErrorKind::Api,
            message,
            status: Some(status),
            emitted,
            usage: None,
        },
        None => ChatError {
            kind: ChatErrorKind::Stream,
            message,
            status: None,
            emitted,
            usage: None,
        },
    }
}

fn api_error(status: u16, body: String, emitted: bool) -> ChatError {
    ChatError {
        kind: ChatErrorKind::Api,
        message: api_body(&body),
        status: Some(status),
        emitted,
        usage: None,
    }
}

/// Extract the human-readable provider error fields from the JSON body. Some
/// compatible endpoints wrap the object in `error`, others send it directly;
/// non-JSON bodies pass through unchanged.
fn api_body(raw: &str) -> String {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) {
        let error = value.get("error").unwrap_or(&value);
        let mut parts = Vec::new();
        for key in ["message", "type", "code", "param"] {
            if let Some(text) = error.get(key).and_then(serde_json::Value::as_str)
                && !text.trim().is_empty()
            {
                parts.push(text.to_string());
            }
        }
        // Keep structured retry hints; the retry policy parses them from the
        // flattened message.
        for key in ["retry_after", "retry_after_seconds"] {
            match error.get(key) {
                Some(serde_json::Value::Number(number)) => {
                    parts.push(format!("{key}: {number}"));
                }
                Some(serde_json::Value::String(text)) if !text.trim().is_empty() => {
                    parts.push(format!("{key}: {}", text.trim()));
                }
                _ => {}
            }
        }
        if !parts.is_empty() {
            return parts.join(" | ");
        }
    }
    raw.to_string()
}

#[cfg(test)]
pub fn is_retryable_status(status: u16) -> bool {
    matches!(status, 408 | 409 | 425 | 429) || (500..600).contains(&status)
}

pub(crate) fn rejects_reasoning_effort(err: &ChatError) -> bool {
    match err.status {
        Some(status) => reasoning_effort_rejected(status, &err.message.to_lowercase()),
        None => false,
    }
}

pub(super) fn reasoning_effort_rejected(status: u16, body: &str) -> bool {
    rejected_extra_field(status, body, &["reasoning_effort", "reasoning effort"])
}

pub(crate) fn rejects_stream_options(err: &ChatError) -> bool {
    let Some(status) = err.status else {
        return false;
    };
    stream_options_rejected(status, &err.message.to_lowercase())
}

pub(super) fn stream_options_rejected(status: u16, body: &str) -> bool {
    rejected_extra_field(status, body, &["stream_options"])
}

/// True when a 400/422 says the named field is unknown/unsupported. Avoids
/// broad words like bare "extra" or "unknown" that also appear in messages
/// about an invalid *value* (e.g. "extra: invalid reasoning_effort value").
fn rejected_extra_field(status: u16, body: &str, fields: &[&str]) -> bool {
    let body = body.to_ascii_lowercase();
    (status == 400 || status == 422)
        && fields.iter().any(|field| body.contains(field))
        && [
            "not supported",
            "unsupported",
            "unrecognized",
            "unexpected",
            "unknown field",
            "unknown parameter",
            "unexpected parameter",
            "unexpected field",
            "extra parameter",
            "unsupported parameter",
            "extra inputs are not permitted",
            "extra fields not permitted",
        ]
        .iter()
        .any(|needle| body.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_errors_recover_provider_classification() {
        let overflow = chat_error(
            APIError::StreamError("context_length_exceeded maximum context length".into()),
            false,
        );
        assert_eq!(overflow.kind, ChatErrorKind::Api);
        assert_eq!(overflow.status, Some(400));
        assert!(crate::turn_loop::retry::is_context_overflow(
            &overflow.message
        ));
        let quota = chat_error(APIError::StreamError("insufficient_quota".into()), false);
        assert_eq!(quota.kind, ChatErrorKind::Api);
        assert_eq!(quota.status, Some(429));
        let auth = chat_error(APIError::StreamError("invalid_api_key".into()), false);
        assert_eq!(auth.status, Some(401));
        let quota_cn = chat_error(APIError::StreamError("账户余额不足，请充值".into()), false);
        assert_eq!(quota_cn.kind, ChatErrorKind::Api);
        assert_eq!(quota_cn.status, Some(429));
        let generic = chat_error(APIError::StreamError("connection reset".into()), false);
        assert_eq!(generic.kind, ChatErrorKind::Stream);
        assert_eq!(generic.status, None);
    }

    #[test]
    fn value_errors_do_not_disable_optional_fields() {
        assert!(!reasoning_effort_rejected(
            400,
            "extra: invalid reasoning_effort value 'high'"
        ));
        assert!(!stream_options_rejected(
            400,
            "extra: stream_options.include_usage must be true"
        ));
        assert!(reasoning_effort_rejected(
            400,
            "unrecognized request argument supplied: reasoning_effort"
        ));
        assert!(reasoning_effort_rejected(
            400,
            "Unknown parameter: reasoning_effort"
        ));
        assert!(stream_options_rejected(
            400,
            "Extra parameter: stream_options"
        ));
    }

    #[test]
    fn api_body_keeps_structured_retry_after_hint() {
        let body = api_body(
            r#"{"error":{"message":"Rate limit reached","type":"rate_limit_error","retry_after":30}}"#,
        );
        assert!(body.contains("Rate limit reached"), "{body}");
        assert!(body.contains("retry_after: 30"), "{body}");
        assert_eq!(
            crate::turn_loop::retry::retry_after_seconds(&body),
            Some(30)
        );
    }
}
