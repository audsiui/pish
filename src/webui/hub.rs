use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;
use tokio::sync::{RwLock, broadcast};

use crate::webui::protocol::{
    AssistantMessage, AssistantPart, AssistantRole, AssistantState, ClarifyState,
    ConversationEvent, ConversationEventPayload, ConversationMeta, EventFrameType,
    NotificationInfo, PendingClarify, SequencedEvent, ToolStatus, UserMessage,
};

#[derive(Serialize)]
struct BorrowedEventFrame<'a> {
    #[serde(rename = "type")]
    kind: EventFrameType,
    event: &'static str,
    payload: &'a ConversationEventPayload,
    seq: Option<u64>,
}

const RING_CAPACITY: usize = 512;
/// Cap replay history by bytes as well as event count: a single tool event can
/// carry a large file body and a ring of those would otherwise keep megabytes
/// alive per conversation.
const RING_MAX_BYTES: usize = 2 * 1024 * 1024;
const BROADCAST_CAPACITY: usize = 2048;
const MODELS_CACHE_TTL: Duration = Duration::from_secs(60);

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
        /// Fully serialized `conversation.event` frame, shared by every
        /// connection instead of re-serializing the same payload per client.
        frame_json: Arc<str>,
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

#[derive(Debug)]
struct RingEntry {
    event: SequencedEvent,
    bytes: usize,
}

#[derive(Default)]
struct ConversationStream {
    seq: u64,
    ring: VecDeque<RingEntry>,
    ring_bytes: usize,
    live: Option<LiveConversation>,
}

#[derive(Default)]
struct HubInner {
    streams: HashMap<String, ConversationStream>,
    gates: HashMap<String, Arc<RwLock<()>>>,
}

struct ModelsCache {
    expires_at: Instant,
    value: Value,
}

pub struct WebuiHub {
    inner: Mutex<HubInner>,
    sender: broadcast::Sender<HubBroadcast>,
    models_cache: Mutex<Option<ModelsCache>>,
    /// Identifies this daemon run. Event seqs restart from 0 after a restart,
    /// so clients must present the matching epoch for a delta subscription.
    epoch: String,
}

impl WebuiHub {
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            inner: Mutex::new(HubInner::default()),
            sender,
            models_cache: Mutex::new(None),
            epoch: uuid::Uuid::new_v4().to_string(),
        }
    }

    pub fn epoch(&self) -> &str {
        &self.epoch
    }

    fn gate_for(&self, conversation_id: &str) -> Arc<RwLock<()>> {
        let mut inner = self.inner.lock().expect("lock poisoned");
        inner
            .gates
            .entry(conversation_id.to_string())
            .or_insert_with(|| Arc::new(RwLock::new(())))
            .clone()
    }

    /// Hold this while reading a conversation snapshot and its cursor. Event
    /// publication for the same conversation waits for the guard to drop, then
    /// becomes a queued frame with a seq above the returned cursor. Other
    /// conversations keep streaming meanwhile.
    pub async fn begin_snapshot(
        &self,
        conversation_id: &str,
    ) -> tokio::sync::OwnedRwLockWriteGuard<()> {
        self.gate_for(conversation_id).write_owned().await
    }

    pub fn subscribe_broadcast(&self) -> broadcast::Receiver<HubBroadcast> {
        self.sender.subscribe()
    }

    pub fn publish_upsert(&self, conversation: ConversationMeta) {
        let _ = self.sender.send(HubBroadcast::Upsert { conversation });
    }

    pub fn remove_stream(&self, id: &str) {
        let mut inner = self.inner.lock().expect("lock poisoned");
        inner.streams.remove(id);
        inner.gates.remove(id);
    }

    /// Ensure a stream entry exists after the first full snapshot is served so
    /// a later `sinceSeq: 0` subscription in the same process is accepted as
    /// valid. After a restart no stream exists and any `sinceSeq` is a gap.
    pub fn ensure_stream(&self, conversation_id: &str) {
        let mut inner = self.inner.lock().expect("lock poisoned");
        inner
            .streams
            .entry(conversation_id.to_string())
            .or_default();
    }

    /// Drop a gate created by a failed subscribe when no stream was ever
    /// established for the conversation, so bogus ids cannot leak locks.
    pub fn release_gate_if_unused(&self, conversation_id: &str) {
        let mut inner = self.inner.lock().expect("lock poisoned");
        if !inner.streams.contains_key(conversation_id) {
            inner.gates.remove(conversation_id);
        }
    }

    #[cfg(test)]
    pub(crate) fn gate_count_for_tests(&self) -> usize {
        self.inner.lock().expect("lock poisoned").gates.len()
    }

    /// Serialize removal with upsert publication for the same conversation so
    /// an already-running upsert either lands before `Removed` or observes the
    /// missing row/deleted session and is skipped afterwards.
    pub async fn publish_removed(&self, id: String) {
        let gate = self.gate_for(&id);
        let _guard = gate.write().await;
        self.remove_stream(&id);
        let _ = self.sender.send(HubBroadcast::Removed { id });
    }

    pub fn publish_notification(&self, notification: NotificationInfo, unread_count: u64) {
        let _ = self.sender.send(HubBroadcast::Notification {
            notification,
            unread_count,
        });
    }

    pub fn cached_models(&self) -> Option<Value> {
        let cache = self.models_cache.lock().expect("lock poisoned");
        cache
            .as_ref()
            .filter(|entry| Instant::now() < entry.expires_at)
            .map(|entry| entry.value.clone())
    }

    pub fn cache_models(&self, value: Value) {
        *self.models_cache.lock().expect("lock poisoned") = Some(ModelsCache {
            expires_at: Instant::now() + MODELS_CACHE_TTL,
            value,
        });
    }

    pub fn invalidate_models(&self) {
        *self.models_cache.lock().expect("lock poisoned") = None;
    }

    pub async fn publish_event(&self, conversation_id: &str, event: ConversationEvent) -> u64 {
        let gate = self.gate_for(conversation_id);
        let _read = gate.read().await;
        let (seq, frame_json) = {
            let mut inner = self.inner.lock().expect("lock poisoned");
            let stream = inner
                .streams
                .entry(conversation_id.to_string())
                .or_default();
            stream.seq = stream.seq.saturating_add(1);
            let seq = stream.seq;
            apply_live_event(stream, &event);
            let ring_event = event.clone();
            let payload = ConversationEventPayload {
                conversation_id: conversation_id.to_string(),
                seq,
                event,
            };
            let frame = BorrowedEventFrame {
                kind: EventFrameType::Event,
                event: "conversation.event",
                payload: &payload,
                seq: Some(seq),
            };
            let frame_json = serde_json::to_string(&frame).unwrap_or_default();
            let bytes = frame_json.len();
            stream.ring.push_back(RingEntry {
                event: SequencedEvent {
                    seq,
                    event: ring_event,
                },
                bytes,
            });
            stream.ring_bytes = stream.ring_bytes.saturating_add(bytes);
            while stream.ring.len() > RING_CAPACITY || stream.ring_bytes > RING_MAX_BYTES {
                let Some(removed) = stream.ring.pop_front() else {
                    break;
                };
                stream.ring_bytes = stream.ring_bytes.saturating_sub(removed.bytes);
            }
            (seq, frame_json)
        };
        let _ = self.sender.send(HubBroadcast::Conversation {
            conversation_id: conversation_id.to_string(),
            seq,
            frame_json: Arc::from(frame_json),
        });
        seq
    }

    /// Returns `(latest_seq, replay, replay_gap)` for a subscription cursor.
    /// A missing stream or an epoch from a previous daemon run is always a gap.
    pub fn subscribe_cursor(
        &self,
        conversation_id: &str,
        since_seq: Option<u64>,
        since_epoch: Option<&str>,
    ) -> (u64, Vec<SequencedEvent>, bool) {
        let mut inner = self.inner.lock().expect("lock poisoned");
        let Some(stream) = inner.streams.get_mut(conversation_id) else {
            return (0, Vec::new(), since_seq.is_some());
        };
        let latest = stream.seq;
        let Some(previous) = since_seq else {
            return (latest, Vec::new(), false);
        };
        if since_epoch != Some(self.epoch.as_str()) {
            return (latest, Vec::new(), true);
        }
        if previous >= latest {
            return (latest, Vec::new(), previous > latest);
        }
        let first = stream.ring.front().map(|entry| entry.event.seq);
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
            .filter(|entry| entry.event.seq > previous)
            .map(|entry| entry.event.clone())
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
                    activity: None,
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
                    activity: None,
                    source_ids: Vec::new(),
                },
            });
            live.assistant.id = message_id.clone();
            live.assistant.state = AssistantState::Streaming;
            live.assistant.parts.clear();
            live.assistant.attachments.clear();
            live.assistant.activity = None;
        }
        ConversationEvent::ReasoningDelta { delta, .. } => {
            let Some(live) = stream.live.as_mut() else {
                return;
            };
            live.assistant.activity = None;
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
            live.assistant.activity = None;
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
            live.assistant.activity = None;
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
                output: None,
            });
        }
        ConversationEvent::ToolCompleted {
            call_id,
            name,
            status,
            duration_ms,
            attachments,
            output,
            ..
        } => {
            let Some(live) = stream.live.as_mut() else {
                return;
            };
            live.assistant.activity = None;
            let parts = &mut live.assistant.parts;
            if let Some(AssistantPart::Tool {
                name: part_name,
                status: part_status,
                duration_ms: part_duration,
                attachments: part_attachments,
                output: part_output,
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
                *part_output = output.clone();
            }
        }
        ConversationEvent::ClarifyRequested { clarify, .. } => {
            let Some(live) = stream.live.as_mut() else {
                return;
            };
            live.assistant.activity = None;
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
                    activity: None,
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
        ConversationEvent::Notice { tone, text, .. } => {
            if let Some(live) = stream.live.as_mut() {
                live.assistant.activity = None;
                finalize_reasoning(&mut live.assistant.parts);
                live.assistant.parts.push(AssistantPart::Notice {
                    tone: *tone,
                    text: text.clone(),
                });
            }
        }
        ConversationEvent::Activity { activity, .. } => {
            if let Some(live) = stream.live.as_mut() {
                live.assistant.activity = activity.clone();
            }
        }
        ConversationEvent::Completed { .. }
        | ConversationEvent::Interrupted { .. }
        | ConversationEvent::Failed { .. } => {
            if let Some(live) = stream.live.as_mut() {
                finalize_reasoning(&mut live.assistant.parts);
                live.assistant.activity = None;
                live.assistant.state = match event {
                    ConversationEvent::Completed { .. } => AssistantState::Completed,
                    ConversationEvent::Interrupted { .. } => AssistantState::Interrupted,
                    _ => AssistantState::Failed,
                };
            }
            stream.live = None;
        }
        ConversationEvent::SystemMessage { .. }
        | ConversationEvent::ContextUsage { .. }
        | ConversationEvent::QueueUpdated { .. }
        | ConversationEvent::SteerUpdated { .. }
        | ConversationEvent::TodoUpdated { .. }
        | ConversationEvent::ConversationUpdated { .. }
        | ConversationEvent::Snapshot { .. } => {}
    }
}
