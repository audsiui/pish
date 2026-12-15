mod album_flow;
mod client;
mod commands;
mod commands_ops;
mod dispatch;
mod events;
mod ingest;
mod media;
mod progress;
mod reactions;
mod sending;
mod session_route;
mod turn_start;

pub(crate) mod album;
pub(crate) mod chunk;
pub(crate) mod interaction;
pub(crate) mod latex;
pub(crate) mod markdown;
pub(crate) mod outbox;
pub(crate) mod rich;
pub(crate) mod send_errors;
pub(crate) mod table;

#[cfg(test)]
mod tests;

pub use client::TelegramClient;
pub use dispatch::run;
pub(crate) use events::{recover_assistant_text, strip_partial_marker};
pub(crate) use sending::{MAX_MESSAGE_UTF16, reply, reply_parameters, truncate};
pub use sending::{send_file, send_text, send_text_with_id};
pub(crate) use session_route::current_route_session;

#[cfg(test)]
pub(crate) use commands_ops::{UpdateGate, update_gate};
#[cfg(test)]
pub(crate) use dispatch::COMMANDS;
#[cfg(test)]
pub(crate) use dispatch::HELP;
#[cfg(test)]
pub(crate) use events::{ReplySegments, interrupt_message};
#[cfg(test)]
pub(crate) use ingest::{QUOTE_MAX_CHARS, quote_block, telegram_submission_id, truncate_chars};
#[cfg(test)]
pub(crate) use media::image_document_mime;
#[cfg(test)]
pub(crate) use reactions::{REACTION_DONE, REACTION_FAILED, terminal_reaction};
#[cfg(test)]
pub(crate) use sending::{
    TelegramMediaKind, ensure_allowed_chat, ensure_file_size, media_kind, prepare_rich_parts,
    render_markdown_chunks, rich_ok,
};
