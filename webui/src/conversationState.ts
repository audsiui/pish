import type {
  AssistantMessage,
  AssistantPart,
  ChatMessage,
  ConversationDetail,
  ConversationEvent,
  ReasoningPart,
} from './types';

/**
 * Merge a fresh server snapshot with locally loaded older pages.
 *
 * The snapshot only carries the latest page. When its messages overlap with
 * the current view, keep everything strictly before the first overlapping
 * message (the older, locally paged history) and let the snapshot replace the
 * latest page so removed/archived tail messages disappear.
 */
function mergeSnapshotMessages(
  previous: ChatMessage[],
  incoming: ChatMessage[],
): { messages: ChatMessage[]; keptOlder: boolean } {
  if (incoming.length === 0) return { messages: [], keptOlder: false };
  const previousIndex = new Map(previous.map((message, index) => [message.id, index]));
  let firstOverlap = -1;
  for (const message of incoming) {
    const index = previousIndex.get(message.id);
    if (index === undefined) continue;
    if (firstOverlap < 0 || index < firstOverlap) firstOverlap = index;
  }
  if (firstOverlap <= 0) return { messages: incoming, keptOlder: false };
  return {
    messages: [...previous.slice(0, firstOverlap), ...incoming],
    keptOlder: true,
  };
}

function updateAssistant(
  detail: ConversationDetail,
  messageId: string,
  updater: (message: AssistantMessage) => AssistantMessage,
): ConversationDetail {
  const index = detail.messages.findIndex(
    (message) => message.role === 'assistant' && message.id === messageId,
  );
  if (index < 0) return detail;
  const current = detail.messages[index] as AssistantMessage;
  const next = updater(current);
  if (next === current) return detail;
  const messages = detail.messages.slice();
  messages[index] = next;
  return { ...detail, messages };
}

/**
 * Whether a terminal event still belongs to the newest assistant turn.
 * Queued turns can emit the previous turn's terminal event after the next
 * turn has already opened its assistant message, so unmatched terminal events
 * must only settle their own message and never clear the new turn's state.
 */
function terminalBelongsToLatestTurn(
  detail: ConversationDetail,
  messageId: string,
): boolean {
  for (let index = detail.messages.length - 1; index >= 0; index -= 1) {
    const message = detail.messages[index];
    if (message.role === 'assistant') return message.id === messageId;
  }
  return true;
}

function finalizeReasoning(parts: AssistantPart[]): AssistantPart[] {
  const hasStreaming = parts.some((part) => part.kind === 'reasoning' && part.streaming);
  if (!hasStreaming) return parts;
  return parts.map((part) => {
    if (part.kind === 'reasoning' && part.streaming) {
      const finished: ReasoningPart = {
        ...part,
        streaming: false,
        durationMs: Math.max(200, Date.now() - (part.startedAt ?? Date.now())),
      };
      return finished;
    }
    return part;
  });
}

/**
 * Merge adjacent stream deltas for the same assistant message while keeping
 * every other event in arrival order (terminal/snapshot events must not be
 * reordered around deltas). Frame batching in the UI uses this to collapse a
 * burst of token deltas into one Markdown re-render per frame.
 */
export function appendCoalescedConversationEvent(
  list: ConversationEvent[],
  event: ConversationEvent,
): void {
  const last = list[list.length - 1];
  if (
    event.type === 'text_delta' &&
    last?.type === 'text_delta' &&
    last.messageId === event.messageId
  ) {
    list[list.length - 1] = { ...last, delta: last.delta + event.delta };
    return;
  }
  if (
    event.type === 'reasoning_delta' &&
    last?.type === 'reasoning_delta' &&
    last.messageId === event.messageId
  ) {
    list[list.length - 1] = { ...last, delta: last.delta + event.delta };
    return;
  }
  list.push(event);
}

/**
 * Applies one live conversation event (from the gateway WebSocket stream) to
 * the active conversation snapshot.
 */
export function applyConversationEvent(
  detail: ConversationDetail,
  event: ConversationEvent,
): ConversationDetail {
  switch (event.type) {
    case 'user_message':
      return { ...detail, messages: [...detail.messages, event.message] };

    case 'assistant_started': {
      const exists = detail.messages.some(
        (message) => message.role === 'assistant' && message.id === event.messageId,
      );
      if (exists) return detail;
      // A steered message closes the previous assistant segment; settle any
      // still-streaming bubble before opening the next one.
      const messages = detail.messages.map((message) =>
        message.role === 'assistant' && message.state === 'streaming'
          ? {
              ...message,
              state: 'completed' as const,
              parts: finalizeReasoning(message.parts),
            }
          : message,
      );
      return {
        ...detail,
        running: true,
        pendingClarify: null,
        meta: { ...detail.meta, running: true },
        messages: [
          ...messages,
          {
            id: event.messageId,
            role: 'assistant',
            parts: [],
            state: 'streaming',
            at: new Date().toISOString(),
          },
        ],
      };
    }

    case 'reasoning_delta':
      return updateAssistant(detail, event.messageId, (message) => {
        const last = message.parts[message.parts.length - 1];
        if (last && last.kind === 'reasoning' && last.streaming) {
          const parts = message.parts.slice();
          parts[parts.length - 1] = { ...last, text: last.text + event.delta };
          return { ...message, activity: undefined, parts };
        }
        const parts = finalizeReasoning(message.parts).slice();
        parts.push({
          kind: 'reasoning',
          text: event.delta,
          streaming: true,
          startedAt: Date.now(),
        });
        return { ...message, activity: undefined, parts };
      });

    case 'text_delta':
      return updateAssistant(detail, event.messageId, (message) => {
        const last = message.parts[message.parts.length - 1];
        if (last && last.kind === 'text') {
          const parts = message.parts.slice();
          parts[parts.length - 1] = { ...last, text: last.text + event.delta };
          return { ...message, activity: undefined, parts };
        }
        const parts = finalizeReasoning(message.parts).slice();
        parts.push({ kind: 'text', text: event.delta });
        return { ...message, activity: undefined, parts };
      });

    case 'tool_started':
      return updateAssistant(detail, event.messageId, (message) => {
        const parts = finalizeReasoning(message.parts).slice();
        parts.push({
          kind: 'tool',
          callId: event.callId,
          name: event.name,
          arguments: event.arguments,
          status: 'running',
          index: event.index,
          total: event.total,
        });
        return { ...message, activity: undefined, parts };
      });

    case 'tool_completed':
      return updateAssistant(detail, event.messageId, (message) => ({
        ...message,
        parts: message.parts.map((part) =>
          part.kind === 'tool' && part.callId === event.callId
            ? {
                ...part,
                name: event.name,
                status: event.status,
                durationMs: event.durationMs,
                attachments: event.attachments?.length
                  ? event.attachments
                  : (part.attachments ?? []),
                output: event.output ?? part.output,
              }
            : part,
        ),
      }));

    case 'clarify_requested': {
      const updated = updateAssistant(detail, event.messageId, (message) => {
        const parts = finalizeReasoning(message.parts).slice();
        const exists = parts.some(
          (part) => part.kind === 'clarify' && part.clarifyId === event.clarify.clarifyId,
        );
        if (!exists) {
          parts.push({
            kind: 'clarify',
            ...event.clarify,
            state: 'pending',
            selected: [],
          });
        }
        return { ...message, activity: undefined, parts };
      });
      return { ...updated, pendingClarify: event.clarify };
    }

    case 'clarify_settled': {
      let targetIndex = -1;
      for (let index = 0; index < detail.messages.length; index += 1) {
        const message = detail.messages[index];
        if (
          message.role === 'assistant' &&
          message.parts.some(
            (part) => part.kind === 'clarify' && part.clarifyId === event.clarifyId,
          )
        ) {
          targetIndex = index;
          break;
        }
      }
      const clearsPending = detail.pendingClarify?.clarifyId === event.clarifyId;
      if (targetIndex < 0 && !clearsPending) return detail;
      let messages = detail.messages;
      if (targetIndex >= 0) {
        const message = detail.messages[targetIndex] as AssistantMessage;
        const parts = message.parts.map((part) =>
          part.kind === 'clarify' && part.clarifyId === event.clarifyId
            ? {
                ...part,
                state: 'settled' as const,
                reason: event.reason,
                detail: event.detail,
                selected: [],
              }
            : part,
        );
        messages = detail.messages.slice();
        messages[targetIndex] = { ...message, parts };
      }
      return {
        ...detail,
        messages,
        pendingClarify: clearsPending ? null : detail.pendingClarify,
      };
    }

    case 'attachment_added':
      return updateAssistant(detail, event.messageId, (message) => {
        const attachments = message.attachments ?? [];
        if (attachments.some((item) => item.id === event.attachment.id)) return message;
        return { ...message, attachments: [...attachments, event.attachment] };
      });

    case 'usage': {
      const updated = updateAssistant(detail, event.messageId, (message) => ({
        ...message,
        usage: event.usage,
      }));
      return {
        ...updated,
        usage: {
          promptTokens: detail.usage.promptTokens + event.usage.promptTokens,
          completionTokens: detail.usage.completionTokens + event.usage.completionTokens,
          totalTokens: detail.usage.totalTokens + event.usage.totalTokens,
          cachedTokens:
            (detail.usage.cachedTokens ?? 0) + (event.usage.cachedTokens ?? 0),
          costUsd: Number((detail.usage.costUsd + event.usage.costUsd).toFixed(5)),
        },
      };
    }

    case 'notice': {
      return updateAssistant(detail, event.messageId, (message) => {
        const parts = finalizeReasoning(message.parts).slice();
        parts.push({ kind: 'notice', tone: event.tone, text: event.text });
        return { ...message, activity: undefined, parts };
      });
    }

    case 'activity':
      return updateAssistant(detail, event.messageId, (message) => {
        const activity = event.activity ?? undefined;
        if ((message.activity ?? undefined) === activity) return message;
        return { ...message, activity };
      });

    case 'context_usage':
      return { ...detail, contextUsage: event.contextUsage };

    case 'system_message': {
      const messages = detail.messages.slice();
      const last = messages[messages.length - 1];
      if (
        last &&
        last.role === 'assistant' &&
        last.state === 'streaming' &&
        last.parts.length === 0
      ) {
        // Keep an in-turn notice (for example automatic memory recall) above
        // the assistant bubble that has only just been created.
        messages.splice(messages.length - 1, 0, event.message);
      } else {
        messages.push(event.message);
      }
      return { ...detail, messages };
    }

    case 'completed': {
      const updated = updateAssistant(detail, event.messageId, (message) => ({
        ...message,
        state: 'completed',
        activity: undefined,
        parts: finalizeReasoning(message.parts),
      }));
      // Running is owned by the authoritative conversation_upsert/snapshot:
      // a late terminal event from a previous queued turn must not clear a
      // newer turn's state.
      return {
        ...updated,
        pendingClarify: terminalBelongsToLatestTurn(detail, event.messageId)
          ? null
          : updated.pendingClarify,
      };
    }

    case 'interrupted': {
      const updated = updateAssistant(detail, event.messageId, (message) => {
        const parts = finalizeReasoning(message.parts).slice();
        parts.push({ kind: 'notice', tone: 'warn', text: `已中断（${event.reason}）` });
        return { ...message, state: 'interrupted', activity: undefined, parts };
      });
      return {
        ...updated,
        pendingClarify: terminalBelongsToLatestTurn(detail, event.messageId)
          ? null
          : updated.pendingClarify,
      };
    }

    case 'failed': {
      const updated = updateAssistant(detail, event.messageId, (message) => {
        const parts = finalizeReasoning(message.parts).slice();
        parts.push({ kind: 'notice', tone: 'error', text: `失败：${event.error}` });
        return { ...message, state: 'failed', activity: undefined, parts };
      });
      return {
        ...updated,
        pendingClarify: terminalBelongsToLatestTurn(detail, event.messageId)
          ? null
          : updated.pendingClarify,
      };
    }

    case 'queue_updated':
      return { ...detail, queue: event.queue };

    case 'steer_updated':
      return { ...detail, steers: event.steers };

    case 'todo_updated':
      return { ...detail, todos: event.todos };

    case 'conversation_updated':
      return { ...detail, running: event.meta.running, meta: event.meta };

    case 'snapshot': {
      const merged = mergeSnapshotMessages(detail.messages, event.conversation.messages);
      if (!merged.keptOlder) return event.conversation;
      return {
        ...event.conversation,
        messages: merged.messages,
        hasMore: detail.hasMore,
        nextBeforeSeq: detail.nextBeforeSeq,
      };
    }

    default:
      return detail;
  }
}
