mod client;
mod errors;
mod messages;
mod types;

pub(crate) const CLIENT_ID_HEADER: &str = "X-Pish-Client";
pub(crate) const CLIENT_ID: &str = concat!("pish/", env!("CARGO_PKG_VERSION"));

#[cfg(test)]
mod tests;

pub use client::Provider;
pub use errors::{ChatError, ChatErrorKind, FinishReason};
pub(crate) use errors::{rejects_reasoning_effort, rejects_stream_options};
pub(crate) use messages::user_message_with_image_urls;
pub use messages::{
    assistant_message, assistant_tool_calls_message, system_message, tool_message, user_message,
    user_message_with_images,
};
pub use types::{AssistantTurn, ToolCall};

#[cfg(test)]
pub(crate) use errors::is_retryable_status;
