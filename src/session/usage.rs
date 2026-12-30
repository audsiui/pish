use super::*;
use crate::store::Store;
use crate::usage::TokenUsage;
use anyhow::Result;
use chrono::DateTime;
use chrono::Utc;
use std::sync::Arc;

impl Session {
    pub async fn set_model(&self, store: &Store, model: &str) -> Result<()> {
        store.update_model(&self.id, model).await?;
        self.info.lock().expect("lock poisoned").model = model.to_string();
        Ok(())
    }

    #[cfg(test)]
    pub async fn add_usage(&self, store: &Store, usage: &TokenUsage, cost: f64) -> Result<()> {
        let model = self.model();
        self.add_usage_attributed(store, usage, cost, &model, true)
            .await
    }

    /// Accrue usage onto the session while recording the model actually billed
    /// and whether its price was known at booking time. These snapshots keep
    /// historical attribution and pricing facts stable after model or pricing
    /// changes.
    pub async fn add_usage_attributed(
        &self,
        store: &Store,
        usage: &TokenUsage,
        cost: f64,
        model: &str,
        priced: bool,
    ) -> Result<()> {
        self.add_usage_with_admission(store, usage, cost, None, model, priced)
            .await
    }

    pub async fn add_usage_with_admission(
        &self,
        store: &Store,
        usage: &TokenUsage,
        cost: f64,
        admission_id: Option<&str>,
        model: &str,
        priced: bool,
    ) -> Result<()> {
        store
            .add_usage_with_admission(&self.id, usage, cost, admission_id, model, priced)
            .await?;
        let mut info = self.info.lock().expect("lock poisoned");
        info.prompt_tokens = info.prompt_tokens.saturating_add(usage.prompt_tokens);
        info.completion_tokens = info
            .completion_tokens
            .saturating_add(usage.completion_tokens);
        // Match the database/ledger total, which books the provider's
        // `usage.total_tokens` rather than recomputing it from the breakdown.
        info.total_tokens = info.total_tokens.saturating_add(usage.total_tokens);
        info.cached_tokens = info.cached_tokens.saturating_add(usage.cached_tokens);
        info.reasoning_tokens = info.reasoning_tokens.saturating_add(usage.reasoning_tokens);
        info.estimated_cost_usd += cost;
        Ok(())
    }

    pub fn compression_state(&self) -> (u32, Option<DateTime<Utc>>) {
        (
            *self.compression_failures.lock().expect("lock poisoned"),
            *self
                .compression_cooldown_until
                .lock()
                .expect("lock poisoned"),
        )
    }

    pub async fn set_compression_state(
        &self,
        store: &Store,
        failures: u32,
        cooldown_until: Option<DateTime<Utc>>,
    ) -> Result<()> {
        *self.compression_failures.lock().expect("lock poisoned") = failures;
        *self
            .compression_cooldown_until
            .lock()
            .expect("lock poisoned") = cooldown_until;
        {
            let mut info = self.info.lock().expect("lock poisoned");
            info.compression_failures = failures;
            info.compression_cooldown_until = cooldown_until
                .map(|value| value.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
        }
        let cooldown =
            cooldown_until.map(|value| value.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
        store
            .set_compression_state(&self.id, failures, cooldown.as_deref())
            .await
    }

    pub fn compression_quality_state(&self) -> (u32, bool, Option<String>) {
        (
            *self.compression_ineffective.lock().expect("lock poisoned"),
            *self
                .compression_verdict_pending
                .lock()
                .expect("lock poisoned"),
            self.compression_last_error
                .lock()
                .expect("lock poisoned")
                .clone(),
        )
    }

    pub async fn set_compression_quality(
        &self,
        store: &Store,
        ineffective: u32,
        verdict_pending: bool,
        last_error: Option<&str>,
    ) -> Result<()> {
        *self.compression_ineffective.lock().expect("lock poisoned") = ineffective;
        *self
            .compression_verdict_pending
            .lock()
            .expect("lock poisoned") = verdict_pending;
        *self.compression_last_error.lock().expect("lock poisoned") =
            last_error.map(ToString::to_string);
        {
            let mut info = self.info.lock().expect("lock poisoned");
            info.compression_ineffective = ineffective;
            info.compression_verdict_pending = verdict_pending;
            info.compression_last_error = last_error.map(ToString::to_string);
        }
        store
            .set_compression_quality(&self.id, ineffective, verdict_pending, last_error)
            .await
    }

    /// The next real provider usage decides whether the last summary helped.
    pub async fn apply_compression_verdict(
        &self,
        store: &Store,
        prompt_tokens: u64,
        threshold_tokens: usize,
    ) -> Result<CompressionVerdict> {
        let (mut ineffective, pending, _) = self.compression_quality_state();
        if !pending {
            return Ok(CompressionVerdict::Noop);
        }
        if prompt_tokens < threshold_tokens as u64 {
            self.set_compression_quality(store, 0, false, None).await?;
            return Ok(CompressionVerdict::Effective);
        }
        ineffective = ineffective.saturating_add(1);
        if ineffective >= 2 {
            let (failures, _) = self.compression_state();
            self.set_compression_state(
                store,
                failures,
                Some(Utc::now() + chrono::Duration::seconds(600)),
            )
            .await?;
        }
        self.set_compression_quality(
            store,
            ineffective,
            false,
            Some(&format!(
                "compression ineffective: prompt {prompt_tokens} >= threshold {threshold_tokens}"
            )),
        )
        .await?;
        Ok(CompressionVerdict::Ineffective { count: ineffective })
    }

    /// Replace one message's content in the in-memory snapshot after a prune.
    ///
    /// The rough token count is written in the same step: leaving the old count
    /// would make the pruned row bill its pre-prune size on every budget.
    pub fn replace_message_content(&self, id: &str, content: &str, rough_text_tokens: usize) {
        let mut messages = self.messages.lock().expect("lock poisoned");
        if let Some(message) = messages.iter_mut().find(|message| message.id == id) {
            let message = Arc::make_mut(message);
            message.content = content.to_string();
            message.rough_text_tokens = Some(rough_text_tokens as i64);
        }
    }

    pub async fn set_title(&self, store: &Store, title: &str) -> Result<()> {
        store.update_title(&self.id, title).await?;
        self.info.lock().expect("lock poisoned").title = title.to_string();
        Ok(())
    }
}
