use super::*;
use crate::store::Store;
use anyhow::Result;

impl Session {
    pub fn reasoning_level(
        &self,
        global: Option<crate::reasoning::ReasoningLevel>,
    ) -> Option<crate::reasoning::ReasoningLevel> {
        let stored = self
            .info
            .lock()
            .expect("lock poisoned")
            .reasoning_effort
            .clone();
        match stored {
            Some(value) => match crate::reasoning::ReasoningLevel::parse(&value) {
                Ok(level) if !level.is_auto() => Some(level),
                _ => global,
            },
            None => global,
        }
    }

    pub async fn set_reasoning_effort(
        &self,
        store: &Store,
        level: Option<crate::reasoning::ReasoningLevel>,
    ) -> Result<()> {
        let level = level.filter(|level| !level.is_auto());
        let stored = level.map(|level| level.as_str().to_string());
        store
            .update_reasoning_effort(&self.id, stored.as_deref())
            .await?;
        self.info.lock().expect("lock poisoned").reasoning_effort = stored;
        Ok(())
    }
}
