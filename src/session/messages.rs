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
        self.push_message_meta_with_id(
            store,
            &id,
            role,
            content,
            tool_calls,
            tool_call_id,
            name,
            meta,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal helper; a parameter struct would only rename the same values without a second call site to justify it"
    )]
    pub(super) async fn push_message_meta_with_id(
        &self,
        store: &Store,
        id: &str,
        role: &str,
        content: &str,
        tool_calls: Option<&str>,
        tool_call_id: Option<&str>,
        name: Option<&str>,
        meta: MessageMeta,
    ) -> Result<MessageRow> {
        let row = store
            .insert_message_with_meta(
                id,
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
        self.adopt_message(row.clone());
        Ok(row)
    }

    /// Register a row already persisted by a transactional writer.
    pub(super) fn adopt_message(&self, row: MessageRow) {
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
    }

    async fn cleanup_unreferenced_images(
        &self,
        store: &Store,
        paths: &crate::paths::PishPaths,
        stored: &[crate::attachments::StoredImage],
    ) {
        for image in stored {
            if image.sha256.is_empty() {
                continue;
            }
            match store.image_hash_referenced(&self.id, &image.sha256).await {
                Ok(true) => {}
                Ok(false) => {
                    crate::attachments::remove_stored_image_file(paths, &self.id, image);
                }
                Err(err) => log::warn!("检查插话图片引用失败: {err:#}"),
            }
        }
    }

    /// Append queued corrections at a safe boundary. Returns the inserted
    /// messages for surface updates. A failed write leaves the remaining
    /// corrections queued.
    pub async fn drain_steering(
        &self,
        store: &Store,
        paths: &crate::paths::PishPaths,
        turn_id: &str,
    ) -> Result<Vec<crate::turn::SteeredMessage>> {
        let mut inserted = Vec::new();
        loop {
            let item = self
                .state
                .lock()
                .expect("lock poisoned")
                .steers
                .front()
                .cloned();
            let Some(item) = item else {
                break;
            };
            let last_role = self
                .messages
                .lock()
                .expect("lock poisoned")
                .last()
                .map(|message| message.role.clone());
            let needs_checkpoint = last_role.as_deref() == Some("user");
            let notice = item.kind.is_notice();
            let (content, meta, stored_images) = if notice {
                (
                    item.input.text.clone(),
                    MessageMeta {
                        finish_reason: Some("notice".to_string()),
                        ..Default::default()
                    },
                    Vec::new(),
                )
            } else {
                let stored_images = if item.input.images.is_empty() {
                    Vec::new()
                } else {
                    crate::attachments::save_images(paths, &self.id, &item.input.images)?
                };
                let attachments_json = if stored_images.is_empty() {
                    None
                } else {
                    Some(
                        serde_json::to_string(&stored_images)
                            .expect("StoredImage is always serializable"),
                    )
                };
                (
                    format!("[Steering instruction]\n{}", item.input.text),
                    MessageMeta {
                        finish_reason: Some("steer".to_string()),
                        attachments_json,
                        files_json: crate::attachments::stored_files_json(
                            &item.input.attachments,
                        ),
                        ..Default::default()
                    },
                    stored_images,
                )
            };
            let row = match item.admission_id.as_deref() {
                Some(admission_id) => {
                    let id = Uuid::new_v4().to_string();
                    let checkpoint_id = needs_checkpoint.then(|| Uuid::new_v4().to_string());
                    let delivered = store
                        .deliver_steer_message(
                            &id,
                            checkpoint_id.as_deref(),
                            admission_id,
                            &self.id,
                            turn_id,
                            NewMessage {
                                role: "user",
                                content: &content,
                                tool_calls: None,
                                tool_call_id: None,
                                name: None,
                            },
                            meta,
                        )
                        .await;
                    let delivered = match delivered {
                        Ok(delivered) => delivered,
                        Err(err) => {
                            self.cleanup_unreferenced_images(store, paths, &stored_images)
                                .await;
                            crate::turn_loop::admission::delete_queue_images(
                                paths,
                                &self.id,
                                admission_id,
                            );
                            return Err(err);
                        }
                    };
                    if let Some((checkpoint, row)) = delivered {
                        if let Some(checkpoint) = checkpoint {
                            self.adopt_message(checkpoint);
                        }
                        self.adopt_message(row.clone());
                        crate::turn_loop::admission::delete_queue_images(
                            paths,
                            &self.id,
                            admission_id,
                        );
                        Some(row)
                    } else {
                        // The admission was cancelled (or closed) while the
                        // transaction was running: drop files written for this
                        // cancelled image attachment.
                        self.cleanup_unreferenced_images(store, paths, &stored_images)
                            .await;
                        crate::turn_loop::admission::delete_queue_images(
                            paths,
                            &self.id,
                            admission_id,
                        );
                        None
                    }
                }
                None => {
                    if needs_checkpoint {
                        // Keep role alternation for strict ChatML endpoints: an
                        // appended user correction after the accepted user row
                        // would merge into one request. The checkpoint is
                        // model-authored, not a user message.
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
                    Some(
                        self.push_message_meta(
                            store,
                            "user",
                            &content,
                            None,
                            None,
                            None,
                            meta,
                        )
                        .await?,
                    )
                }
            };
            // Remove the exact item we delivered, even if a cancel raced with
            // the write (the row was rolled back in that case).
            {
                let mut state = self.state.lock().expect("lock poisoned");
                if let Some(position) = state.steers.iter().position(|steer| steer.id == item.id) {
                    state.steers.remove(position);
                }
            }
            if let Some(row) = row {
                inserted.push(crate::turn::SteeredMessage {
                    id: row.id,
                    notice,
                    text: content,
                });
            }
        }
        Ok(inserted)
    }
}
