import type { Dispatch, SetStateAction } from 'react';
import { act, renderHook, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { useConversationSync } from './useConversationSync';
import { getDraft, setDraft } from '../draftStore';
import type { GatewayBackend } from '../gatewayBackend';
import type { AppAuthState, ConversationDetail, GlobalEvent } from '../types';

function meta(id: string) {
  return {
    id,
    title: `Conversation ${id}`,
    model: 'model',
    createdAt: '2026-01-01T00:00:00Z',
    updatedAt: '2026-01-01T00:00:00Z',
    preview: '',
    running: false,
  };
}

function detail(id: string): ConversationDetail {
  return {
    meta: meta(id),
    messages: [],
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

function setter<T>() {
  return vi.fn() as unknown as Dispatch<SetStateAction<T>>;
}

describe('useConversationSync global events', () => {
  it('falls back when the active conversation is removed and clears its draft/attachments', async () => {
    let globalListener: ((event: GlobalEvent) => void) | null = null;
    const unsubscribeGlobal = vi.fn();
    const subscribeUnsub = vi.fn();
    const conversations = [meta('a'), meta('b')];
    const backend = {
      subscribeGlobal: vi.fn((listener: (event: GlobalEvent) => void) => {
        globalListener = listener;
        return unsubscribeGlobal;
      }),
      listConversations: vi.fn(async () => ({
        conversations: structuredClone(conversations),
        hasMore: false,
      })),
      listNotifications: vi.fn(async () => ({ notifications: [], unreadCount: 0 })),
      getConversation: vi.fn(async (id: string) => detail(id)),
      peekConversation: vi.fn(() => null),
      subscribe: vi.fn(() => subscribeUnsub),
      releaseConversation: vi.fn(),
    };
    const sessionConversationsRef = { current: [...conversations] };
    const setConversations = vi.fn((next: unknown) => {
      if (Array.isArray(next)) sessionConversationsRef.current = next;
    });
    const activeIdRef = { current: 'a' as string | null };
    const setDetail = setter<ConversationDetail | null>();
    const setConversationsLoading = setter<boolean>();
    const setConversationsError = setter<string | null>();
    const setConversationsHasMore = setter<boolean>();
    const setActiveId = setter<string | null>();
    const setBooted = setter<boolean>();
    const setDetailError = setter<unknown>();
    const setSyncedDetailId = setter<string | null>();
    const setPendingFocus = setter<unknown>();
    const session = {
      activeId: 'a',
      activeIdRef,
      detail: null,
      detailError: null,
      detailRetryToken: 0,
      pendingFocus: null,
      syncedDetailId: null,
      conversationsRef: sessionConversationsRef,
      setConversations,
      setConversationsLoading,
      setConversationsError,
      setConversationsHasMore,
      setActiveId,
      setBooted,
      setDetail,
      setDetailError,
      setSyncedDetailId,
      setPendingFocus,
    };
    const notifications = {
      refresh: vi.fn(async () => undefined),
      applySnapshot: vi.fn(),
      setError: vi.fn(),
      setLoading: vi.fn(),
      receiveNotification: vi.fn(),
    };
    const navigation = {
      resetActiveConversationAfterRemoval: vi.fn(),
      openNotificationRef: { current: vi.fn() },
    };
    const clearConversationAttachments = vi.fn();
    const message = { warning: vi.fn(), error: vi.fn(), info: vi.fn() };
    const toast = { open: vi.fn() };

    setDraft('a', 'keep me?');
    renderHook(() =>
      useConversationSync({
        backend: backend as unknown as GatewayBackend,
        authState: 'ready' as AppAuthState,
        message,
        toast,
        session: session as never,
        notifications: notifications as never,
        navigation: navigation as never,
        clearConversationAttachments,
      }),
    );
    await waitFor(() => expect(backend.listConversations).toHaveBeenCalled());
    await waitFor(() => expect(globalListener).toBeTypeOf('function'));
    expect(getDraft('a')).toBe('keep me?');

    act(() => {
      globalListener?.({ type: 'conversation_removed', id: 'a' });
    });

    expect(clearConversationAttachments).toHaveBeenCalledWith('a');
    expect(getDraft('a')).toBe('');
    expect(setConversations).toHaveBeenCalledWith([meta('b')]);
    expect(navigation.resetActiveConversationAfterRemoval).toHaveBeenCalledWith('b');

    // Non-active removal updates the cached list and only clears matching detail.
    act(() => {
      globalListener?.({ type: 'conversation_removed', id: 'b' });
    });
    expect(navigation.resetActiveConversationAfterRemoval).toHaveBeenCalledTimes(1);
    expect(sessionConversationsRef.current).toEqual([]);
  });
});
