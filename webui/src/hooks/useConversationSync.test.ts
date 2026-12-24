import type { Dispatch, SetStateAction } from 'react';
import { act, renderHook, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { useConversationSync } from './useConversationSync';
import { getDraft, setDraft } from '../draftStore';
import type { GatewayBackend } from '../gatewayBackend';
import type {
  AppAuthState,
  ConversationDetail,
  ConversationEvent,
  ConversationMeta,
  GlobalEvent,
} from '../types';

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

function createSyncHarness(options: {
  conversations?: ConversationMeta[];
  conversation?: ConversationDetail;
}) {
  let globalListener: ((event: GlobalEvent) => void) | null = null;
  let detailListener: ((event: ConversationEvent) => void) | null = null;
  const currentConversation = options.conversation ?? detail('a');
  const conversations = options.conversations ?? [meta('a'), meta('b')];
  const backend = {
    subscribeGlobal: vi.fn((listener: (event: GlobalEvent) => void) => {
      globalListener = listener;
      return vi.fn();
    }),
    listConversations: vi.fn(async () => ({
      conversations: structuredClone(conversations),
      hasMore: false,
    })),
    listNotifications: vi.fn(async () => ({ notifications: [], unreadCount: 0 })),
    getConversation: vi.fn(async (id: string) =>
      id === currentConversation.meta.id ? structuredClone(currentConversation) : detail(id),
    ),
    peekConversation: vi.fn(() => null),
    subscribe: vi.fn((_id: string, listener: (event: ConversationEvent) => void) => {
      detailListener = listener;
      return vi.fn();
    }),
    releaseConversation: vi.fn(),
  };
  const conversationsRef = { current: [...conversations] };
  const setConversations = vi.fn((next: unknown) => {
    if (Array.isArray(next)) conversationsRef.current = next as ConversationMeta[];
  });
  let detailState: ConversationDetail | null = currentConversation;
  const setDetail = vi.fn((action: SetStateAction<ConversationDetail | null>) => {
    const prev = detailState;
    const next = typeof action === 'function' ? action(prev) : action;
    detailState = next;
  });
  const session = {
    activeId: currentConversation.meta.id,
    activeIdRef: { current: currentConversation.meta.id },
    detail: currentConversation,
    detailError: null,
    detailRetryToken: 0,
    pendingFocus: null,
    syncedDetailId: null,
    conversationsRef,
    setConversations,
    setConversationsLoading: setter<boolean>(),
    setConversationsError: setter<string | null>(),
    setConversationsHasMore: setter<boolean>(),
    setActiveId: setter<string | null>(),
    setBooted: setter<boolean>(),
    setDetail,
    setDetailError: setter<unknown>(),
    setSyncedDetailId: setter<string | null>(),
    setPendingFocus: setter<unknown>(),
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
  const message = { warning: vi.fn(), error: vi.fn(), info: vi.fn() };
  const toast = { open: vi.fn() };
  renderHook(() =>
    useConversationSync({
      backend: backend as unknown as GatewayBackend,
      authState: 'ready' as AppAuthState,
      message,
      toast,
      session: session as never,
      notifications: notifications as never,
      navigation: navigation as never,
      clearConversationAttachments: vi.fn(),
    }),
  );
  return {
    backend,
    conversationsRef,
    setConversations,
    setDetail,
    detail: () => detailState,
    globalListener: () => globalListener,
    detailListener: () => detailListener,
  };
}

function streamingDetail(id: string, running: boolean): ConversationDetail {
  const runningMeta = { ...meta(id), running };
  return {
    ...detail(id),
    running,
    meta: runningMeta,
    messages: [
      {
        id: `${id}-a1`,
        role: 'assistant',
        parts: [],
        state: 'streaming',
        at: '2026-01-01T00:00:00Z',
      },
    ],
  };
}

describe('useConversationSync running state', () => {
  it('clears a background conversation while the active conversation stays running and consistent', async () => {
    const activeMeta = { ...meta('a'), updatedAt: '2026-01-01T00:00:00Z', running: true };
    const backgroundMeta = {
      ...meta('b'),
      updatedAt: '2026-01-01T00:01:00Z',
      running: true,
    };
    const harness = createSyncHarness({
      conversations: [activeMeta, backgroundMeta],
      conversation: streamingDetail('a', true),
    });
    await waitFor(() => expect(harness.globalListener()).toBeTypeOf('function'));
    await waitFor(() => expect(harness.detailListener()).toBeTypeOf('function'));
    await waitFor(() => expect(harness.setConversations).toHaveBeenCalled());

    const idleBackground = {
      ...backgroundMeta,
      title: 'Background finished',
      updatedAt: '2026-01-01T00:02:00Z',
      running: false,
    };
    act(() => {
      harness.globalListener()?.({ type: 'conversation_upsert', meta: idleBackground });
    });

    expect(harness.conversationsRef.current.map((item) => [item.id, item.running])).toEqual([
      ['b', false],
      ['a', true],
    ]);
    expect(harness.setConversations).toHaveBeenLastCalledWith([
      { ...idleBackground, updatedAt: '2026-01-01T00:02:00Z' },
      activeMeta,
    ]);
    // The active conversation detail was untouched by B's upsert.
    expect(harness.detail()).toMatchObject({
      meta: { id: 'a', running: true },
      running: true,
    });
    expect(harness.detail()?.messages).toHaveLength(1);

    const idleActive = {
      ...activeMeta,
      updatedAt: '2026-01-01T00:03:00Z',
      running: false,
    };
    act(() => {
      harness.globalListener()?.({ type: 'conversation_upsert', meta: idleActive });
    });
    expect(harness.conversationsRef.current.map((item) => [item.id, item.running])).toEqual([
      ['a', false],
      ['b', false],
    ]);
    expect(harness.detail()).toMatchObject({
      running: false,
      meta: { id: 'a', running: false },
    });
    // Existing detail fields stay intact.
    expect(harness.detail()?.usage).toEqual(detail('a').usage);
  });

  it('does not clear running when a terminal event and the next turn start land in separate rAF batches', async () => {
    const activeMeta = { ...meta('a'), running: true };
    const harness = createSyncHarness({
      conversations: [activeMeta],
      conversation: streamingDetail('a', true),
    });
    await waitFor(() => expect(harness.detailListener()).toBeTypeOf('function'));
    await waitFor(() => expect(harness.setConversations).toHaveBeenCalled());

    // Authoritative queued-turn boundary upsert arrives while the old turn's
    // terminal event is still in flight.
    act(() => {
      harness.globalListener()?.({
        type: 'conversation_upsert',
        meta: { ...activeMeta, updatedAt: '2026-01-01T00:01:00Z' },
      });
    });
    const conversationCallsBefore = harness.setConversations.mock.calls.length;
    act(() => {
      harness.detailListener()?.({ type: 'completed', messageId: 'a-a1' });
    });
    await waitFor(() =>
      expect(harness.detail()?.messages[0]).toMatchObject({ id: 'a-a1', state: 'completed' }),
    );
    expect(harness.detail()).toMatchObject({ running: true, meta: { running: true } });
    expect(harness.conversationsRef.current[0]?.running).toBe(true);
    expect(harness.setConversations.mock.calls.length).toBe(conversationCallsBefore);

    // The next turn's assistant_started arrives in a later animation frame.
    act(() => {
      harness.detailListener()?.({
        type: 'assistant_started',
        messageId: 'a-a2',
        turnId: 't2',
      });
    });
    await waitFor(() => expect(harness.detail()?.messages).toHaveLength(2));
    expect(harness.detail()).toMatchObject({ running: true, meta: { running: true } });
    expect(harness.detail()?.messages[1]).toMatchObject({
      id: 'a-a2',
      state: 'streaming',
    });
    expect(harness.conversationsRef.current[0]?.running).toBe(true);
    expect(harness.setConversations.mock.calls.length).toBe(conversationCallsBefore);

    // Only the authoritative final upsert clears both detail and sidebar.
    act(() => {
      harness.globalListener()?.({
        type: 'conversation_upsert',
        meta: {
          ...activeMeta,
          updatedAt: '2026-01-01T00:02:00Z',
          running: false,
        },
      });
    });
    expect(harness.detail()).toMatchObject({ running: false, meta: { running: false } });
    expect(harness.conversationsRef.current[0]?.running).toBe(false);
  });

  it('ignores an old terminal event that arrives after the next turn already started', async () => {
    const activeMeta = { ...meta('a'), running: true };
    const harness = createSyncHarness({
      conversations: [activeMeta],
      conversation: streamingDetail('a', true),
    });
    await waitFor(() => expect(harness.detailListener()).toBeTypeOf('function'));
    await waitFor(() => expect(harness.setConversations).toHaveBeenCalled());
    const conversationCallsBefore = harness.setConversations.mock.calls.length;

    act(() => {
      harness.detailListener()?.({
        type: 'assistant_started',
        messageId: 'a-a2',
        turnId: 't2',
      });
    });
    await waitFor(() => expect(harness.detail()?.messages).toHaveLength(2));
    act(() => {
      harness.detailListener()?.({
        type: 'clarify_requested',
        messageId: 'a-a2',
        clarify: {
          clarifyId: 'clarify-new',
          question: 'Which one?',
          multiSelect: false,
          index: 1,
          total: 1,
          choices: [{ label: 'A' }],
        },
      });
    });
    await waitFor(() =>
      expect(harness.detail()?.pendingClarify?.clarifyId).toBe('clarify-new'),
    );

    act(() => {
      harness.detailListener()?.({ type: 'completed', messageId: 'a-a1' });
    });
    await waitFor(() =>
      expect(harness.detail()?.messages[0]).toMatchObject({ id: 'a-a1', state: 'completed' }),
    );
    expect(harness.detail()).toMatchObject({
      running: true,
      meta: { running: true },
      pendingClarify: { clarifyId: 'clarify-new' },
    });
    expect(harness.detail()?.messages[1]).toMatchObject({
      id: 'a-a2',
      state: 'streaming',
    });
    expect(harness.conversationsRef.current[0]?.running).toBe(true);
    expect(harness.setConversations.mock.calls.length).toBe(conversationCallsBefore);
  });
});
