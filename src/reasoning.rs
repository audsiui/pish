use openai_dive::v1::resources::shared::ReasoningEffort;

/// Thinking budget a model request may ask for. `Auto` means "inherit":
/// neither the session nor the config forces a level, and the request omits
/// `reasoning_effort` entirely.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningLevel {
    Auto,
    None,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

/// Wire field a turn's reasoning text arrived on. Replaying it on the same
/// field keeps OpenRouter-style endpoints (`reasoning`) and DeepSeek/Kimi
/// (`reasoning_content`) on the carrier each one actually emitted.
///
/// `All` is for injected preset reasoning: the preset cannot know which field
/// the target endpoint will use on the next response, so both are sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasoningCarrier {
    Content,
    Reasoning,
    All,
}

impl ReasoningCarrier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Content => "reasoning_content",
            Self::Reasoning => "reasoning",
            Self::All => "all",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "reasoning_content" => Some(Self::Content),
            "reasoning" => Some(Self::Reasoning),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

impl ReasoningLevel {
    pub const NAMES: &'static str = "auto/none/minimal/low/medium/high/xhigh/max";

    pub fn parse(value: &str) -> Result<Self, String> {
        let normalized = value.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "auto" => Ok(Self::Auto),
            "none" => Ok(Self::None),
            "minimal" => Ok(Self::Minimal),
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "xhigh" => Ok(Self::Xhigh),
            "max" => Ok(Self::Max),
            _ => Err(format!("未知思考等级: {value}（可用: {}）", Self::NAMES)),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }

    /// Wire value for the request body; `Auto` sends nothing.
    pub fn to_effort(self) -> Option<ReasoningEffort> {
        match self {
            Self::Auto => None,
            Self::None => Some(ReasoningEffort::None),
            Self::Minimal => Some(ReasoningEffort::Minimal),
            Self::Low => Some(ReasoningEffort::Low),
            Self::Medium => Some(ReasoningEffort::Medium),
            Self::High => Some(ReasoningEffort::High),
            Self::Xhigh => Some(ReasoningEffort::XHigh),
            Self::Max => Some(ReasoningEffort::Max),
        }
    }

    pub fn is_auto(self) -> bool {
        self == Self::Auto
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasoning_level_parse_is_case_insensitive() {
        assert_eq!(
            ReasoningLevel::parse(" HIGH ").unwrap(),
            ReasoningLevel::High
        );
        assert_eq!(
            ReasoningLevel::parse("xhigh").unwrap(),
            ReasoningLevel::Xhigh
        );
        assert_eq!(ReasoningLevel::parse("Auto").unwrap(), ReasoningLevel::Auto);
        let err = ReasoningLevel::parse("turbo").unwrap_err();
        assert!(err.contains("未知思考等级: turbo"), "{err}");
        assert!(err.contains("xhigh"), "{err}");
    }

    #[test]
    fn reasoning_level_auto_sends_no_effort() {
        assert!(ReasoningLevel::Auto.to_effort().is_none());
        assert!(ReasoningLevel::Auto.is_auto());
        assert_eq!(
            ReasoningLevel::None.to_effort(),
            Some(ReasoningEffort::None)
        );
        assert_eq!(
            ReasoningLevel::High.to_effort(),
            Some(ReasoningEffort::High)
        );
        assert_eq!(ReasoningLevel::Max.to_effort(), Some(ReasoningEffort::Max));
        assert!(!ReasoningLevel::Low.is_auto());
    }

    #[test]
    fn reasoning_carrier_names_round_trip() {
        for carrier in [
            ReasoningCarrier::Content,
            ReasoningCarrier::Reasoning,
            ReasoningCarrier::All,
        ] {
            assert_eq!(ReasoningCarrier::parse(carrier.as_str()), Some(carrier));
        }
        assert_eq!(ReasoningCarrier::parse("unknown"), None);
    }

    #[test]
    fn reasoning_levels_round_trip() {
        for level in [
            ReasoningLevel::Auto,
            ReasoningLevel::None,
            ReasoningLevel::Minimal,
            ReasoningLevel::Low,
            ReasoningLevel::Medium,
            ReasoningLevel::High,
            ReasoningLevel::Xhigh,
            ReasoningLevel::Max,
        ] {
            assert_eq!(ReasoningLevel::parse(level.as_str()).unwrap(), level);
        }
    }
}
