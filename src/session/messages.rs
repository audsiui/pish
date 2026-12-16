use super::*;
use crate::store::MessageMeta;
use crate::store::MessageRow;
use crate::store::NewMessage;
use crate::store::Store;
use anyhow::Result;
use std::sync::Arc;
use uuid::Uuid;

impl Session {
    pub async fn push_message(
        &self,
        store: &Store,
        role: &str,
        content: &str,
    ) -> Result<MessageRow> {
        self.push_message_full(store, role, content, None, None, None)
            .await
    }

    pub async fn push_message_full(
        &self,
        store: &Store,
        role: &str,
        content: &str,
        tool_calls: Option<&str>,
        tool_call_id: Option<&str>,
        name: Option<&str>,
    ) -> Result<MessageRow> {
        self.push_message_meta(
            store,
            role,
            content,
            tool_calls,
            tool_call_id,
            name,
            MessageMeta::default(),
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal helper; a parameter struct would only rename the same values without a second call site to justify it"
    )]
    pub async fn push_message_meta(
        &self,
        store: &Store,
        role: &str,
        content: &str,
        tool_calls: Option<&str>,
        tool_call_id: Option<&str>,
        name: Option<&str>,
        meta: MessageMeta,
    ) -> Result<MessageRow> {
        let id = Uuid::new_v4().to_string();
        let row = store
            .insert_message_with_meta(
                &id,
                &self.id,
                NewMessage {
                    role,
                    content,
                    tool_calls,
                    tool_call_id,
                    name,
                },
                meta,
            )
            .await?;
        self.messages
            .lock()
            .expect("lock poisoned")
            .push(Arc::new(row.clone()));
        self.info.lock().expect("lock poisoned").last_seq = row.seq;
        if row.tool_calls.is_some() {
            self.tool_calls.lock().expect("lock poisoned").insert(
                row.id.clone(),
                Arc::new(crate::transcript::parse_tool_calls(
                    row.tool_calls.as_deref(),
                )),
            );
        }
        Ok(row)
    }

    /// Queue a mid-turn correction. History is mutated only by
    /// [`Self::drain_steering`] at a round boundary, so a user row can never
    /// split an assistant tool-call group.
    pub fn queue_steering(&self, text: &str) -> usize {
        let mut pending = self.steering.lock().expect("lock poisoned");
        pending.push_back(format!("[Steering instruction]\n{text}"));
        pending.len()
    }

    /// Append queued corrections at a safe boundary. Returns how many were
    /// inserted. A failed write leaves the remaining corrections queued.
    pub async fn drain_steering(&self, store: &Store) -> Result<usize> {
        let mut inserted = 0;
        loop {
            let text = self
                .steering
                .lock()
                .expect("lock poisoned")
                .front()
                .cloned();
            let Some(text) = text else {
                break;
            };
            let last_role = self
                .messages
                .lock()
                .expect("lock poisoned")
                .last()
                .map(|message| message.role.clone());
            if last_role.as_deref() == Some("user") {
                // Keep role alternation for strict ChatML endpoints: an appended
                // user correction after the accepted user row would merge into
                // one request. The checkpoint is model-authored, not a user
                // message.
                self.push_message_meta(
                    store,
                    "assistant",
                    "[Steering checkpoint]",
                    None,
                    None,
                    None,
                    MessageMeta {
                        finish_reason: Some("steering".to_string()),
                        ..Default::default()
                    },
                )
                .await?;
            }
            self.push_message_meta(
                store,
                "user",
                &text,
                None,
                None,
                None,
                MessageMeta::default(),
            )
            .await?;
            self.steering.lock().expect("lock poisoned").pop_front();
            inserted += 1;
        }
        Ok(inserted)
    }
}
