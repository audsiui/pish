import { describe, expect, it } from 'vitest';
import { applyConversationEvent } from './conversationState';
import type { ChatMessage, ConversationDetail, ConversationEvent } from './types';

function userMessage(id: string, text = id): ChatMessage {
  return { id, role: 'user', text, at: '2026-01-01T00:00:00Z' };
}

function detail(messages: ChatMessage[], hasMore = true, nextBeforeSeq: number | null = 4): ConversationDetail {
  return {
    meta: {
      id: 'conversation-1',
      title: 'Test',
      model: 'model',
      createdAt: '2026-01-01T00:00:00Z',
      updatedAt: '2026-01-01T00:00:00Z',
      preview: '',
      running: false,
    },
    messages,
    queue: [],
    steers: [],
    pendingClarify: null,
    settings: { reasoning: 'auto' },
    contextUsage: {
      usedTokens: 0,
      contextWindow: 1000,
      reservedOutputTokens: 0,
      compressionThreshold: 800,
      systemPromptTokens: 0,
      toolTokens: 0,
      messageTokens: 0,
      messageCount: 0,
      source: 'estimated',
    },
    usage: {
      promptTokens: 0,
      completionTokens: 0,
      totalTokens: 0,
      cachedTokens: 0,
      costUsd: 0,
    },
    subagentUsage: {
      promptTokens: 0,
      completionTokens: 0,
      totalTokens: 0,
      cachedTokens: 0,
      costUsd: 0,
    },
    running: false,
    paused: false,
    todos: [],
    hasMore,
    nextBeforeSeq,
  };
}

function snapshotEvent(messages: ChatMessage[]): ConversationEvent {
  return {
    type: 'snapshot',
    conversation: detail(messages, false, null),
  };
}

function messageIds(messages: ChatMessage[]): string[] {
  return messages.map((message) => message.id);
}

describe('applyConversationEvent snapshot merge', () => {
  it('keeps locally loaded older history and applies the fresh latest page', () => {
    const previous = detail(
      [userMessage('old-1'), userMessage('m-2'), userMessage('m-3', 'stale')],
      true,
      2,
    );
    const incoming = [userMessage('m-3', 'fresh'), userMessage('m-4')];
    const next = applyConversationEvent(previous, snapshotEvent(incoming));

    expect(messageIds(next.messages)).toEqual(['old-1', 'm-2', 'm-3', 'm-4']);
    expect(next.messages[2]).toMatchObject({ id: 'm-3', text: 'fresh' });
    expect(next.hasMore).toBe(true);
    expect(next.nextBeforeSeq).toBe(2);
  });

  it('drops archived tail messages missing from the snapshot', () => {
    const previous = detail(
      [userMessage('m-1'), userMessage('m-2'), userMessage('m-3'), userMessage('m-4')],
      true,
      1,
    );
    const next = applyConversationEvent(
      previous,
      snapshotEvent([userMessage('m-2'), userMessage('m-3')]),
    );

    expect(messageIds(next.messages)).toEqual(['m-1', 'm-2', 'm-3']);
    expect(next.nextBeforeSeq).toBe(1);
  });

  it('replaces everything when the snapshot shares no message ids', () => {
    const previous = detail([userMessage('old-1'), userMessage('old-2')], true, 5);
    const next = applyConversationEvent(
      previous,
      snapshotEvent([userMessage('new-1'), userMessage('new-2')]),
    );

    expect(messageIds(next.messages)).toEqual(['new-1', 'new-2']);
    expect(next.hasMore).toBe(false);
    expect(next.nextBeforeSeq).toBeNull();
  });

  it('replaces with an empty snapshot when history was cleared', () => {
    const previous = detail([userMessage('old-1')]);
    const next = applyConversationEvent(previous, snapshotEvent([]));
    expect(next.messages).toEqual([]);
  });
});
