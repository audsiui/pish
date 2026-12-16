use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use tokio::sync::{RwLock, broadcast};

use crate::webui::protocol::{
    AssistantMessage, AssistantPart, AssistantRole, AssistantState, ClarifyState,
    ConversationEvent, ConversationMeta, NotificationInfo, PendingClarify, SequencedEvent,
    ToolStatus, UserMessage,
};

const RING_CAPACITY: usize = 512;
const BROADCAST_CAPACITY: usize = 2048;

#[derive(Debug, Clone)]
pub enum HubBroadcast {
    Upsert {
        conversation: ConversationMeta,
    },
    Removed {
        id: String,
    },
    Conversation {
        conversation_id: String,
        seq: u64,
        event: ConversationEvent,
    },
    Notification {
        notification: NotificationInfo,
        unread_count: u64,
    },
}

#[derive(Debug, Clone)]
pub struct LiveConversation {
    pub user: Option<UserMessage>,
    pub assistant: AssistantMessage,
}

#[derive(Default)]
struct ConversationStream {
    seq: u64,
    ring: VecDeque<SequencedEvent>,
    live: Option<LiveConversation>,
}

#[derive(Default)]
struct HubInner {
    streams: HashMap<String, ConversationStream>,
}

pub struct WebuiHub {
    inner: Mutex<HubInner>,
    sender: broadcast::Sender<HubBroadcast>,
    /// Serializes conversation snapshot reads against event publication so a
    /// snapshot and its returned cursor describe one consistent point.
    event_gate: RwLock<()>,
}

impl WebuiHub {
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            inner: Mutex::new(HubInner::default()),
            sender,
            event_gate: RwLock::new(()),
        }
    }

    /// Hold this while reading a conversation snapshot and its cursor. Event
    /// publication waits for the guard to drop, then becomes a queued frame
    /// with a seq above the returned cursor.
    pub async fn begin_snapshot(&self) -> tokio::sync::RwLockWriteGuard<'_, ()> {
        self.event_gate.write().await
    }

    pub fn subscribe_broadcast(&self) -> broadcast::Receiver<HubBroadcast> {
        self.sender.subscribe()
    }

    pub fn publish_upsert(&self, conversation: ConversationMeta) {
        let _ = self.sender.send(HubBroadcast::Upsert { conversation });
    }

    pub fn remove_stream(&self, id: &str) {
        self.inner.lock().expect("lock poisoned").streams.remove(id);
    }

    pub fn publish_removed(&self, id: String) {
        self.remove_stream(&id);
        let _ = self.sender.send(HubBroadcast::Removed { id });
    }

    pub fn publish_notification(&self, notification: NotificationInfo, unread_count: u64) {
        let _ = self.sender.send(HubBroadcast::Notification {
            notification,
            unread_count,
        });
    }

    pub async fn publish_event(&self, conversation_id: &str, event: ConversationEvent) -> u64 {
        let _read = self.event_gate.read().await;
        let seq = {
            let mut inner = self.inner.lock().expect("lock poisoned");
            let stream = inner
                .streams
                .entry(conversation_id.to_string())
                .or_default();
            stream.seq = stream.seq.saturating_add(1);
            let seq = stream.seq;
            apply_live_event(stream, &event);
            stream.ring.push_back(SequencedEvent {
                seq,
                event: event.clone(),
            });
            while stream.ring.len() > RING_CAPACITY {
                stream.ring.pop_front();
            }
            seq
        };
        let _ = self.sender.send(HubBroadcast::Conversation {
            conversation_id: conversation_id.to_string(),
            seq,
            event,
        });
        seq
    }

    /// Returns `(latest_seq, replay, replay_gap)` for a subscription cursor.
    pub fn subscribe_cursor(
        &self,
        conversation_id: &str,
        since_seq: Option<u64>,
    ) -> (u64, Vec<SequencedEvent>, bool) {
        let mut inner = self.inner.lock().expect("lock poisoned");
        let Some(stream) = inner.streams.get_mut(conversation_id) else {
            return (0, Vec::new(), false);
        };
        let latest = stream.seq;
        let Some(previous) = since_seq else {
            return (latest, Vec::new(), false);
        };
        if previous >= latest {
            return (latest, Vec::new(), false);
        }
        let first = stream.ring.front().map(|entry| entry.seq);
        let gap = match first {
            Some(first) => previous.saturating_add(1) < first,
            None => previous < latest,
        };
        if gap {
            return (latest, Vec::new(), true);
        }
        let replay = stream
            .ring
            .iter()
            .filter(|entry| entry.seq > previous)
            .cloned()
            .collect();
        (latest, replay, false)
    }

    pub fn live(&self, conversation_id: &str) -> Option<LiveConversation> {
        self.inner
            .lock()
            .expect("lock poisoned")
            .streams
            .get(conversation_id)
            .and_then(|stream| stream.live.clone())
    }
}

impl Default for WebuiHub {
    fn default() -> Self {
        Self::new()
    }
}

fn finalize_reasoning(parts: &mut [AssistantPart]) {
    for part in parts.iter_mut() {
        if let AssistantPart::Reasoning { streaming, .. } = part {
            *streaming = false;
        }
    }
}

fn apply_live_event(stream: &mut ConversationStream, event: &ConversationEvent) {
    match event {
        ConversationEvent::UserMessage { message } => {
            stream.live = Some(LiveConversation {
                user: Some(message.clone()),
                assistant: AssistantMessage {
                    id: format!("pending-{}", message.id),
                    role: AssistantRole::Assistant,
                    parts: Vec::new(),
                    state: AssistantState::Streaming,
                    at: message.at.clone(),
                    usage: None,
                    attachments: Vec::new(),
                    source_ids: Vec::new(),
                },
            });
        }
        ConversationEvent::AssistantStarted { message_id, .. } => {
            let live = stream.live.get_or_insert_with(|| LiveConversation {
                user: None,
                assistant: AssistantMessage {
                    id: message_id.clone(),
                    role: AssistantRole::Assistant,
                    parts: Vec::new(),
                    state: AssistantState::Streaming,
                    at: String::new(),
                    usage: None,
                    attachments: Vec::new(),
                    source_ids: Vec::new(),
                },
            });
            live.assistant.id = message_id.clone();
            live.assistant.state = AssistantState::Streaming;
            live.assistant.parts.clear();
            live.assistant.attachments.clear();
        }
        ConversationEvent::ReasoningDelta { delta, .. } => {
            let Some(live) = stream.live.as_mut() else {
                return;
            };
            let parts = &mut live.assistant.parts;
            if let Some(AssistantPart::Reasoning {
                text,
                streaming: true,
                ..
            }) = parts.last_mut()
            {
                text.push_str(delta);
            } else {
                finalize_reasoning(parts);
                parts.push(AssistantPart::Reasoning {
                    text: delta.clone(),
                    streaming: true,
                    duration_ms: None,
                    started_at: None,
                });
            }
        }
        ConversationEvent::TextDelta { delta, .. } => {
            let Some(live) = stream.live.as_mut() else {
                return;
            };
            let parts = &mut live.assistant.parts;
            finalize_reasoning(parts);
            if let Some(AssistantPart::Text { text }) = parts.last_mut() {
                text.push_str(delta);
            } else {
                parts.push(AssistantPart::Text {
                    text: delta.clone(),
                });
            }
        }
        ConversationEvent::ToolStarted {
            call_id,
            name,
            arguments,
            index,
            total,
            ..
        } => {
            let Some(live) = stream.live.as_mut() else {
                return;
            };
            let parts = &mut live.assistant.parts;
            finalize_reasoning(parts);
            parts.push(AssistantPart::Tool {
                call_id: call_id.clone(),
                name: name.clone(),
                status: ToolStatus::Running,
                duration_ms: None,
                arguments: arguments.clone(),
                index: *index,
                total: *total,
                attachments: Vec::new(),
            });
        }
        ConversationEvent::ToolCompleted {
            call_id,
            name,
            status,
            duration_ms,
            attachments,
            ..
        } => {
            let Some(live) = stream.live.as_mut() else {
                return;
            };
            let parts = &mut live.assistant.parts;
            if let Some(AssistantPart::Tool {
                name: part_name,
                status: part_status,
                duration_ms: part_duration,
                attachments: part_attachments,
                ..
            }) = parts.iter_mut().find(
                |part| matches!(part, AssistantPart::Tool { call_id: id, .. } if id == call_id),
            ) {
                *part_name = name.clone();
                *part_status = if *status == ToolStatus::Ok {
                    ToolStatus::Ok
                } else {
                    ToolStatus::Error
                };
                *part_duration = Some(*duration_ms);
                *part_attachments = attachments.clone();
            }
        }
        ConversationEvent::ClarifyRequested { clarify, .. } => {
            let Some(live) = stream.live.as_mut() else {
                return;
            };
            let parts = &mut live.assistant.parts;
            finalize_reasoning(parts);
            let PendingClarify {
                clarify_id,
                question,
                choices,
                multi_select,
                index,
                total,
            } = clarify;
            if !parts.iter().any(|part| {
                matches!(part, AssistantPart::Clarify { clarify_id: id, .. } if id == clarify_id)
            }) {
                parts.push(AssistantPart::Clarify {
                    clarify_id: clarify_id.clone(),
                    question: question.clone(),
                    choices: choices.clone(),
                    multi_select: *multi_select,
                    index: *index,
                    total: *total,
                    state: ClarifyState::Pending,
                    selected: None,
                    reason: None,
                    detail: None,
                });
            }
        }
        ConversationEvent::ClarifySettled {
            clarify_id,
            reason,
            detail,
        } => {
            let Some(live) = stream.live.as_mut() else {
                return;
            };
            for part in live.assistant.parts.iter_mut() {
                if let AssistantPart::Clarify {
                    clarify_id: id,
                    state,
                    reason: part_reason,
                    detail: part_detail,
                    selected,
                    ..
                } = part
                    && id == clarify_id
                {
                    *state = ClarifyState::Settled;
                    *part_reason = Some(*reason);
                    *part_detail = detail.clone();
                    *selected = None;
                }
            }
        }
        ConversationEvent::Usage { usage, .. } => {
            if let Some(live) = stream.live.as_mut() {
                live.assistant.usage = Some(usage.clone());
            }
        }
        ConversationEvent::AttachmentAdded { attachment, .. } => {
            let live = stream.live.get_or_insert_with(|| LiveConversation {
                user: None,
                assistant: AssistantMessage {
                    id: String::new(),
                    role: AssistantRole::Assistant,
                    parts: Vec::new(),
                    state: AssistantState::Streaming,
                    at: String::new(),
                    usage: None,
                    attachments: Vec::new(),
                    source_ids: Vec::new(),
                },
            });
            if !live
                .assistant
                .attachments
                .iter()
                .any(|item| item.id == attachment.id)
            {
                live.assistant.attachments.push(attachment.clone());
            }
        }
        ConversationEvent::Completed { .. }
        | ConversationEvent::Interrupted { .. }
        | ConversationEvent::Failed { .. } => {
            if let Some(live) = stream.live.as_mut() {
                finalize_reasoning(&mut live.assistant.parts);
                live.assistant.state = match event {
                    ConversationEvent::Completed { .. } => AssistantState::Completed,
                    ConversationEvent::Interrupted { .. } => AssistantState::Interrupted,
                    _ => AssistantState::Failed,
                };
            }
            stream.live = None;
        }
        ConversationEvent::SystemMessage { .. }
        | ConversationEvent::QueueUpdated { .. }
        | ConversationEvent::TodoUpdated { .. }
        | ConversationEvent::ConversationUpdated { .. }
        | ConversationEvent::Snapshot { .. } => {}
    }
}
