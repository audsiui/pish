use base64::Engine;
use openai_dive::v1::resources::chat::{
    ChatMessage, ChatMessageContent, ChatMessageContentPart, ChatMessageImageContentPart,
    ChatMessageTextContentPart, Function as DiveFunction, ImageUrlType, ToolCall as DiveToolCall,
};

use crate::reasoning::ReasoningCarrier;
use crate::turn::ImageData;

use super::types::ToolCall;

pub fn system_message(text: impl Into<String>) -> ChatMessage {
    ChatMessage::System {
        content: ChatMessageContent::Text(text.into()),
        name: None,
    }
}

pub fn user_message(text: impl Into<String>) -> ChatMessage {
    ChatMessage::User {
        content: ChatMessageContent::Text(text.into()),
        name: None,
    }
}

pub fn user_message_with_images(text: impl Into<String>, images: &[ImageData]) -> ChatMessage {
    let images = images.iter().collect::<Vec<_>>();
    user_message_with_image_refs(text, &images)
}

/// Build a user message from image data URLs that were encoded once at cache
/// insertion time, avoiding repeated base64 work on every request rebuild.
pub(crate) fn user_message_with_image_urls(text: impl Into<String>, urls: &[&str]) -> ChatMessage {
    if urls.is_empty() {
        return user_message(text);
    }

    let mut parts = Vec::with_capacity(urls.len() + 1);
    parts.push(ChatMessageContentPart::Text(ChatMessageTextContentPart {
        r#type: "text".to_string(),
        text: text.into(),
    }));
    for url in urls {
        parts.push(ChatMessageContentPart::Image(ChatMessageImageContentPart {
            r#type: "image_url".to_string(),
            image_url: ImageUrlType {
                url: (*url).to_string(),
                detail: None,
            },
        }));
    }

    ChatMessage::User {
        content: ChatMessageContent::ContentPart(parts),
        name: None,
    }
}

/// Same as [`user_message_with_images`] over borrowed images, so a caller that
/// already holds the pixels (a replay cache) never copies them to build a part.
pub fn user_message_with_image_refs(text: impl Into<String>, images: &[&ImageData]) -> ChatMessage {
    if images.is_empty() {
        return user_message(text);
    }

    let mut parts = Vec::with_capacity(images.len() + 1);
    parts.push(ChatMessageContentPart::Text(ChatMessageTextContentPart {
        r#type: "text".to_string(),
        text: text.into(),
    }));
    for image in images {
        let encoded = base64::engine::general_purpose::STANDARD.encode(&image.data);
        parts.push(ChatMessageContentPart::Image(ChatMessageImageContentPart {
            r#type: "image_url".to_string(),
            image_url: ImageUrlType {
                url: format!("data:{};base64,{}", image.mime, encoded),
                detail: None,
            },
        }));
    }

    ChatMessage::User {
        content: ChatMessageContent::ContentPart(parts),
        name: None,
    }
}

/// Put the stored text back on the wire field it arrived on. Rows written
/// before the carrier column existed keep the historical `reasoning_content`
/// placement. `All` is only written by injected presets: it sends the text on
/// both fields so the endpoint can use whichever one it expects.
fn reasoning_fields(
    reasoning: Option<&str>,
    carrier: Option<ReasoningCarrier>,
) -> (Option<String>, Option<String>) {
    match reasoning {
        Some(text) if carrier == Some(ReasoningCarrier::All) => {
            (Some(text.to_string()), Some(text.to_string()))
        }
        Some(text) if carrier == Some(ReasoningCarrier::Reasoning) => {
            (Some(text.to_string()), None)
        }
        Some(text) => (None, Some(text.to_string())),
        None => (None, None),
    }
}

pub fn assistant_message(
    text: impl Into<String>,
    reasoning: Option<&str>,
    carrier: Option<ReasoningCarrier>,
) -> ChatMessage {
    let (reasoning, reasoning_content) = reasoning_fields(reasoning, carrier);
    ChatMessage::Assistant {
        content: Some(ChatMessageContent::Text(text.into())),
        reasoning,
        reasoning_content,
        refusal: None,
        name: None,
        audio: None,
        tool_calls: None,
    }
}

pub fn assistant_tool_calls_message(
    text: &str,
    calls: &[ToolCall],
    reasoning: Option<&str>,
    carrier: Option<ReasoningCarrier>,
) -> ChatMessage {
    let tool_calls = calls
        .iter()
        .map(|call| DiveToolCall {
            id: call.id.clone(),
            r#type: "function".to_string(),
            function: DiveFunction {
                name: call.name.clone(),
                arguments: call.arguments.clone(),
            },
        })
        .collect();

    let (reasoning, reasoning_content) = reasoning_fields(reasoning, carrier);
    ChatMessage::Assistant {
        content: if text.is_empty() {
            None
        } else {
            Some(ChatMessageContent::Text(text.to_string()))
        },
        reasoning,
        reasoning_content,
        refusal: None,
        name: None,
        audio: None,
        tool_calls: Some(tool_calls),
    }
}

pub fn tool_message(tool_call_id: &str, content: &str) -> ChatMessage {
    ChatMessage::Tool {
        content: ChatMessageContent::Text(content.to_string()),
        tool_call_id: tool_call_id.to_string(),
    }
}
