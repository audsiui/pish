import {
  Suspense,
  lazy,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import {
  App as AntdApp,
  Drawer,
  Input,
  Layout,
  Modal,
} from 'antd';
import { XProvider } from '@ant-design/x';
import type { BubbleListProps } from '@ant-design/x';
import zhCN from 'antd/locale/zh_CN';
import zhCNX from '@ant-design/x/locale/zh_CN';
import { AuthGate } from './AuthGate';
import { BrandMark } from './BrandMark';
import { ChatComposerDock } from './ChatComposerDock';
import { ChatContent } from './ChatContent';
import { ChatDropOverlay } from './ChatDropOverlay';
import { ChatHeader } from './ChatHeader';
import { focusComposerInput } from './utils/dom';
import { ConversationSidebar } from './ConversationSidebar';
import { ErrorBoundary } from './ErrorBoundary';
import { NotificationsDrawer } from './NotificationsDrawer';
import { ProcessesDrawer } from './ProcessesDrawer';
import { SettingsDrawer } from './SettingsDrawer';
import { SubagentsDrawer } from './SubagentsDrawer';
import { useBackendConnection } from './hooks/useBackendConnection';
import { useChatSession } from './hooks/useChatSession';
import { useComposerAttachments } from './hooks/useComposerAttachments';
import { useComposerDrop } from './hooks/useComposerDrop';
import { useConversationActions } from './hooks/useConversationActions';
import { useConversationPolling } from './hooks/useConversationPolling';
import { useConversationSync } from './hooks/useConversationSync';
import { useDrawerAction } from './hooks/useDrawerAction';
import { useModels } from './hooks/useModels';
import { useNavigation } from './hooks/useNavigation';
import { useNotifications } from './hooks/useNotifications';
import { useProcesses } from './hooks/useProcesses';
import { useSessionReset } from './hooks/useSessionReset';
import { useSubagents } from './hooks/useSubagents';
import { GatewayBackend } from './gatewayBackend';
import { hasUnsavedChanges } from './unsavedGuard';
import {
  applyTheme,
  buildThemeConfig,
  readThemeMode,
  resolveDark,
  saveThemeMode,
  systemPrefersDark,
  type ThemeMode,
} from './theme';
import type { AttachmentInfo } from './types';

const backend = new GatewayBackend();
const AttachmentPreviewModal = lazy(() =>
  import('./AttachmentPreviewModal').then((module) => ({
    default: module.AttachmentPreviewModal,
  })),
);

export default function App() {
  const [themeMode, setThemeMode] = useState<ThemeMode>(readThemeMode);
  const [systemDark, setSystemDark] = useState(systemPrefersDark);
  const dark = resolveDark(themeMode, systemDark);

  useEffect(() => {
    const media = window.matchMedia?.('(prefers-color-scheme: dark)');
    if (!media) return;
    const onChange = (event: MediaQueryListEvent) => setSystemDark(event.matches);
    media.addEventListener('change', onChange);
    return () => media.removeEventListener('change', onChange);
  }, []);

  useLayoutEffect(() => {
    applyTheme(dark);
  }, [dark]);

  useEffect(() => {
    saveThemeMode(themeMode);
  }, [themeMode]);

  const themeConfig = useMemo(() => buildThemeConfig(dark), [dark]);

  const changeThemeMode = (next: ThemeMode) => {
    applyTheme(resolveDark(next, systemDark));
    setThemeMode(next);
  };

  return (
    <XProvider locale={{ ...zhCN, ...zhCNX }} theme={themeConfig}>
      <AntdApp>
        <ErrorBoundary scope="app" title="页面遇到异常">
          <PishApp
            dark={dark}
            themeMode={themeMode}
            onThemeModeChange={changeThemeMode}
          />
        </ErrorBoundary>
      </AntdApp>
    </XProvider>
  );
}

function PishApp({
  dark,
  themeMode,
  onThemeModeChange,
}: {
  dark: boolean;
  themeMode: ThemeMode;
  onThemeModeChange: (mode: ThemeMode) => void;
}) {
  const { message, modal, notification: toast } = AntdApp.useApp();
  const touchInput = useMemo(
    () =>
      typeof window !== 'undefined' &&
      window.matchMedia('(hover: none), (pointer: coarse)').matches,
    [],
  );

  const session = useChatSession();
  const {
    activeId,
    detail,
    view,
    settingsSection,
    setSettingsSection,
    detailError,
    sidebarOpen,
    setSidebarOpen,
    settingsOpen,
    setSettingsOpen,
    renameTarget,
    setRenameTarget,
    renameValue,
    setRenameValue,
  } = session;

  const modelsCatalog = useModels(backend, { autoLoad: false });
  const { refresh: refreshModels } = modelsCatalog;
  const attachments = useComposerAttachments({ backend, activeId, message });
  const actions = useConversationActions({
    backend,
    message,
    modal,
    session,
    attachments,
    setModels: modelsCatalog.setModels,
  });
  const notifications = useNotifications(backend, message);
  const subagents = useSubagents({
    backend,
    activeIdRef: session.activeIdRef,
    onError: message.error,
  });
  const processes = useProcesses({ backend, activeIdRef: session.activeIdRef });
  const sidebarDrawer = useDrawerAction();
  const notificationsDrawer = useDrawerAction();
  const subagentsDrawer = useDrawerAction();
  const [pendingCronRunId, setPendingCronRunId] = useState<string | null>(null);
  const [stagedPreview, setStagedPreview] = useState<AttachmentInfo | null>(null);
  const dropResetRef = useRef<() => void>(() => undefined);

  const { clearConversationAttachments: clearConversationFiles } = attachments;
  const { clearConversationSubmission } = actions;
  const clearConversationAttachments = useCallback(
    (conversationId: string) => {
      clearConversationFiles(conversationId);
      clearConversationSubmission(conversationId);
    },
    [clearConversationFiles, clearConversationSubmission],
  );

  const resetSessionState = useSessionReset({
    resetConversation: session.resetConversation,
    resetSubagents: subagents.reset,
    resetProcesses: processes.reset,
    resetNotifications: notifications.reset,
    resetAttachments: attachments.resetAttachments,
    resetSubmissionState: actions.resetSubmissionState,
    resetTransientUi: () => {
      setStagedPreview(null);
      setPendingCronRunId(null);
      dropResetRef.current();
    },
  });

  const connection = useBackendConnection({
    backend,
    resetSessionState,
    draftConversationIds: session.draftConversationIds,
  });

  const navigation = useNavigation({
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
  });

  useConversationSync({
    backend,
    authState: connection.authState,
    message,
    toast,
    session,
    notifications,
    navigation,
    clearConversationAttachments,
  });

  const detailRunning = Boolean(detail?.running);
  const selectedSubagentId = subagents.selectedId;
  useConversationPolling({
    backend,
    authState: connection.authState,
    view,
    activeId,
    detailRunning,
    selectedSubagentId,
    subagentReloadToken: subagents.reloadToken,
    setSubagents: subagents.setSubagents,
    setSubagentsLoading: subagents.setSubagentsLoading,
    setSubagentsError: subagents.setSubagentsError,
    setProcesses: processes.setProcesses,
    setProcessesError: processes.setProcessesError,
    setSubagentDetail: subagents.setSubagentDetail,
    setSubagentError: subagents.setSubagentError,
    setSubagentLoading: subagents.setSubagentLoading,
  });

  useEffect(() => {
    if (connection.authState === 'ready') void refreshModels(false);
  }, [connection.authState, refreshModels]);

  const canAcceptFiles =
    connection.authState === 'ready' &&
    view === 'chat' &&
    detail !== null &&
    selectedSubagentId === null &&
    !detail.pendingClarify;
  const drop = useComposerDrop({
    authReady: connection.authState === 'ready',
    canAcceptFiles,
    onFiles: attachments.handleFiles,
  });
  useLayoutEffect(() => {
    dropResetRef.current = drop.reset;
  }, [drop.reset]);

  useEffect(() => {
    const handleComposerShortcut = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && !event.altKey && event.key === '/') {
        if (focusComposerInput()) event.preventDefault();
      }
    };
    window.addEventListener('keydown', handleComposerShortcut);
    return () => window.removeEventListener('keydown', handleComposerShortcut);
  }, []);

  useEffect(() => {
    const handleBeforeUnload = (event: BeforeUnloadEvent) => {
      if (!hasUnsavedChanges()) return;
      event.preventDefault();
      event.returnValue = '';
    };
    window.addEventListener('beforeunload', handleBeforeUnload);
    return () => window.removeEventListener('beforeunload', handleBeforeUnload);
  }, []);

  const pendingClarify = detail?.pendingClarify ?? null;
  const pendingClarifyId = pendingClarify?.clarifyId ?? null;

  const scrollToClarify = useCallback((clarifyId: string) => {
    if (!clarifyId) return;
    const element = document.querySelector<HTMLElement>(
      `[data-clarify-id="${CSS.escape(clarifyId)}"]`,
    );
    element?.scrollIntoView({ block: 'center', behavior: 'smooth' });
  }, []);

  useEffect(() => {
    if (!pendingClarifyId || connection.authState !== 'ready' || view !== 'chat') return;
    const frame = window.requestAnimationFrame(() => {
      scrollToClarify(pendingClarifyId);
    });
    return () => window.cancelAnimationFrame(frame);
  }, [pendingClarifyId, connection.authState, view, scrollToClarify]);

  const bubbleRole = useMemo<NonNullable<BubbleListProps['role']>>(
    () => ({
      ai: {
        placement: 'start',
        variant: 'borderless',
        shape: 'default',
        avatar: <BrandMark size={28} />,
        classNames: { root: 'pish-bubble-ai', content: 'pish-ai-content' },
      },
      user: {
        placement: 'end',
        variant: 'filled',
        shape: 'corner',
        classNames: { root: 'pish-bubble-user', content: 'pish-user-content' },
      },
      system: {
        placement: 'start',
        variant: 'borderless',
        shape: 'default',
        classNames: {
          root: 'pish-bubble-system',
          content: 'pish-bubble-system-content',
        },
      },
      history: {
        placement: 'start',
        variant: 'borderless',
        shape: 'default',
        rootClassName: 'pish-bubble-history',
      },
    }),
    [],
  );

  if (connection.authState !== 'ready') {
    return (
      <AuthGate
        authState={connection.authState}
        onLogin={connection.handleLogin}
        onRetryConnect={connection.retryConnect}
      />
    );
  }

  const canMutateMessages =
    view === 'chat' &&
    detail !== null &&
    !detail.running &&
    !detail.paused &&
    !detail.pendingClarify &&
    detail.queue.length === 0 &&
    (detail.steers?.length ?? 0) === 0;

  const viewingSubagent = view === 'chat' && selectedSubagentId !== null;
  const viewPaneKey =
    view === 'chat'
      ? viewingSubagent
        ? `subagent:${selectedSubagentId ?? 'pending'}`
        : 'chat'
      : view;
  const activeSubagent =
    (subagents.detail && subagents.detail.subagent.subagentId === selectedSubagentId
      ? subagents.detail.subagent
      : null) ??
    subagents.subagents.find((item) => item.subagentId === selectedSubagentId) ??
    null;
  const activeConversationMeta =
    session.conversations.find((item) => item.id === activeId) ?? null;
  const activeDetailError =
    activeId && detailError?.conversationId === activeId ? detailError.message : null;
  const headerBackLabel =
    view === 'settings' ? '返回会话' : viewingSubagent ? '返回父会话' : null;
  const runningSubagentCount = subagents.subagents.filter(
    (item) => item.status === 'running' || item.status === 'stopping' || Boolean(item.live),
  ).length;
  const subagentBadgeCount =
    runningSubagentCount > 0 ? runningSubagentCount : subagents.subagents.length;
  const runningProcessCount = processes.processes.filter(
    (item) => item.status === 'running',
  ).length;

  const sidebarProps = {
    conversations: session.conversations,
    activeId,
    view,
    onSelectView: navigation.handleSelectView,
    onSelect: navigation.selectConversation,
    onNew: () => navigation.handleNewConversation(),
    onMenu: navigation.handleMenu,
    themeMode,
    onThemeModeChange,
    onLogout: connection.handleLogout,
    onSearch: (query: string) => backend.search(query),
    onSelectSearchHit: navigation.handleSearchHit,
    draftConversationIds: session.draftConversationIds,
    loading: session.conversationsLoading,
    error: session.conversationsError,
    onRetry: () => void actions.retryConversations(),
    hasMore: session.conversationsHasMore,
    loadingMore: session.loadingMoreConversations,
    onLoadMore: actions.loadMoreConversations,
  };

  return (
    <Layout className="pish-app" hasSider>
      <a
        className="skip-link"
        href="#pish-composer-input"
        onClick={(event) => {
          if (focusComposerInput()) event.preventDefault();
        }}
      >
        跳到输入框
      </a>
      <Layout.Sider
        className="desktop-sidebar"
        width={304}
        theme={dark ? 'dark' : 'light'}
        style={{ background: 'var(--sidebar-bg)' }}
      >
        <ConversationSidebar {...sidebarProps} />
      </Layout.Sider>

      <Drawer
        placement="left"
        open={sidebarOpen}
        onClose={() => setSidebarOpen(false)}
        afterOpenChange={(open) => {
          if (!open) sidebarDrawer.flush();
        }}
        destroyOnHidden
        closable={false}
        size="min(86vw, 320px)"
        rootClassName="mobile-sidebar-drawer"
        aria-label="会话列表"
        styles={{
          body: { padding: 0, display: 'flex' },
          header: { display: 'none' },
        }}
      >
        <ConversationSidebar {...sidebarProps} onClose={() => setSidebarOpen(false)} />
      </Drawer>

      <Layout className="pish-main" {...drop.handlers}>
        <Layout.Header className="chat-header">
          <ChatHeader
            view={view}
            viewingSubagent={viewingSubagent}
            activeSubagent={activeSubagent}
            detail={detail}
            activeId={activeId}
            activeDetailError={activeDetailError}
            activeConversationMeta={activeConversationMeta}
            connectionNotice={connection.connectionNotice}
            headerBackLabel={headerBackLabel}
            runningSubagentCount={runningSubagentCount}
            subagentBadgeCount={subagentBadgeCount}
            subagents={subagents.subagents}
            runningProcessCount={runningProcessCount}
            processes={processes.processes}
            unreadCount={notifications.unreadCount}
            onOpenSidebar={() => setSidebarOpen(true)}
            onHeaderBack={navigation.handleHeaderBack}
            onStop={() => void actions.handleStop()}
            onOpenSubagents={navigation.handleOpenSubagents}
            onOpenProcesses={navigation.handleOpenProcesses}
            onOpenNotifications={() => {
              notifications.setOpen(true);
              void notifications.refresh();
            }}
            onOpenSettings={navigation.handleOpenSettings}
          />
        </Layout.Header>

        <Layout.Content className="pish-content">
          <ChatContent
            view={view}
            viewPaneKey={viewPaneKey}
            backend={backend}
            settingsSection={settingsSection}
            onSettingsSectionChange={setSettingsSection}
            pendingCronRunId={pendingCronRunId}
            onCronRunConsumed={() => setPendingCronRunId(null)}
            onRefreshNotifications={() => void notifications.refresh()}
            onOpenChatView={() => navigation.handleSelectView('chat')}
            onCronError={(msg) => message.error(msg)}
            viewingSubagent={viewingSubagent}
            activeId={activeId}
            selectedSubagentId={selectedSubagentId}
            subagentDetail={subagents.detail}
            subagentLoading={subagents.detailLoading}
            subagentError={subagents.detailError}
            subagentHistoryLoading={subagents.historyLoading}
            onSubagentBack={navigation.handleBackToParent}
            onOpenSubagents={navigation.handleOpenSubagents}
            onSubagentRetry={subagents.retry}
            onLoadOlderSubagent={() => void subagents.loadOlder()}
            booted={session.booted}
            activeDetailError={activeDetailError}
            detail={detail}
            onRetryDetail={() => {
              session.setDetailError(null);
              session.setDetailRetryToken((value) => value + 1);
            }}
            onNewConversation={() => navigation.handleNewConversation()}
            onSendPrompt={(prompt) => void actions.sendText(prompt, true)}
            bubbleRole={bubbleRole}
            onClarifyAnswer={actions.handleClarifyAnswer}
            canMutateMessages={canMutateMessages}
            onRewind={actions.handleRewindMessage}
            onRetry={actions.handleRetryMessage}
            hasMore={detail?.hasMore ?? false}
            loadingHistory={session.loadingHistory}
            onLoadOlder={actions.onLoadOlder}
            pendingClarify={pendingClarify}
            onScrollToClarify={scrollToClarify}
          />
        </Layout.Content>

        {view === 'chat' && detail && !viewingSubagent && (
          <ChatComposerDock
            detail={detail}
            activeId={activeId}
            subagents={subagents.subagents}
            processes={processes.processes}
            activeStagedAttachments={attachments.activeStagedAttachments}
            activeUploadTasks={attachments.activeUploadTasks}
            activeUploading={attachments.activeUploading}
            steerDefault={session.steerDefault}
            runningSubagentCount={runningSubagentCount}
            runningProcessCount={runningProcessCount}
            touchInput={touchInput}
            composerPrefill={session.composerPrefill}
            retryingPaused={session.retryingPaused}
            discarding={session.discarding}
            onOpenSubagents={navigation.handleOpenSubagents}
            onSelectSubagent={navigation.handleSelectSubagent}
            onOpenProcesses={navigation.handleOpenProcesses}
            onSelectProcess={navigation.handleSelectProcessFromStrip}
            onRecoveryRetry={() => void actions.handleRecoveryRetry()}
            onStartDiscardUnknown={actions.confirmDiscardUnknown}
            onRemoveSteer={(itemId) => void actions.handleRemoveSteer(itemId)}
            onClearQueue={() => void actions.handleClearQueue()}
            onRemoveQueueItem={(itemId) => void actions.handleRemoveQueueItem(itemId)}
            onReplaceStagedAttachments={attachments.replaceStagedAttachments}
            onCancelUploadTask={attachments.cancelUploadTask}
            onRetryUploadTask={attachments.retryUploadTask}
            onPreviewStaged={setStagedPreview}
            onSteerDefaultChange={session.setSteerDefault}
            onPrefillConsumed={actions.clearComposerPrefill}
            onSend={actions.sendText}
            onFiles={attachments.handleFiles}
            onOpenSettings={navigation.handleOpenSettings}
          />
        )}

        <SettingsDrawer
          open={settingsOpen}
          onClose={() => setSettingsOpen(false)}
          detail={detail}
          models={modelsCatalog.models}
          modelsLoading={modelsCatalog.loading}
          modelsError={modelsCatalog.error}
          onRefreshModels={modelsCatalog.refresh}
          onModelChange={actions.handleModelChange}
          onReasoningChange={actions.handleReasoningChange}
          onCompact={actions.handleCompact}
          onDelete={() => {
            if (detail) {
              setSettingsOpen(false);
              navigation.confirmDelete(detail.meta);
            }
          }}
        />
        {stagedPreview && (
          <Suspense fallback={null}>
            <ErrorBoundary
              compact
              scope="attachment-preview"
              title="附件预览渲染失败"
              resetKey={`${stagedPreview.id}:${stagedPreview.url}`}
            >
              <AttachmentPreviewModal
                attachment={stagedPreview}
                gallery={attachments.activeStagedAttachments}
                onGalleryChange={setStagedPreview}
                onClose={() => setStagedPreview(null)}
              />
            </ErrorBoundary>
          </Suspense>
        )}
        {drop.draggingFiles && canAcceptFiles && <ChatDropOverlay key="chat-drop-overlay" />}
      </Layout>

      <NotificationsDrawer
        open={notifications.open}
        onClose={() => notifications.setOpen(false)}
        afterOpenChange={(open) => {
          if (!open) notificationsDrawer.flush();
        }}
        notifications={notifications.overlay.notifications}
        unreadCount={notifications.overlay.unreadCount}
        loading={notifications.loading}
        error={notifications.error}
        hasMore={notifications.hasMore}
        loadingMore={notifications.loadingMore}
        onRefresh={notifications.refresh}
        onLoadMore={notifications.loadMore}
        onMarkRead={notifications.markRead}
        onMarkAll={notifications.markAllRead}
        onOpenNotification={navigation.handleNotificationOpen}
      />

      <SubagentsDrawer
        open={subagents.open}
        onClose={() => subagents.setOpen(false)}
        afterOpenChange={(open) => {
          if (!open) subagentsDrawer.flush();
        }}
        subagents={subagents.subagents}
        runningCount={runningSubagentCount}
        loading={subagents.loading}
        error={subagents.error}
        activeSubagentId={selectedSubagentId}
        onSelect={navigation.handleSelectSubagent}
        onRefresh={subagents.refresh}
      />

      <ProcessesDrawer
        open={processes.open}
        onClose={() => processes.setOpen(false)}
        conversationId={activeId}
        processes={processes.processes}
        runningCount={runningProcessCount}
        loading={processes.loading}
        error={processes.error}
        selectedId={processes.selectedId}
        onSelect={processes.setSelectedId}
        onRefresh={processes.refresh}
        backend={backend}
      />

      <Modal
        open={renameTarget !== null}
        title="重命名会话"
        okText="保存"
        cancelText="取消"
        centered
        destroyOnHidden
        onOk={() => void navigation.submitRename()}
        onCancel={() => setRenameTarget(null)}
      >
        <Input
          value={renameValue}
          aria-label="会话标题"
          onChange={(event) => setRenameValue(event.target.value)}
          maxLength={60}
          placeholder="输入会话标题"
          onPressEnter={() => void navigation.submitRename()}
          autoFocus
        />
      </Modal>
    </Layout>
  );
}
