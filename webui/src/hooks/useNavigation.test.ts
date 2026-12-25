import { act, renderHook } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { useNavigation } from './useNavigation';
import type { GatewayBackend } from '../gatewayBackend';
import type { ConversationDetail } from '../types';

vi.mock('../unsavedGuard', () => ({
  hasUnsavedChanges: vi.fn(() => false),
}));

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

function createControllers() {
  const setSidebarOpen = vi.fn();
  const setSettingsOpen = vi.fn();
  const setActiveId = vi.fn();
  const setDetail = vi.fn();
  const setDetailError = vi.fn();
  const setDetailRetryToken = vi.fn();
  const setSyncedDetailId = vi.fn();
  const setPendingFocus = vi.fn();
  const setBooted = vi.fn();
  const setView = vi.fn();
  const activeIdRef = { current: 'a' as string | null };
  const session = {
    activeId: 'a',
    detail: null as ConversationDetail | null,
    activeIdRef,
    setActiveId,
    conversations: [meta('a'), meta('b')],
    detailError: null,
    setDetail,
    setDetailError,
    setDetailRetryToken,
    setSyncedDetailId,
    setPendingFocus,
    setBooted,
    setView,
    view: 'chat',
    sidebarOpen: true,
    setSidebarOpen,
    setSettingsOpen,
    renameTarget: null,
    setRenameTarget: vi.fn(),
    renameValue: '',
    setRenameValue: vi.fn(),
  };
  const subagents = {
    clearList: vi.fn(),
    clearSelection: vi.fn(),
    setOpen: vi.fn(),
    bumpReload: vi.fn(),
    refresh: vi.fn(),
    selectAndReload: vi.fn(),
    backToParent: vi.fn(),
  };
  const processes = {
    clearList: vi.fn(),
    clearSelection: vi.fn(),
    setOpen: vi.fn(),
    setSelectedId: vi.fn(),
    selectFromStrip: vi.fn(),
    openDrawer: vi.fn(),
  };
  const notifications = {
    refresh: vi.fn(),
    prepareOpenTarget: vi.fn(async () => true),
    open: false,
    setOpen: vi.fn(),
  };
  const backend = {
    peekConversation: vi.fn(() => null),
    deleteConversation: vi.fn(),
    createConversation: vi.fn(async () => meta('new-c')),
    renameConversation: vi.fn(async () => undefined),
  } as unknown as GatewayBackend;
  const message = { success: vi.fn(), warning: vi.fn(), error: vi.fn() };
  const modal = { confirm: vi.fn() };
  const drawer = () => ({
    runAfterClose: (_open: boolean, _close: (open: boolean) => void, action: () => void) => action(),
    flush: vi.fn(),
  });
  const options = {
    backend,
    message,
    modal,
    session: session as never,
    subagents: subagents as never,
    processes: processes as never,
    notifications: notifications as never,
    clearConversationAttachments: vi.fn(),
    sidebarDrawer: drawer(),
    notificationsDrawer: drawer(),
    subagentsDrawer: drawer(),
    setPendingCronRunId: vi.fn(),
  };
  return {
    options,
    backend,
    message,
    session,
    subagents,
    processes,
    setSidebarOpen,
    setSettingsOpen,
    setActiveId,
    setPendingFocus,
  };
}

describe('useNavigation removal and sidebar behavior', () => {
  it('resets the active conversation on remote removal without closing the mobile sidebar', () => {
    const { options, session, subagents, processes, setSidebarOpen, setSettingsOpen, setActiveId, setPendingFocus } =
      createControllers();
    const { result } = renderHook(() => useNavigation(options));
    act(() => {
      result.current.resetActiveConversationAfterRemoval('b');
    });
    expect(setActiveId).toHaveBeenCalledWith('b');
    expect(setPendingFocus).toHaveBeenCalledWith(null);
    expect(session.activeIdRef.current).toBe('b');
    expect(subagents.clearList).toHaveBeenCalled();
    expect(subagents.bumpReload).toHaveBeenCalled();
    expect(processes.clearSelection).toHaveBeenCalled();
    expect(setSettingsOpen).toHaveBeenCalledWith(false);
    expect(setSidebarOpen).not.toHaveBeenCalled();

    // Explicit navigation still closes the mobile sidebar drawer.
    act(() => {
      result.current.selectConversation('b');
    });
    expect(setSidebarOpen).toHaveBeenCalledWith(false);
  });
});

describe('useNavigation new conversation reuse and create lock', () => {
  function blankDetail(): ConversationDetail {
    return {
      meta: meta('a'),
      messages: [],
      running: false,
      paused: false,
      queue: [],
      usage: { inputTokens: 0, outputTokens: 0 },
      contextUsage: { usedTokens: 0, maxTokens: 100000, ratio: 0 },
      hasMore: false,
    } as unknown as ConversationDetail;
  }

  it('reuses the current empty conversation instead of creating another one', async () => {
    const { options, backend, session } = createControllers();
    session.detail = blankDetail();
    session.activeId = 'a';
    options.session = { ...session, detail: session.detail, activeId: 'a' } as never;
    const { result } = renderHook(() => useNavigation(options));

    await act(async () => {
      result.current.handleNewConversation();
    });

    expect(backend.createConversation).not.toHaveBeenCalled();
    expect(session.setView).toHaveBeenCalledWith('chat');
    expect(session.setActiveId).not.toHaveBeenCalledWith('new-c');
  });

  it('creates only once when handleNewConversation is called concurrently on a non-empty conversation', async () => {
    const { options, backend, session, setActiveId } = createControllers();
    session.detail = { ...blankDetail(), messages: [{ id: 'm1' }] } as unknown as ConversationDetail;
    options.session = { ...session, detail: session.detail } as never;
    let release: ((m: ReturnType<typeof meta>) => void) | undefined;
    vi.mocked(backend.createConversation).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          release = resolve;
        }),
    );
    const { result } = renderHook(() => useNavigation(options));

    await act(async () => {
      result.current.handleNewConversation();
      result.current.handleNewConversation();
    });
    expect(backend.createConversation).toHaveBeenCalledTimes(1);

    await act(async () => {
      release?.(meta('new-c'));
    });
    expect(session.activeIdRef.current).toBe('new-c');
    expect(setActiveId).toHaveBeenCalledWith('new-c');
    expect(session.setSettingsOpen).toHaveBeenCalledWith(false);
    expect(session.setSidebarOpen).toHaveBeenCalledWith(false);

    // Lock is released afterwards so a later new conversation can be created.
    vi.mocked(backend.createConversation).mockResolvedValueOnce(meta('newer-c'));
    await act(async () => {
      result.current.handleNewConversation();
    });
    expect(backend.createConversation).toHaveBeenCalledTimes(2);
  });
});
