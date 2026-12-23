import { act, renderHook } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { useNavigation } from './useNavigation';
import type { GatewayBackend } from '../gatewayBackend';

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
  const backend = { peekConversation: vi.fn(() => null), deleteConversation: vi.fn() } as unknown as GatewayBackend;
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
