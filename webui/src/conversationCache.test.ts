import { describe, expect, it } from 'vitest';
import {
  findFocusMessage,
  hasTemporaryMessages,
  isTemporaryMessageId,
  subscribeParamsForCache,
  type CachedConversation,
} from './conversationCache';
import type { ChatMessage, ConversationDetail } from './types';

function user(id: string): ChatMessage {
  return { id, role: 'user', text: id, at: '2026-01-01T00:00:00Z' };
}

function assistant(id: string, sourceIds?: string[]): ChatMessage {
  return {
    id,
    role: 'assistant',
    parts: [],
    state: 'completed',
    at: '2026-01-01T00:00:00Z',
    ...(sourceIds ? { sourceIds } : {}),
  };
}

function detail(messages: ChatMessage[]): ConversationDetail {
  return {
    meta: {
      id: 'c1',
      title: 'Test',
      model: 'm',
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
    usage: { promptTokens: 0, completionTokens: 0, totalTokens: 0, cachedTokens: 0, costUsd: 0 },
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
    hasMore: false,
    nextBeforeSeq: null,
  };
}

describe('conversationCache', () => {
  it('identifies temporary live message ids and details containing them', () => {
    expect(isTemporaryMessageId('user-123')).toBe(true);
    expect(isTemporaryMessageId('turn-123')).toBe(true);
    expect(isTemporaryMessageId('pending-123')).toBe(true);
    expect(isTemporaryMessageId('sys-123')).toBe(true);
    expect(isTemporaryMessageId('550e8400-e29b')).toBe(false);
    expect(hasTemporaryMessages(detail([user('m-1'), assistant('turn-1')]))).toBe(true);
    expect(hasTemporaryMessages(detail([user('m-1'), assistant('a-1')]))).toBe(false);
  });

  it('finds focus messages by id or assistant source ids', () => {
    const messages = [user('u-1'), assistant('a-1', ['u-1'])];
    expect(findFocusMessage(messages, 'u-1')?.id).toBe('u-1');
    expect(findFocusMessage(messages, 'a-1')?.id).toBe('a-1');
    expect(findFocusMessage([assistant('a-1', ['source-1'])], 'source-1')?.id).toBe('a-1');
    expect(findFocusMessage([user('u-2')], 'missing')).toBeNull();
  });

  it('builds delta subscribe params only for safe cached state', () => {
    const base: CachedConversation = {
      detail: detail([user('m-1'), assistant('a-1')]),
      latestSeq: 7,
      epoch: 'epoch-1',
    };
    expect(subscribeParamsForCache('c1', base)).toEqual({
      id: 'c1',
      sinceSeq: 7,
      epoch: 'epoch-1',
    });
    expect(subscribeParamsForCache('c1', base, true)).toEqual({ id: 'c1', sinceSeq: null });
    expect(subscribeParamsForCache('c1', null)).toEqual({ id: 'c1', sinceSeq: null });
    const temporary: CachedConversation = {
      detail: detail([user('m-1'), assistant('turn-9')]),
      latestSeq: 9,
      epoch: 'epoch-1',
    };
    expect(subscribeParamsForCache('c1', temporary)).toEqual({ id: 'c1', sinceSeq: null });
  });
});
