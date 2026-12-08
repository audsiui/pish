//! Media-group aggregation for Telegram intake.
//!
//! Telegram delivers an album (a group of pictures sent at once) as one update
//! per item, sharing a `media_group_id`. Buffering the items here lets the
//! intake turn a whole album into one turn instead of one turn per picture.
//! An album may mix photos with videos, documents and the rest, so a member
//! keeps its kind and the flush decides between an image and a note.
//!
//! The buffer is per chat, and every read/write of it happens under the chat's
//! `gate` so buffering and flushing cannot interleave: a message that is not
//! part of the album always flushes what is pending first, which keeps the
//! order of the chat.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use teloxide::types::{ChatId, Document, FileMeta, Message, MessageId, PhotoSize};

/// Upper bound per album; Telegram caps a real album at 10, so a larger count
/// only means a redelivered group and the extra items are dropped.
pub(crate) const ALBUM_MAX_ITEMS: usize = 10;

/// What one album member carries. Photos become turn images; the rest is
/// downloaded and noted, exactly like a single non-photo message.
pub(crate) enum AlbumMedia {
    Photo(PhotoSize),
    Document(Document),
    /// A downloadable member with no special handling (video, animation, …).
    File {
        file: FileMeta,
        name: String,
        label: &'static str,
    },
}

/// The fields one album item needs. Cloned out of the `Message` so the buffer
/// does not hold the whole update.
pub(crate) struct AlbumItem {
    pub message_id: MessageId,
    pub caption: Option<String>,
    pub media: AlbumMedia,
    pub reply: Option<ReplyInput>,
}

impl AlbumItem {
    pub(crate) fn from_message(msg: &Message) -> Option<Self> {
        Some(Self {
            message_id: msg.id,
            caption: msg
                .caption()
                .map(str::trim)
                .filter(|caption| !caption.is_empty())
                .map(str::to_string),
            media: album_media(msg)?,
            reply: ReplyInput::from_message(msg),
        })
    }
}

/// The member's media, classified the way the single-message path classifies a
/// message: photo first, then document, then everything that is just a file.
fn album_media(msg: &Message) -> Option<AlbumMedia> {
    if let Some(photo) = msg.photo().and_then(|photos| photos.last()).cloned() {
        return Some(AlbumMedia::Photo(photo));
    }
    if let Some(document) = msg.document().cloned() {
        return Some(AlbumMedia::Document(document));
    }
    let (file, name, label) = media_attachment(msg)?;
    Some(AlbumMedia::File { file, name, label })
}

/// The file a non-photo media message carries, with the name to save it under
/// and the label the turn text uses. Single messages and album members share
/// this so the two intake paths cannot name the same file differently.
pub(crate) fn media_attachment(msg: &Message) -> Option<(FileMeta, String, &'static str)> {
    if let Some(voice) = msg.voice() {
        return Some((
            voice.file.clone(),
            format!("voice-{}.ogg", voice.file.unique_id),
            "voice message",
        ));
    }
    if let Some(audio) = msg.audio() {
        let name = audio
            .file_name
            .clone()
            .unwrap_or_else(|| format!("audio-{}.mp3", audio.file.unique_id));
        return Some((audio.file.clone(), name, "audio"));
    }
    if let Some(video) = msg.video() {
        let name = video
            .file_name
            .clone()
            .unwrap_or_else(|| format!("video-{}.mp4", video.file.unique_id));
        return Some((video.file.clone(), name, "video"));
    }
    if let Some(note) = msg.video_note() {
        return Some((
            note.file.clone(),
            format!("video-note-{}.mp4", note.file.unique_id),
            "video note",
        ));
    }
    if let Some(animation) = msg.animation() {
        let name = animation
            .file_name
            .clone()
            .unwrap_or_else(|| format!("animation-{}.gif", animation.file.unique_id));
        return Some((animation.file.clone(), name, "animation"));
    }
    None
}

/// The raw fields of the message a user replied to.
///
/// Parsing and formatting are separate so the formatting rules can be tested
/// without a live bot.
pub(crate) struct ReplyInput {
    pub id: MessageId,
    /// The fragment the sender selected with `quote`.
    pub partial: Option<String>,
    /// The replied message's own text or caption.
    pub full: Option<String>,
}

impl ReplyInput {
    pub(crate) fn from_message(msg: &Message) -> Option<Self> {
        let replied = msg.reply_to_message()?;
        Some(Self {
            id: replied.id,
            partial: msg
                .quote()
                .map(|quote| quote.text.trim().to_string())
                .filter(|text| !text.is_empty()),
            full: replied
                .text()
                .or_else(|| replied.caption())
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string),
        })
    }
}

#[derive(Default)]
pub(crate) struct Albums {
    chats: Mutex<HashMap<ChatId, Arc<ChatAlbum>>>,
}

impl Albums {
    pub(crate) fn chat(&self, chat_id: ChatId) -> Arc<ChatAlbum> {
        let mut chats = self.lock();
        chats
            .entry(chat_id)
            .or_insert_with(|| Arc::new(ChatAlbum::default()))
            .clone()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<ChatId, Arc<ChatAlbum>>> {
        self.chats
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[derive(Default)]
pub(crate) struct ChatAlbum {
    pending: Mutex<Option<Pending>>,
    /// Serializes buffering against flushing for this chat.
    pub(crate) gate: tokio::sync::Mutex<()>,
}

impl ChatAlbum {
    /// The album currently being buffered, if any.
    pub(crate) fn pending_group(&self) -> Option<String> {
        self.lock().as_ref().map(|pending| pending.group_id.clone())
    }

    /// Add one item, starting a new buffer when the group changes. Returns the
    /// generation the buffer is at, which a timer uses to claim exactly the
    /// batch it was scheduled for.
    pub(crate) fn push(&self, group_id: &str, item: AlbumItem) -> u64 {
        let mut pending = self.lock();
        match pending.as_mut() {
            Some(buffer) if buffer.group_id == group_id => {
                if buffer
                    .items
                    .iter()
                    .any(|queued| queued.message_id == item.message_id)
                {
                    return buffer.generation;
                }
                if buffer.items.len() < ALBUM_MAX_ITEMS {
                    buffer.items.push(item);
                }
                buffer.generation += 1;
                buffer.generation
            }
            _ => {
                *pending = Some(Pending {
                    group_id: group_id.to_string(),
                    items: vec![item],
                    generation: 1,
                });
                1
            }
        }
    }

    /// Take the buffer, either only when it is still at `generation` (a timer
    /// that a later message superseded) or unconditionally.
    pub(crate) fn take(&self, generation: Option<u64>) -> Option<AlbumBatch> {
        let mut pending = self.lock();
        let current = pending.as_ref()?;
        if generation.is_some_and(|generation| generation != current.generation) {
            return None;
        }
        let pending = pending.take()?;
        Some(AlbumBatch {
            group_id: pending.group_id,
            items: pending.items,
        })
    }

    fn lock(&self) -> MutexGuard<'_, Option<Pending>> {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

struct Pending {
    group_id: String,
    items: Vec<AlbumItem>,
    generation: u64,
}

pub(crate) struct AlbumBatch {
    pub group_id: String,
    pub items: Vec<AlbumItem>,
}

/// The turn text for an album: every caption in arrival order, or a default that
/// counts only the pictures actually attached.
pub(crate) fn album_text(items: &[AlbumItem], image_count: usize) -> String {
    let captions = items
        .iter()
        .filter_map(|item| item.caption.as_deref())
        .collect::<Vec<_>>();
    if !captions.is_empty() {
        return captions.join("\n\n");
    }
    if image_count == 0 {
        "请查看这些附件".to_string()
    } else {
        format!("请查看这 {image_count} 张图片")
    }
}

/// One album is one turn, so the dedup key names the group — and the batch, via
/// its first message: a group can still be flushed twice (a member that arrives
/// after the debounce, an older album split by a mixed-media member), and only
/// the same batch on redelivery may collapse into the same submission.
pub(crate) fn album_submission_id(chat_id: ChatId, group_id: &str, first: MessageId) -> String {
    format!("telegram:{}:group:{}:{}", chat_id.0, group_id, first.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn photo() -> PhotoSize {
        serde_json::from_str(r#"{"file_id":"f","file_unique_id":"u","width":1,"height":1}"#)
            .unwrap()
    }

    fn item(message_id: i32, caption: Option<&str>) -> AlbumItem {
        AlbumItem {
            message_id: MessageId(message_id),
            caption: caption.map(str::to_string),
            media: AlbumMedia::Photo(photo()),
            reply: None,
        }
    }

    fn message(json: &str) -> Message {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn album_text_joins_non_empty_captions() {
        let items = [item(1, Some("a")), item(2, None), item(3, Some("b"))];
        assert_eq!(album_text(&items, 3), "a\n\nb");
    }

    #[test]
    fn album_text_defaults_when_all_empty() {
        let items = [item(1, None), item(2, None), item(3, None)];
        assert_eq!(album_text(&items, 3), "请查看这 3 张图片");
        assert_eq!(album_text(&items, 0), "请查看这些附件");
    }

    #[test]
    fn push_dedupes_by_message_id_and_caps_at_ten() {
        let album = ChatAlbum::default();
        album.push("g", item(1, None));
        album.push("g", item(1, None));
        let batch = album.take(None).unwrap();
        assert_eq!(batch.items.len(), 1);

        for message_id in 1..=12 {
            album.push("g", item(message_id, None));
        }
        let batch = album.take(None).unwrap();
        assert_eq!(batch.items.len(), ALBUM_MAX_ITEMS);
    }

    #[test]
    fn take_respects_generation() {
        let album = ChatAlbum::default();
        album.push("g", item(1, None));
        assert_eq!(album.push("g", item(2, None)), 2);
        assert!(album.take(Some(1)).is_none());
        assert!(album.pending_group().is_some());
        assert!(album.take(Some(2)).is_some());
        assert!(album.pending_group().is_none());

        album.push("g", item(3, None));
        assert!(album.take(None).is_some());
    }

    #[test]
    fn new_group_replaces_the_buffer() {
        let album = ChatAlbum::default();
        album.push("a", item(1, None));
        assert_eq!(album.push("b", item(2, None)), 1);
        let batch = album.take(None).unwrap();
        assert_eq!(batch.group_id, "b");
        assert_eq!(batch.items.len(), 1);
    }

    #[test]
    fn album_submission_id_shape() {
        assert_eq!(
            album_submission_id(ChatId(42), "abc", MessageId(7)),
            "telegram:42:group:abc:7"
        );
    }

    /// A group flushed twice must not collapse: the second batch would be
    /// dropped by the admission dedup and its pictures lost.
    #[test]
    fn album_submission_id_keeps_batches_apart() {
        let first = album_submission_id(ChatId(42), "abc", MessageId(7));
        let second = album_submission_id(ChatId(42), "abc", MessageId(9));
        assert_ne!(first, second);
        // A redelivery of the same batch is still the same submission.
        assert_eq!(first, album_submission_id(ChatId(42), "abc", MessageId(7)));
    }

    #[test]
    fn mixed_album_members_are_all_accepted() {
        let photo_item = message(
            r#"{
              "message_id": 1,
              "date": 0,
              "chat": {"id": 1, "type": "private"},
              "media_group_id": "g",
              "photo": [{"file_id": "f", "file_unique_id": "u", "width": 1, "height": 1}],
              "caption": "  第一张  "
            }"#,
        );
        let item = AlbumItem::from_message(&photo_item).expect("photo item");
        assert!(matches!(item.media, AlbumMedia::Photo(_)));
        assert_eq!(item.caption.as_deref(), Some("第一张"));

        let video_item = message(
            r#"{
              "message_id": 2,
              "date": 0,
              "chat": {"id": 1, "type": "private"},
              "media_group_id": "g",
              "video": {
                "file_id": "v", "file_unique_id": "vu",
                "width": 1, "height": 1, "duration": 1, "file_name": "clip.mp4",
                "mime_type": "video/mp4"
              }
            }"#,
        );
        let item = AlbumItem::from_message(&video_item).expect("video item");
        match item.media {
            AlbumMedia::File { name, label, .. } => {
                assert_eq!(name, "clip.mp4");
                assert_eq!(label, "video");
            }
            _ => panic!("a video member must not be silently dropped"),
        }

        let animation_item = message(
            r#"{
              "message_id": 3,
              "date": 0,
              "chat": {"id": 1, "type": "private"},
              "media_group_id": "g",
              "animation": {
                "file_id": "a", "file_unique_id": "au",
                "width": 1, "height": 1, "duration": 1,
                "mime_type": "image/gif"
              }
            }"#,
        );
        match AlbumItem::from_message(&animation_item)
            .expect("animation item")
            .media
        {
            AlbumMedia::File { name, label, .. } => {
                assert_eq!(name, "animation-au.gif");
                assert_eq!(label, "animation");
            }
            _ => panic!("an animation member must not be silently dropped"),
        }
    }
}
