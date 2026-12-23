use anyhow::{Result, bail};

/// The surface a conversation or delivery belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelKind {
    WebUi,
    Telegram,
    Local,
}

impl ChannelKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WebUi => "webui",
            Self::Telegram => "telegram",
            Self::Local => "local",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "webui" => Some(Self::WebUi),
            "telegram" => Some(Self::Telegram),
            "local" => Some(Self::Local),
            _ => None,
        }
    }
}

/// Whether a persisted session is a live WebUI user conversation.
///
/// Cron runs and subagents inherit their parent's channel, but they are not
/// interactive conversations: no WebUI list/detail/search surface may treat
/// them as one.
pub fn is_webui_conversation(channel: &str, kind: &str) -> bool {
    channel == ChannelKind::WebUi.as_str() && !matches!(kind, "cron" | "subagent")
}

/// Where a live turn came from, including the peer id needed to answer it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelRoute {
    WebUi { session_id: String },
    Telegram { chat_id: i64 },
    Local,
}

impl ChannelRoute {
    /// Parse a persisted wire value (`webui:<id>`, `telegram:<chat>`, `local`).
    pub fn parse_wire(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        if raw == "local" {
            return Some(Self::Local);
        }
        if let Some(session_id) = raw.strip_prefix("webui:")
            && !session_id.is_empty()
        {
            return Some(Self::WebUi {
                session_id: session_id.to_string(),
            });
        }
        if let Some(chat) = raw.strip_prefix("telegram:")
            && let Ok(chat_id) = chat.parse::<i64>()
        {
            return Some(Self::Telegram { chat_id });
        }
        None
    }

    pub fn as_wire(&self) -> String {
        match self {
            Self::WebUi { session_id } => format!("webui:{session_id}"),
            Self::Telegram { chat_id } => format!("telegram:{chat_id}"),
            Self::Local => "local".to_string(),
        }
    }

    pub fn kind(&self) -> ChannelKind {
        match self {
            Self::WebUi { .. } => ChannelKind::WebUi,
            Self::Telegram { .. } => ChannelKind::Telegram,
            Self::Local => ChannelKind::Local,
        }
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "typed route helper kept for channel adapters")
    )]
    pub fn webui_session_id(&self) -> Option<&str> {
        match self {
            Self::WebUi { session_id } => Some(session_id),
            _ => None,
        }
    }

    pub fn telegram_chat_id(&self) -> Option<i64> {
        match self {
            Self::Telegram { chat_id } => Some(*chat_id),
            _ => None,
        }
    }

    /// Value exported to child shells as `PISH_ORIGIN`.
    pub fn shell_origin(&self) -> String {
        self.as_wire()
    }
}

/// Delivery destination for a background result such as a cron run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryTarget {
    Local,
    Telegram,
    WebUi,
}

impl DeliveryTarget {
    /// Parse canonical targets plus legacy wildcard channel values.
    pub fn parse(raw: &str) -> Result<Self> {
        let raw = raw.trim();
        if raw.is_empty() {
            bail!("投递目标不能为空");
        }
        if let Some(kind) = ChannelKind::parse(raw) {
            return Ok(match kind {
                ChannelKind::Local => Self::Local,
                ChannelKind::Telegram => Self::Telegram,
                ChannelKind::WebUi => Self::WebUi,
            });
        }
        if raw.starts_with("telegram:") && raw.len() > "telegram:".len() {
            return Ok(Self::Telegram);
        }
        if raw.starts_with("webui:") && raw.len() > "webui:".len() {
            return Ok(Self::WebUi);
        }
        bail!("未知投递目标: {raw}")
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Telegram => "telegram",
            Self::WebUi => "webui",
        }
    }

    pub fn channel_kind(self) -> ChannelKind {
        match self {
            Self::Local => ChannelKind::Local,
            Self::Telegram => ChannelKind::Telegram,
            Self::WebUi => ChannelKind::WebUi,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_wire_roundtrip_and_legacy_delivery_parse() {
        let webui = ChannelRoute::WebUi {
            session_id: "abc".to_string(),
        };
        assert_eq!(webui.as_wire(), "webui:abc");
        assert_eq!(ChannelRoute::parse_wire("webui:abc"), Some(webui.clone()));
        assert_eq!(webui.webui_session_id(), Some("abc"));
        assert_eq!(webui.telegram_chat_id(), None);
        assert_eq!(webui.kind(), ChannelKind::WebUi);
        assert_eq!(webui.shell_origin(), "webui:abc");

        let telegram = ChannelRoute::Telegram { chat_id: 42 };
        assert_eq!(telegram.as_wire(), "telegram:42");
        assert_eq!(
            ChannelRoute::parse_wire("telegram:42"),
            Some(telegram.clone())
        );
        assert_eq!(telegram.telegram_chat_id(), Some(42));
        assert_eq!(telegram.webui_session_id(), None);
        assert_eq!(telegram.kind(), ChannelKind::Telegram);
        assert_eq!(telegram.shell_origin(), "telegram:42");

        let local = ChannelRoute::Local;
        assert_eq!(local.as_wire(), "local");
        assert_eq!(ChannelRoute::parse_wire("local"), Some(local.clone()));
        assert_eq!(local.kind(), ChannelKind::Local);
        assert_eq!(ChannelRoute::parse_wire("webui:"), None);
        assert_eq!(ChannelRoute::parse_wire("telegram:x"), None);
        assert_eq!(ChannelRoute::parse_wire("cli"), None);

        assert_eq!(
            DeliveryTarget::parse("webui").unwrap(),
            DeliveryTarget::WebUi
        );
        assert_eq!(
            DeliveryTarget::parse("webui:abc").unwrap(),
            DeliveryTarget::WebUi
        );
        assert_eq!(
            DeliveryTarget::parse("telegram").unwrap(),
            DeliveryTarget::Telegram
        );
        assert_eq!(
            DeliveryTarget::parse("telegram:42").unwrap(),
            DeliveryTarget::Telegram
        );
        assert_eq!(
            DeliveryTarget::parse("local").unwrap(),
            DeliveryTarget::Local
        );
        assert_eq!(DeliveryTarget::WebUi.as_str(), "webui");
        assert_eq!(DeliveryTarget::WebUi.channel_kind(), ChannelKind::WebUi);
        assert_eq!(
            DeliveryTarget::Telegram.channel_kind(),
            ChannelKind::Telegram
        );
        assert_eq!(DeliveryTarget::Local.channel_kind(), ChannelKind::Local);
        assert!(DeliveryTarget::parse("").is_err());
        assert!(DeliveryTarget::parse("webui:").is_err());
        assert!(DeliveryTarget::parse("telegram:").is_err());
        assert!(DeliveryTarget::parse("other").is_err());

        assert_eq!(ChannelKind::parse("webui"), Some(ChannelKind::WebUi));
        assert_eq!(ChannelKind::parse("telegram"), Some(ChannelKind::Telegram));
        assert_eq!(ChannelKind::parse("local"), Some(ChannelKind::Local));
        assert_eq!(ChannelKind::parse("webui:abc"), None);
    }
}
