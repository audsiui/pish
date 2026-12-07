use openai_dive::v1::resources::shared::Usage;
use serde::{Deserialize, Serialize};

use crate::config::Config;

/// Token accounting for one model response. Cached prompt tokens are a subset
/// of `prompt_tokens`; reasoning tokens are a subset of `completion_tokens`.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TokenUsage {
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub cached_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
}

impl TokenUsage {
    pub fn new(prompt_tokens: u64, completion_tokens: u64) -> Self {
        Self {
            prompt_tokens,
            completion_tokens,
            total_tokens: prompt_tokens.saturating_add(completion_tokens),
            cached_tokens: 0,
            reasoning_tokens: 0,
        }
    }

    /// OpenAI-compatible usage payload. Missing breakdowns count as zero.
    pub fn from_openai(usage: &Usage) -> Self {
        let cached_tokens = usage
            .prompt_tokens_details
            .as_ref()
            .and_then(|details| details.cached_tokens)
            .map(u64::from)
            .unwrap_or(0);
        let reasoning_tokens = usage
            .completion_tokens_details
            .as_ref()
            .and_then(|details| details.reasoning_tokens)
            .map(u64::from)
            .unwrap_or(0);
        let prompt_tokens = usage.prompt_tokens.map(u64::from).unwrap_or(0);
        let completion_tokens = usage.completion_tokens.map(u64::from).unwrap_or(0);
        // Some compatible endpoints omit `total_tokens`.
        let total_tokens = if usage.total_tokens == 0 {
            prompt_tokens.saturating_add(completion_tokens)
        } else {
            u64::from(usage.total_tokens)
        };
        Self {
            prompt_tokens,
            completion_tokens,
            total_tokens,
            cached_tokens,
            reasoning_tokens,
        }
    }

    pub fn add(&mut self, other: TokenUsage) {
        self.prompt_tokens = self.prompt_tokens.saturating_add(other.prompt_tokens);
        self.completion_tokens = self
            .completion_tokens
            .saturating_add(other.completion_tokens);
        self.total_tokens = self.total_tokens.saturating_add(other.total_tokens);
        self.cached_tokens = self.cached_tokens.saturating_add(other.cached_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(other.reasoning_tokens);
    }

    /// Cost in USD for one response, using per-million-token prices.
    pub fn estimated_cost_usd(&self, price: &ModelPrice) -> f64 {
        estimate_cost(self, price)
    }
}

/// Per-million-token prices for one model. Missing entries are free.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ModelPrice {
    #[serde(default)]
    pub input_per_million: f64,
    #[serde(default)]
    pub output_per_million: f64,
    #[serde(default)]
    pub cached_input_per_million: f64,
}

/// Exact model lookup; an unknown model is free rather than an error.
pub fn price_for(config: &Config, model: &str) -> ModelPrice {
    config.pricing.get(model).cloned().unwrap_or_default()
}

pub fn estimate_cost(usage: &TokenUsage, price: &ModelPrice) -> f64 {
    let cached = usage.cached_tokens.min(usage.prompt_tokens);
    let uncached = usage.prompt_tokens.saturating_sub(cached);
    (uncached as f64 * price.input_per_million
        + cached as f64 * price.cached_input_per_million
        + usage.completion_tokens as f64 * price.output_per_million)
        / 1_000_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_tokens_are_priced_separately() {
        let usage = TokenUsage {
            prompt_tokens: 1_000_000,
            completion_tokens: 500_000,
            total_tokens: 1_500_000,
            cached_tokens: 200_000,
            reasoning_tokens: 0,
        };
        let price = ModelPrice {
            input_per_million: 1.0,
            output_per_million: 2.0,
            cached_input_per_million: 0.5,
        };
        let cost = usage.estimated_cost_usd(&price);
        assert!((cost - 1.9).abs() < 1e-9, "cost was {cost}");
    }

    #[test]
    fn add_saturates_and_keeps_breakdowns() {
        let mut total = TokenUsage::new(10, 5);
        total.add(TokenUsage {
            prompt_tokens: 1,
            completion_tokens: 2,
            total_tokens: 3,
            cached_tokens: 4,
            reasoning_tokens: 5,
        });
        assert_eq!(total.prompt_tokens, 11);
        assert_eq!(total.completion_tokens, 7);
        assert_eq!(total.total_tokens, 18);
        assert_eq!(total.cached_tokens, 4);
        assert_eq!(total.reasoning_tokens, 5);
    }
}
