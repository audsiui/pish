import { useEffect, useLayoutEffect, useRef, type ReactNode } from 'react';
import { Button } from 'antd';
import type { GatewayBackend } from '../gatewayBackend';
import { PAGE_SIZE, REVEAL_MESSAGE_EVENT } from '../constants';
import { removeDraft } from '../draftStore';
import {
  appendCoalescedConversationEvent,
  applyConversationEvent,
} from '../conversationState';
import { findFocusMessage, hasTemporaryMessages } from '../conversationCache';
import { describeError as errorText, isNotFoundError } from '../utils/errors';
import { mergeOlderMessages } from '../utils/messages';
import { scrollBehavior } from '../motionUi';
import type { AppAuthState, ConversationEvent } from '../types';
import type { ChatSessionController } from './useChatSession';
import type { NavigationController } from './useNavigation';
import type { NotificationsController } from './useNotifications';

interface MessageApi {
  warning: (content: string) => void;
  error: (content: string) => void;
  info: (content: string) => void;
}

interface ToastApi {
  open: (config: {
    key: string;
    message: string;
    description: ReactNode;
    placement: 'topRight';
  }) => void;
}

interface UseConversationSyncOptions {
  backend: GatewayBackend;
  authState: AppAuthState;
  message: MessageApi;
  toast: ToastApi;
  session: ChatSessionController;
  notifications: NotificationsController;
  navigation: NavigationController;
  clearConversationAttachments: (conversationId: string) => void;
}

export function useConversationSync({
  backend,
  authState,
  message,
  toast,
  session,
  notifications,
  navigation,
  clearConversationAttachments,
}: UseConversationSyncOptions) {
  // Latest-callback bundle so the global subscription stays attached across render changes.
  const latestRef = useRef({
    message,
    toast,
    session,
    notifications,
    navigation,
    clearConversationAttachments,
  });
  useLayoutEffect(() => {
    latestRef.current = {
      message,
      toast,
      session,
      notifications,
      navigation,
      clearConversationAttachments,
    };
  });

  const focusLoadingRef = useRef(false);
  const focusScrollTimerRef = useRef<number | null>(null);
  const focusFlashTimerRef = useRef<number | null>(null);
  const focusFlashElementRef = useRef<HTMLElement | null>(null);

  useEffect(
    () => () => {
      if (focusScrollTimerRef.current !== null) {
        window.clearTimeout(focusScrollTimerRef.current);
      }
      if (focusFlashTimerRef.current !== null) {
        window.clearTimeout(focusFlashTimerRef.current);
      }
      focusFlashElementRef.current?.classList.remove('search-hit-flash');
    },
    [],
  );

  useEffect(() => {
    if (authState !== 'ready') return;
    let disposed = false;

    const refreshGlobalLists = () => {
      const current = latestRef.current.session;
      current.setConversationsLoading(true);
      void backend
        .listConversations({ limit: PAGE_SIZE.conversations, offset: 0 })
        .then((result) => {
          if (disposed) return;
          current.setConversations(result.conversations);
          current.conversationsRef.current = result.conversations;
          current.setConversationsHasMore(result.hasMore);
          current.setConversationsError(null);
        })
        .catch((error: unknown) => {
          if (!disposed) current.setConversationsError(errorText(error));
        })
        .finally(() => {
          if (!disposed) current.setConversationsLoading(false);
        });
      const currentNotifications = latestRef.current.notifications;
      void currentNotifications.refresh();
    };

    const unsubscribe = backend.subscribeGlobal((event) => {
      if (disposed) return;
      const current = latestRef.current.session;
      const currentNotifications = latestRef.current.notifications;
      const currentNavigation = latestRef.current.navigation;
      if (event.type === 'conversation_upsert') {
        const others = current.conversationsRef.current.filter(
          (item) => item.id !== event.meta.id,
        );
        const next = [...others, event.meta].sort((a, b) =>
          b.updatedAt.localeCompare(a.updatedAt),
        );
        current.conversationsRef.current = next;
        current.setConversations(next);
        current.setDetail((prev) =>
          prev && prev.meta.id === event.meta.id
            ? { ...prev, meta: event.meta, running: event.meta.running }
            : prev,
        );
        return;
      }
      if (event.type === 'conversation_removed') {
        latestRef.current.clearConversationAttachments(event.id);
        removeDraft(event.id);
        const remaining = current.conversationsRef.current.filter(
          (item) => item.id !== event.id,
        );
        current.conversationsRef.current = remaining;
        current.setConversations(remaining);
        if (current.activeIdRef.current === event.id) {
          const next = remaining[0] ?? null;
          currentNavigation.resetActiveConversationAfterRemoval(next?.id ?? null);
        } else {
          current.setDetail((prev) => (prev && prev.meta.id === event.id ? null : prev));
        }
        return;
      }
      if (event.type === 'resync_required') {
        latestRef.current.message.warning('实时事件同步落后，正在重新同步会话');
        refreshGlobalLists();
        return;
      }
      if (event.type === 'reconnected') {
        refreshGlobalLists();
        return;
      }
      if (event.type === 'notification_created') {
        const item = event.notification;
        currentNotifications.receiveNotification(item, event.unreadCount);
        if (
          typeof Notification !== 'undefined' &&
          Notification.permission === 'granted' &&
          document.visibilityState !== 'visible'
        ) {
          try {
            new Notification(item.title || '计划任务通知', { body: item.body });
          } catch {
            // Some platforms reject constructor options; the in-page toast still shows.
          }
        }
        const preview =
          item.body.length > 180 ? `${item.body.slice(0, 180)}…` : item.body;
        latestRef.current.toast.open({
          key: item.id,
          message: item.title || '计划任务通知',
          description: (
            <div className="notification-toast">
              <div className="notification-toast-body">{preview}</div>
              {item.sourceRunId && (
                <Button
                  size="small"
                  type="primary"
                  onClick={() =>
                    void latestRef.current.navigation.openNotificationRef.current(item)
                  }
                >
                  查看运行
                </Button>
              )}
            </div>
          ),
          placement: 'topRight',
        });
      }
    });

    void backend
      .listNotifications({ limit: PAGE_SIZE.notifications, offset: 0 })
      .then((result) => {
        if (disposed) return;
        latestRef.current.notifications.applySnapshot(result);
      })
      .catch((error: unknown) => {
        if (!disposed) {
          latestRef.current.notifications.setError(errorText(error));
          latestRef.current.notifications.setLoading(false);
        }
      });

    void backend
      .listConversations({ limit: PAGE_SIZE.conversations, offset: 0 })
      .then((result) => {
        if (disposed) return;
        const current = latestRef.current.session;
        current.setConversations(result.conversations);
        current.conversationsRef.current = result.conversations;
        current.setConversationsHasMore(result.hasMore);
        current.setConversationsError(null);
        current.setActiveId((active) => active ?? result.conversations[0]?.id ?? null);
      })
      .catch((error: unknown) => {
        if (!disposed) latestRef.current.session.setConversationsError(errorText(error));
      })
      .finally(() => {
        if (!disposed) {
          latestRef.current.session.setConversationsLoading(false);
          latestRef.current.session.setBooted(true);
        }
      });

    return () => {
      disposed = true;
      unsubscribe();
    };
  }, [authState, backend]);

  useEffect(() => {
    if (authState !== 'ready' || !session.activeId) return;
    const conversationId = session.activeId;
    let disposed = false;
    let unsubscribe: () => void = () => undefined;
    let pendingEvents: ConversationEvent[] = [];
    let cancelFlush: (() => void) | null = null;
    const flushEvents = () => {
      cancelFlush = null;
      if (disposed || pendingEvents.length === 0) return;
      const batch = pendingEvents;
      pendingEvents = [];
      session.setDetail((prev) => {
        if (!prev || prev.meta.id !== conversationId) return prev;
        return batch.reduce(applyConversationEvent, prev);
      });
    };
    const scheduleFlush = () => {
      if (cancelFlush !== null) return;
      if (typeof window.requestAnimationFrame === 'function') {
        const frame = window.requestAnimationFrame(flushEvents);
        cancelFlush = () => window.cancelAnimationFrame(frame);
      } else {
        const timer = window.setTimeout(flushEvents, 16);
        cancelFlush = () => window.clearTimeout(timer);
      }
    };
    void (async () => {
      try {
        const cached = backend.peekConversation(conversationId);
        if (cached) {
          session.setDetail((prev) =>
            prev && prev.meta.id === conversationId ? prev : cached,
          );
          session.setDetailError(null);
        }
        const loaded = await backend.getConversation(conversationId);
        if (disposed) {
          backend.releaseConversation(conversationId);
          return;
        }
        session.setDetail(loaded);
        session.setDetailError(null);
        unsubscribe = backend.subscribe(conversationId, (event) => {
          if (disposed) return;
          // Collapse token bursts into at most one state update per frame so
          // streaming Markdown is not re-parsed for every single delta.
          appendCoalescedConversationEvent(pendingEvents, event);
          scheduleFlush();
        });
        session.setSyncedDetailId(conversationId);
      } catch (error) {
        if (!disposed) {
          session.setDetail(null);
          session.setSyncedDetailId(null);
          session.setDetailError({
            conversationId,
            message: isNotFoundError(error)
              ? '该会话不存在或已被删除，请从会话列表选择其他会话或新建会话。'
              : errorText(error),
          });
        }
      }
    })();
    return () => {
      disposed = true;
      cancelFlush?.();
      cancelFlush = null;
      pendingEvents = [];
      unsubscribe();
    };
    // Session setters are stable state dispatchers; the active id drives re-subscription.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [authState, session.activeId, session.detailRetryToken, backend]);

  useEffect(() => {
    if (
      authState !== 'ready' ||
      !session.pendingFocus ||
      !session.detail ||
      session.detail.meta.id !== session.pendingFocus.sessionId ||
      session.syncedDetailId !== session.pendingFocus.sessionId
    ) {
      return;
    }
    const { sessionId, messageId, snippet, tries, snapshotTried } = session.pendingFocus;
    const targetMessage = findFocusMessage(session.detail.messages, messageId);
    if (targetMessage) {
      const targetId = targetMessage.id;
      queueMicrotask(() => session.setPendingFocus(null));
      if (focusScrollTimerRef.current !== null) {
        window.clearTimeout(focusScrollTimerRef.current);
      }
      if (focusFlashTimerRef.current !== null) {
        window.clearTimeout(focusFlashTimerRef.current);
        focusFlashTimerRef.current = null;
      }
      focusFlashElementRef.current?.classList.remove('search-hit-flash');
      focusFlashElementRef.current = null;
      window.dispatchEvent(new CustomEvent(REVEAL_MESSAGE_EVENT, { detail: targetId }));
      focusScrollTimerRef.current = window.setTimeout(() => {
        focusScrollTimerRef.current = null;
        const element = document.querySelector(
          `[data-message-id="${CSS.escape(targetId)}"]`,
        ) as HTMLElement | null;
        if (!element) return;
        element.scrollIntoView({ block: 'center', behavior: scrollBehavior() });
        element.classList.add('search-hit-flash');
        // Move keyboard focus to the hit so a screen reader / Tab order lands
        // on the revealed message instead of dropping back to the document.
        element.setAttribute('tabindex', '-1');
        element.focus({ preventScroll: true });
        focusFlashElementRef.current = element;
        focusFlashTimerRef.current = window.setTimeout(() => {
          focusFlashTimerRef.current = null;
          if (focusFlashElementRef.current === element) {
            focusFlashElementRef.current = null;
          }
          element.classList.remove('search-hit-flash');
        }, 2200);
      }, 80);
      return;
    }
    if (!snapshotTried && hasTemporaryMessages(session.detail)) {
      if (focusLoadingRef.current) return;
      focusLoadingRef.current = true;
      void (async () => {
        try {
          const loaded = await backend.refreshConversationSnapshot(sessionId);
          session.setDetail((prev) =>
            prev && prev.meta.id === sessionId ? loaded : prev,
          );
          session.setPendingFocus((prev) =>
            prev && prev.sessionId === sessionId && prev.messageId === messageId
              ? { ...prev, snapshotTried: true }
              : prev,
          );
        } catch (error) {
          message.error(errorText(error));
          session.setPendingFocus(null);
        } finally {
          focusLoadingRef.current = false;
        }
      })();
      return;
    }
    if (
      tries < 5 &&
      session.detail.hasMore &&
      session.detail.nextBeforeSeq != null &&
      !focusLoadingRef.current
    ) {
      const beforeSeq = session.detail.nextBeforeSeq;
      focusLoadingRef.current = true;
      void (async () => {
        try {
          const page = await backend.loadHistory(
            sessionId,
            beforeSeq,
            PAGE_SIZE.history,
          );
          session.setDetail((prev) => {
            if (!prev || prev.meta.id !== sessionId) return prev;
            return {
              ...prev,
              messages: mergeOlderMessages(prev.messages, page.messages),
              hasMore: page.hasMore,
              nextBeforeSeq: page.nextBeforeSeq ?? undefined,
            };
          });
          session.setPendingFocus((prev) =>
            prev && prev.sessionId === sessionId && prev.messageId === messageId
              ? { ...prev, tries: tries + 1 }
              : prev,
          );
        } catch (error) {
          message.error(errorText(error));
          session.setPendingFocus(null);
        } finally {
          focusLoadingRef.current = false;
        }
      })();
      return;
    }
    if (!session.detail.hasMore || tries >= 5) {
      queueMicrotask(() => {
        message.info(`命中消息位于更早或已归档历史：${snippet}`);
        session.setPendingFocus(null);
      });
    }
    // Focus progression is driven by detail/pendingFocus state; setters are stable.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [
    authState,
    session.detail,
    session.pendingFocus,
    message,
    session.syncedDetailId,
    backend,
  ]);
}
