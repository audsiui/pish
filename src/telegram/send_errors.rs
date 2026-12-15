//! What a failed Telegram send means for a resend.
//!
//! Ported from `hermes-agent/plugins/platforms/telegram/telegram_send_errors.py`:
//! the send path must know whether a message *may already be in the chat* before
//! it resends the same text in another shape. A refusal (Telegram parsed and
//! rejected the formatting) or a local error never left the process, so a plain
//! resend cannot duplicate; a timeout or an unreadable answer may have been
//! delivered, so it is reported and retried as-is by the outbox instead.

use std::fmt;

use teloxide::{ApiError, RequestError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SendErrorKind {
    /// Telegram answered with a refusal: `BadRequest`, `Forbidden`, `InvalidToken`, a parse error.
    Refused,
    /// A flood wait: answered, nothing posted, `retry_after` says when.
    Flood,
    /// Connect/pool failure: the request never left.
    Unsent,
    /// Telegram's own 5xx JSON answer.
    ServerError,
    /// The request left and no readable answer came back (timeout, reset, HTML 5xx).
    Lost,
    /// Not a Telegram/transport error (raised before or outside the request).
    Local,
    /// The endpoint itself is unavailable (404 / unknown method): rich messages.
    Unsupported,
}

#[derive(Debug, Clone)]
pub(crate) struct SendError {
    pub kind: SendErrorKind,
    pub message: String,
    pub retry_after: Option<u64>,
}

impl SendError {
    pub(crate) fn new(kind: SendErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            retry_after: None,
        }
    }

    pub(crate) fn from_teloxide(err: &RequestError) -> Self {
        let retry_after = match err {
            RequestError::RetryAfter(seconds) => Some(u64::from(seconds.seconds())),
            _ => None,
        };
        let message = match err {
            RequestError::RetryAfter(_) => "Too Many Requests".to_string(),
            RequestError::Network(err) => {
                format!("A network error: {}", strip_url_suffix(&err.to_string()))
            }
            RequestError::Io(err) => format!("An I/O error: {err}"),
            RequestError::InvalidJson { source, .. } => {
                format!("An error while parsing JSON: {source}")
            }
            other => other.to_string(),
        };
        Self {
            kind: classify_teloxide(err),
            message,
            retry_after,
        }
    }
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)?;
        if let Some(seconds) = self.retry_after {
            // The outbox parses this suffix back into its retry delay.
            write!(f, ": retry after {seconds}s")?;
        }
        Ok(())
    }
}

impl std::error::Error for SendError {}

/// A resend in another shape is only safe when the request certainly failed.
pub(crate) fn fallback_allowed(kind: SendErrorKind) -> bool {
    matches!(
        kind,
        SendErrorKind::Refused | SendErrorKind::Local | SendErrorKind::Unsupported
    )
}

/// reqwest's Display appends ` for url (<url>)`; Telegram bot URLs contain
/// the bot token, so never let that suffix reach logs, chat text, or disk.
fn strip_url_suffix(text: &str) -> String {
    match text.find(" for url (") {
        Some(index) => text[..index].to_string(),
        None => text.to_string(),
    }
}

const REFUSAL_MARKERS: [&str; 5] = [
    "bad request",
    "forbidden",
    "unauthorized",
    "not found",
    "message is too long",
];

const SERVER_MARKERS: [&str; 3] = ["bad gateway", "internal server error", "gateway timeout"];

pub(crate) fn classify_teloxide(err: &RequestError) -> SendErrorKind {
    match err {
        RequestError::Api(ApiError::CantParseEntities(_)) => SendErrorKind::Refused,
        RequestError::Api(ApiError::Unknown(text)) => {
            let lower = text.to_lowercase();
            if REFUSAL_MARKERS.iter().any(|marker| lower.contains(marker)) {
                SendErrorKind::Refused
            } else if SERVER_MARKERS.iter().any(|marker| lower.contains(marker)) {
                SendErrorKind::ServerError
            } else {
                SendErrorKind::Refused
            }
        }
        RequestError::Api(_) | RequestError::MigrateToChatId(_) => SendErrorKind::Refused,
        RequestError::RetryAfter(_) => SendErrorKind::Flood,
        RequestError::Network(err) => {
            if err.is_connect() {
                SendErrorKind::Unsent
            } else {
                SendErrorKind::Lost
            }
        }
        RequestError::InvalidJson { .. } => SendErrorKind::Lost,
        RequestError::Io(_) => SendErrorKind::Local,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use teloxide::types::Seconds;

    #[test]
    fn url_suffix_is_stripped_from_network_errors() {
        assert_eq!(
            strip_url_suffix(
                "error sending request for url (https://api.telegram.org/botSECRET/sendMessage)"
            ),
            "error sending request"
        );
        assert_eq!(strip_url_suffix("simple failure"), "simple failure");
    }

    #[test]
    fn parse_errors_are_refusals() {
        let err = RequestError::Api(ApiError::CantParseEntities(
            "can't parse entities: Unexpected end".to_string(),
        ));
        assert_eq!(classify_teloxide(&err), SendErrorKind::Refused);
        assert!(fallback_allowed(SendErrorKind::Refused));
    }

    #[test]
    fn flood_waits_keep_their_retry_after() {
        let err = RequestError::RetryAfter(Seconds::from_seconds(30));
        let error = SendError::from_teloxide(&err);
        assert_eq!(error.kind, SendErrorKind::Flood);
        assert_eq!(error.retry_after, Some(30));
        assert_eq!(error.to_string(), "Too Many Requests: retry after 30s");
        assert_eq!(
            crate::turn_loop::retry::retry_after_seconds(&error.to_string()),
            Some(30)
        );
        assert!(!fallback_allowed(SendErrorKind::Flood));
    }

    #[test]
    fn unknown_text_separates_refusals_from_server_errors() {
        let gateway = RequestError::Api(ApiError::Unknown("Bad Gateway".to_string()));
        assert_eq!(classify_teloxide(&gateway), SendErrorKind::ServerError);
        let blocked = RequestError::Api(ApiError::BotBlocked);
        assert_eq!(classify_teloxide(&blocked), SendErrorKind::Refused);
        let inconsistent = RequestError::Api(ApiError::Unknown(
            "Bad Request: can't parse entities".to_string(),
        ));
        assert_eq!(classify_teloxide(&inconsistent), SendErrorKind::Refused);
    }

    #[test]
    fn only_certain_failures_fall_back_to_plain_text() {
        let allowed = [
            SendErrorKind::Refused,
            SendErrorKind::Local,
            SendErrorKind::Unsupported,
        ];
        for kind in allowed {
            assert!(fallback_allowed(kind), "{kind:?} should fall back");
        }
        let refused = [
            SendErrorKind::Flood,
            SendErrorKind::Unsent,
            SendErrorKind::ServerError,
            SendErrorKind::Lost,
        ];
        for kind in refused {
            assert!(!fallback_allowed(kind), "{kind:?} may have delivered");
        }
    }

    #[test]
    fn local_errors_never_carry_a_flood_delay() {
        let error = SendError::new(SendErrorKind::Local, "bad request body");
        assert!(error.retry_after.is_none());
        assert_eq!(error.to_string(), "bad request body");
    }
}
