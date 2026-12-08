use teloxide::prelude::*;
use teloxide::types::{ChatId, MessageId, ReactionType};

use crate::turn::TurnEvent;

/// The trigger message carries the acknowledgement: seen, done, failed.
pub(crate) const REACTION_SEEN: &str = "👀";
pub(crate) const REACTION_DONE: &str = "👍";
pub(crate) const REACTION_FAILED: &str = "👎";

/// Set (or with `None` clear) the bot's reaction on a message.
///
/// Every failure is a debug line: a deleted message or a missing permission
/// must never turn into a failed turn.
pub(crate) async fn set_reaction(
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    emoji: Option<&str>,
) {
    let reaction: Vec<ReactionType> = emoji
        .map(|emoji| ReactionType::Emoji {
            emoji: emoji.to_string(),
        })
        .into_iter()
        .collect();
    if let Err(err) = bot
        .set_message_reaction(chat_id, message_id)
        .reaction(reaction)
        .await
    {
        log::debug!("telegram set_message_reaction failed ({emoji:?}): {err}");
    }
}

/// The reaction a terminal event leaves behind.
///
/// `Interrupted` means the user stopped the turn (`/stop` or a cancel), which
/// is not a failure: the reaction is cleared instead of turned into 👎.
pub(crate) fn terminal_reaction(event: &TurnEvent) -> Option<Option<&'static str>> {
    match event {
        TurnEvent::Completed { .. } => Some(Some(REACTION_DONE)),
        TurnEvent::Failed { .. } => Some(Some(REACTION_FAILED)),
        TurnEvent::Interrupted { .. } => Some(None),
        _ => None,
    }
}
