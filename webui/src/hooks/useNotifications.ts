import {
  startTransition,
  useCallback,
  useEffect,
  useMemo,
  useOptimistic,
  useRef,
  useState,
} from 'react';
import type { GatewayBackend } from '../gatewayBackend';
import { PAGE_SIZE } from '../constants';
import { describeError as errorText, isNotFoundError, prefixedError } from '../utils/errors';
import { mergeNewerItems } from '../utils/messages';
import type { NotificationInfo, NotificationsListResult } from '../types';

export interface NotificationOverlay {
  notifications: NotificationInfo[];
  unreadCount: number;
}

type NotificationReadAction = { id: string } | 'all';

function applyNotificationRead(
  state: NotificationOverlay,
  action: NotificationReadAction,
): NotificationOverlay {
  let changed = false;
  const notifications = state.notifications.map((item) => {
    if ((action === 'all' || item.id === action.id) && !item.read) {
      changed = true;
      return { ...item, read: true };
    }
    return item;
  });
  if (action === 'all') {
    return { notifications, unreadCount: 0 };
  }
  if (!changed) return state;
  return { notifications, unreadCount: Math.max(0, state.unreadCount - 1) };
}

interface NotificationMessages {
  error: (content: string) => void;
}

export function useNotifications(
  backend: GatewayBackend,
  message: NotificationMessages,
) {
  const [notifications, setNotifications] = useState<NotificationInfo[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [unreadCount, setUnreadCount] = useState(0);
  const [hasMore, setHasMore] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  const [open, setOpen] = useState(false);
  const notificationBase = useMemo(
    () => ({ notifications, unreadCount }),
    [notifications, unreadCount],
  );
  const [overlay, markReadOptimistic] = useOptimistic<
    NotificationOverlay,
    NotificationReadAction
  >(notificationBase, applyNotificationRead);
  const refreshSeqRef = useRef(0);
  const refreshControllerRef = useRef<AbortController | null>(null);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      refreshSeqRef.current += 1;
      refreshControllerRef.current?.abort();
      refreshControllerRef.current = null;
    };
  }, []);

  const applySnapshot = useCallback((result: NotificationsListResult) => {
    setNotifications(result.notifications);
    setUnreadCount(result.unreadCount);
    setHasMore(result.notifications.length >= PAGE_SIZE.notifications);
    setError(null);
    setLoading(false);
  }, []);

  const refresh = useCallback(async () => {
    const seq = ++refreshSeqRef.current;
    refreshControllerRef.current?.abort();
    const controller = new AbortController();
    refreshControllerRef.current = controller;
    setLoading(true);
    try {
      const result = await backend.listNotifications(
        {
          limit: PAGE_SIZE.notifications,
          offset: 0,
        },
        controller.signal,
      );
      if (
        !mountedRef.current ||
        seq !== refreshSeqRef.current ||
        controller.signal.aborted
      ) {
        return;
      }
      applySnapshot(result);
    } catch (err) {
      if (
        !mountedRef.current ||
        seq !== refreshSeqRef.current ||
        controller.signal.aborted
      ) {
        return;
      }
      setError(errorText(err));
    } finally {
      if (mountedRef.current && seq === refreshSeqRef.current) {
        setLoading(false);
        if (refreshControllerRef.current === controller) {
          refreshControllerRef.current = null;
        }
      }
    }
  }, [applySnapshot, backend]);

  const loadMore = useCallback(async () => {
    if (loadingMore || !hasMore) return;
    setLoadingMore(true);
    try {
      const result = await backend.listNotifications({
        limit: PAGE_SIZE.notifications,
        offset: notifications.length,
      });
      setNotifications((prev) => mergeNewerItems(prev, result.notifications));
      setUnreadCount(result.unreadCount);
      setHasMore(result.notifications.length >= PAGE_SIZE.notifications);
    } catch (err) {
      message.error(prefixedError('加载更多通知失败', err));
    } finally {
      setLoadingMore(false);
    }
  }, [backend, hasMore, loadingMore, message, notifications.length]);

  const markRead = useCallback(
    (item: NotificationInfo) => {
      if (item.read) return;
      startTransition(async () => {
        markReadOptimistic({ id: item.id });
        try {
          await backend.markNotificationRead(item.id);
          setNotifications((prev) =>
            prev.map((entry) => (entry.id === item.id ? { ...entry, read: true } : entry)),
          );
          setUnreadCount((prev) => Math.max(0, prev - 1));
        } catch (err) {
          message.error(errorText(err));
        }
      });
    },
    [backend, markReadOptimistic, message],
  );

  const markAllRead = useCallback(() => {
    startTransition(async () => {
      markReadOptimistic('all');
      try {
        await backend.markAllNotificationsRead();
        setNotifications((prev) => prev.map((entry) => ({ ...entry, read: true })));
        setUnreadCount(0);
      } catch (err) {
        message.error(errorText(err));
      }
    });
  }, [backend, markReadOptimistic, message]);

  /** Mark read before navigating; returns false when the notification vanished. */
  const prepareOpenTarget = useCallback(
    async (item: NotificationInfo): Promise<boolean> => {
      if (!item.read) {
        try {
          await backend.markNotificationRead(item.id);
          setNotifications((prev) =>
            prev.map((entry) => (entry.id === item.id ? { ...entry, read: true } : entry)),
          );
          setUnreadCount((prev) => Math.max(0, prev - 1));
        } catch (err) {
          if (isNotFoundError(err)) {
            setNotifications((prev) => prev.filter((entry) => entry.id !== item.id));
            setOpen(false);
            void refresh();
            return false;
          }
          message.error(errorText(err));
        }
      }
      return true;
    },
    [backend, message, refresh],
  );

  const receiveNotification = useCallback(
    (item: NotificationInfo, nextUnreadCount: number) => {
      setNotifications((prev) =>
        prev.some((entry) => entry.id === item.id) ? prev : [item, ...prev].slice(0, 200),
      );
      setUnreadCount(nextUnreadCount);
    },
    [],
  );

  const reset = useCallback(() => {
    refreshSeqRef.current += 1;
    refreshControllerRef.current?.abort();
    refreshControllerRef.current = null;
    setNotifications([]);
    setLoading(true);
    setError(null);
    setUnreadCount(0);
    setHasMore(false);
    setLoadingMore(false);
    setOpen(false);
  }, []);

  return {
    overlay,
    unreadCount: overlay.unreadCount,
    loading,
    error,
    hasMore,
    loadingMore,
    open,
    setOpen,
    setLoading,
    setError,
    applySnapshot,
    refresh,
    loadMore,
    markRead,
    markAllRead,
    prepareOpenTarget,
    receiveNotification,
    reset,
  };
}

export type NotificationsController = ReturnType<typeof useNotifications>;
