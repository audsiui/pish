import type { ConversationSubscribeParams } from './protocol.generated';
import type { ChatMessage, ConversationDetail } from './types';

export interface CachedConversation {
  detail: ConversationDetail;
  latestSeq: number;
  epoch: string;
}

const TEMPORARY_MESSAGE_PREFIXES = ['user-', 'turn-', 'pending-', 'sys-'];

/** Live stream events use prefixed ids until the turn is persisted as UUID rows. */
export function isTemporaryMessageId(id: string): boolean {
  return TEMPORARY_MESSAGE_PREFIXES.some((prefix) => id.startsWith(prefix));
}

export function hasTemporaryMessages(detail: ConversationDetail): boolean {
  return detail.messages.some((message) => isTemporaryMessageId(message.id));
}

/** Matches a search hit's persisted row id against a conversation detail. */
export function findFocusMessage(
  messages: ChatMessage[],
  messageId: string,
): ChatMessage | null {
  return (
    messages.find(
      (item) =>
        item.id === messageId ||
        (item.role === 'assistant' && (item.sourceIds ?? []).includes(messageId)),
    ) ?? null
  );
}

/**
 * Delta subscription is only safe when the cached detail has no temporary live
 * ids and its cursor belongs to the current daemon run (epoch).
 */
export function subscribeParamsForCache(
  conversationId: string,
  base: CachedConversation | null,
  forceSnapshot = false,
): ConversationSubscribeParams {
  if (forceSnapshot || !base || hasTemporaryMessages(base.detail)) {
    return { id: conversationId, sinceSeq: null };
  }
  return { id: conversationId, sinceSeq: base.latestSeq, epoch: base.epoch };
}
