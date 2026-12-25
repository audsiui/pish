import { useCallback, useEffect, useRef, useState } from 'react';
import type { GatewayBackend } from '../gatewayBackend';
import { removeDraft } from '../draftStore';
import { hasUnsavedChanges } from '../unsavedGuard';
import { describeError } from '../utils/errors';
import { focusComposerInput } from '../utils/dom';
import type {
  ConversationDetail,
  ConversationMeta,
  NotificationInfo,
  SearchHit,
} from '../types';
import type { DrawerActionController } from './useDrawerAction';
import type { ChatSessionController } from './useChatSession';
import type { NotificationsController } from './useNotifications';
import type { ProcessesController } from './useProcesses';
import type { SubagentsController } from './useSubagents';
import type { BackgroundProcessInfo, SubagentInfo, AppView } from '../types';

interface MessageApi {
  success: (content: string) => void;
  warning: (content: string) => void;
  error: (content: string) => void;
}

interface ModalApi {
  confirm: (config: {
    title: string;
    content: string;
    okText: string;
    cancelText: string;
    okButtonProps?: { danger?: boolean };
    centered?: boolean;
    zIndex?: number;
    onOk?: () => void | Promise<void>;
  }) => void;
}

interface UseNavigationOptions {
  backend: GatewayBackend;
  message: MessageApi;
  modal: ModalApi;
  session: ChatSessionController;
  subagents: SubagentsController;
  processes: ProcessesController;
  notifications: NotificationsController;
  clearConversationAttachments: (conversationId: string) => void;
  sidebarDrawer: DrawerActionController;
  notificationsDrawer: DrawerActionController;
  subagentsDrawer: DrawerActionController;
  setPendingCronRunId: (runId: string | null) => void;
}

export function useNavigation({
  backend,
  message,
  modal,
  session,
  subagents,
  processes,
  notifications,
  clearConversationAttachments,
  sidebarDrawer,
  notificationsDrawer,
  subagentsDrawer,
  setPendingCronRunId,
}: UseNavigationOptions) {
  const {
    activeId,
    activeIdRef,
    setActiveId,
    conversations,
    detailError,
    setDetail,
    setDetailError,
    setDetailRetryToken,
    setSyncedDetailId,
    setPendingFocus,
    setBooted,
    setView,
    view,
    sidebarOpen,
    setSidebarOpen,
    setSettingsOpen,
    renameTarget,
    setRenameTarget,
    renameValue,
    setRenameValue,
  } = session;

  const confirmDiscard = useCallback(
    (action: () => void, title = '放弃未保存的修改？') => {
      if (!hasUnsavedChanges()) {
        action();
        return;
      }
      modal.confirm({
        title,
        content: '离开后，尚未保存的修改将会丢失。',
        okText: '放弃修改',
        cancelText: '继续编辑',
        okButtonProps: { danger: true },
        centered: true,
        zIndex: 1200,
        onOk: action,
      });
    },
    [modal],
  );

  const clearSubagentPanel = useCallback(
    (options: { lists?: boolean; close?: boolean; bump?: boolean } = {}) => {
      if (options.lists) subagents.clearList();
      subagents.clearSelection();
      if (options.close) subagents.setOpen(false);
      if (options.bump) subagents.bumpReload();
    },
    [subagents],
  );

  const clearProcessPanel = useCallback(
    (options: { lists?: boolean; close?: boolean } = {}) => {
      if (options.lists) processes.clearList();
      processes.clearSelection();
      if (options.close) processes.setOpen(false);
    },
    [processes],
  );

  const closeNavigationPanels = useCallback(
    (
      options: {
        lists?: boolean;
        bump?: boolean;
        closeSettings?: boolean;
        closeSidebar?: boolean;
      } = {},
    ) => {
      if (options.closeSidebar !== false) setSidebarOpen(false);
      if (options.closeSettings !== false) setSettingsOpen(false);
      clearSubagentPanel({ lists: options.lists, close: true, bump: options.bump });
      clearProcessPanel({ lists: options.lists, close: true });
    },
    [clearProcessPanel, clearSubagentPanel, setSettingsOpen, setSidebarOpen],
  );

  const switchActiveConversation = useCallback(
    (id: string | null, nextDetail: ConversationDetail | null) => {
      activeIdRef.current = id;
      setActiveId(id);
      setDetail(nextDetail);
      setDetailError(null);
      setSyncedDetailId(null);
    },
    [activeIdRef, setActiveId, setDetail, setDetailError, setSyncedDetailId],
  );

  const selectConversation = useCallback(
    (id: string) => {
      const apply = () => {
        const switching = id !== activeId;
        setView('chat');
        closeNavigationPanels({ lists: switching, closeSettings: switching });
        if (!switching) {
          if (detailError?.conversationId === id) {
            setDetailError(null);
            setDetailRetryToken((value) => value + 1);
          }
          return;
        }
        setPendingFocus(null);
        switchActiveConversation(id, backend.peekConversation(id));
      };
      const run = () =>
        sidebarDrawer.runAfterClose(sidebarOpen, setSidebarOpen, apply);
      if (id === activeId && view === 'chat') {
        run();
        return;
      }
      confirmDiscard(run);
    },
    [
      activeId,
      backend,
      closeNavigationPanels,
      confirmDiscard,
      detailError?.conversationId,
      setDetailError,
      setDetailRetryToken,
      setPendingFocus,
      setSidebarOpen,
      setView,
      sidebarDrawer,
      sidebarOpen,
      switchActiveConversation,
      view,
    ],
  );

  const creatingConversationRef = useRef(false);
  const handleNewConversation = useCallback(() => {
    const createAndSwitch = async () => {
      if (creatingConversationRef.current) return;
      creatingConversationRef.current = true;
      try {
        const current = session.detail;
        if (
          current &&
          current.meta.id === activeId &&
          current.messages.length === 0 &&
          !current.running &&
          (current.queue?.length ?? 0) === 0
        ) {
          setView('chat');
          closeNavigationPanels({ lists: true });
          focusComposerInput();
          return;
        }
        const meta = await backend.createConversation();
        setView('chat');
        closeNavigationPanels({ lists: true });
        setPendingFocus(null);
        switchActiveConversation(meta.id, null);
        setBooted(true);
      } catch (error) {
        message.error(describeError(error));
      } finally {
        creatingConversationRef.current = false;
      }
    };
    confirmDiscard(() =>
      sidebarDrawer.runAfterClose(sidebarOpen, setSidebarOpen, () => {
        void createAndSwitch();
      }),
    );
  }, [
    activeId,
    backend,
    closeNavigationPanels,
    confirmDiscard,
    message,
    session.detail,
    setBooted,
    setPendingFocus,
    setSidebarOpen,
    setView,
    sidebarDrawer,
    sidebarOpen,
    switchActiveConversation,
  ]);

  const handleSearchHit = useCallback(
    (hit: SearchHit) => {
      const apply = () => {
        setPendingFocus({
          sessionId: hit.sessionId,
          messageId: hit.messageId,
          snippet: hit.snippet,
          tries: 0,
          snapshotTried: false,
        });
        setView('chat');
        const switching = activeId !== hit.sessionId;
        closeNavigationPanels({ lists: switching, closeSettings: switching });
        if (switching) {
          switchActiveConversation(hit.sessionId, backend.peekConversation(hit.sessionId));
        }
      };
      confirmDiscard(() =>
        sidebarDrawer.runAfterClose(sidebarOpen, setSidebarOpen, apply),
      );
    },
    [
      activeId,
      backend,
      closeNavigationPanels,
      confirmDiscard,
      setPendingFocus,
      setSidebarOpen,
      setView,
      sidebarDrawer,
      sidebarOpen,
      switchActiveConversation,
    ],
  );

  const confirmDelete = useCallback(
    (conversation: ConversationMeta) => {
      modal.confirm({
        title: '删除会话',
        content: `确定删除「${conversation.title || '新会话'}」吗？消息历史、附件与排队消息会一并清除。`,
        okText: '删除',
        cancelText: '取消',
        okButtonProps: { danger: true },
        centered: true,
        onOk: async () => {
          const next = conversations.find((item) => item.id !== conversation.id);
          try {
            await backend.deleteConversation(conversation.id);
            removeDraft(conversation.id);
            clearConversationAttachments(conversation.id);
            if (activeId === conversation.id) {
              closeNavigationPanels({ lists: true });
              setPendingFocus(null);
              switchActiveConversation(
                next?.id ?? null,
                next ? backend.peekConversation(next.id) : null,
              );
            }
            message.success('会话已删除');
          } catch (error) {
            message.error(describeError(error));
          }
        },
      });
    },
    [
      activeId,
      backend,
      clearConversationAttachments,
      closeNavigationPanels,
      conversations,
      message,
      modal,
      setPendingFocus,
      switchActiveConversation,
    ],
  );

  const handleMenu = useCallback(
    (action: 'rename' | 'delete', conversation: ConversationMeta) => {
      setSidebarOpen(false);
      if (action === 'rename') {
        setRenameTarget(conversation);
        setRenameValue(conversation.title || '新会话');
      } else {
        confirmDelete(conversation);
      }
    },
    [confirmDelete, setRenameTarget, setRenameValue, setSidebarOpen],
  );

  const [renaming, setRenaming] = useState(false);
  const renameSubmittingRef = useRef(false);
  const submitRename = useCallback(async () => {
    if (!renameTarget || renameSubmittingRef.current) return;
    const title = renameValue.trim();
    if (!title) {
      message.warning('标题不能为空');
      return;
    }
    renameSubmittingRef.current = true;
    setRenaming(true);
    try {
      await backend.renameConversation(renameTarget.id, title);
      setRenameTarget(null);
    } catch (error) {
      message.error(describeError(error));
    } finally {
      renameSubmittingRef.current = false;
      setRenaming(false);
    }
  }, [backend, message, renameTarget, renameValue, setRenameTarget]);

  const openNotificationTarget = useCallback(
    async (item: NotificationInfo) => {
      const proceed = await notifications.prepareOpenTarget(item);
      if (!proceed) return;
      if (item.kind.startsWith('cron_') && item.sourceRunId) {
        const runId = item.sourceRunId;
        closeNavigationPanels();
        setView('cron');
        setPendingCronRunId(runId);
        return;
      }
      if (item.sourceSessionId) {
        const sessionId = item.sourceSessionId;
        const switching = activeIdRef.current !== sessionId;
        closeNavigationPanels({ lists: switching });
        setView('chat');
        if (switching) {
          setPendingFocus(null);
          switchActiveConversation(sessionId, backend.peekConversation(sessionId));
        }
      }
    },
    [
      activeIdRef,
      backend,
      closeNavigationPanels,
      notifications,
      setPendingCronRunId,
      setPendingFocus,
      setView,
      switchActiveConversation,
    ],
  );

  const handleNotificationOpen = useCallback(
    (item: NotificationInfo) => {
      const openIt = () => {
        notificationsDrawer.runAfterClose(notifications.open, notifications.setOpen, () => {
          void openNotificationTarget(item);
        });
      };
      const navigates =
        Boolean(item.sourceSessionId) ||
        (item.kind.startsWith('cron_') && Boolean(item.sourceRunId));
      if (navigates) confirmDiscard(openIt);
      else openIt();
    },
    [confirmDiscard, notifications, notificationsDrawer, openNotificationTarget],
  );

  const openNotificationRef = useRef<(item: NotificationInfo) => void>(() => undefined);
  useEffect(() => {
    openNotificationRef.current = handleNotificationOpen;
  }, [handleNotificationOpen]);

  const handleSelectView = useCallback(
    (nextView: AppView) => {
      const run = () =>
        sidebarDrawer.runAfterClose(sidebarOpen, setSidebarOpen, () => {
          if (nextView !== view) setView(nextView);
          setSidebarOpen(false);
          subagents.setOpen(false);
          processes.setOpen(false);
          if (nextView !== 'chat') {
            setSettingsOpen(false);
            subagents.clearSelection();
            processes.setSelectedId(null);
          }
        });
      if (nextView === view) {
        run();
        return;
      }
      confirmDiscard(run);
    },
    [
      confirmDiscard,
      processes,
      setSettingsOpen,
      setSidebarOpen,
      setView,
      sidebarDrawer,
      sidebarOpen,
      subagents,
      view,
    ],
  );

  const handleOpenSubagents = useCallback(() => {
    subagents.setOpen(true);
    void subagents.refresh();
  }, [subagents]);

  const handleOpenProcesses = useCallback(() => {
    processes.openDrawer();
  }, [processes]);

  const handleOpenSessionSettings = useCallback(() => {
    // The live subscription already keeps detail, usage and settings current;
    // re-subscribing here would replace loaded history with the latest page.
    setSettingsOpen(true);
  }, [setSettingsOpen]);

  const handleSelectProcessFromStrip = useCallback(
    (process: BackgroundProcessInfo) => {
      processes.selectFromStrip(process);
    },
    [processes],
  );

  const handleSelectSubagent = useCallback(
    (subagent: SubagentInfo) => {
      confirmDiscard(() => {
        subagentsDrawer.runAfterClose(subagents.open, subagents.setOpen, () => {
          setView('chat');
          subagents.selectAndReload(subagent.subagentId);
          subagents.setOpen(false);
          setSidebarOpen(false);
        });
      });
    },
    [confirmDiscard, setSidebarOpen, setView, subagents, subagentsDrawer],
  );

  const handleBackToParent = useCallback(() => {
    subagents.backToParent();
  }, [subagents]);

  const handleHeaderBack = useCallback(() => {
    if (view === 'settings') handleSelectView('chat');
    else handleBackToParent();
  }, [handleBackToParent, handleSelectView, view]);

  const resetActiveConversationAfterRemoval = useCallback(
    (nextId: string | null) => {
      // A remote deletion must not close the mobile sidebar drawer; keep the
      // list visible so the user can pick another conversation.
      closeNavigationPanels({ lists: true, bump: true, closeSidebar: false });
      setPendingFocus(null);
      switchActiveConversation(
        nextId,
        nextId ? backend.peekConversation(nextId) : null,
      );
    },
    [
      backend,
      closeNavigationPanels,
      setPendingFocus,
      switchActiveConversation,
    ],
  );

  return {
    confirmDiscard,
    selectConversation,
    handleNewConversation,
    handleSearchHit,
    confirmDelete,
    handleMenu,
    submitRename,
    renaming,
    handleNotificationOpen,
    openNotificationRef,
    handleSelectView,
    handleOpenSubagents,
    handleOpenProcesses,
    handleOpenSessionSettings,
    handleSelectProcessFromStrip,
    handleSelectSubagent,
    handleBackToParent,
    handleHeaderBack,
    resetActiveConversationAfterRemoval,
  };
}

export type NavigationController = ReturnType<typeof useNavigation>;
