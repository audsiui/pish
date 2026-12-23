import { useCallback, useEffect, useState } from 'react';
import { App as AntdApp } from 'antd';
import {
  AuthRequiredError,
  type GatewayBackend,
  type GatewayConnectionStatus,
} from '../gatewayBackend';
import { hasUnsavedChanges } from '../unsavedGuard';
import type { AppAuthState } from '../types';

interface UseBackendConnectionOptions {
  backend: GatewayBackend;
  resetSessionState: (options: { clearDrafts: boolean }) => void;
  draftConversationIds: ReadonlySet<string>;
}

export function useBackendConnection({
  backend,
  resetSessionState,
  draftConversationIds,
}: UseBackendConnectionOptions) {
  const { modal } = AntdApp.useApp();
  const [authState, setAuthState] = useState<AppAuthState>('checking');
  const [connectionStatus, setConnectionStatus] = useState<GatewayConnectionStatus>(() =>
    backend.getConnectionStatus(),
  );
  const [connectionRecovered, setConnectionRecovered] = useState(false);

  useEffect(() => {
    let disposed = false;
    backend.setAuthLostHandler(() => {
      if (!disposed) {
        resetSessionState({ clearDrafts: false });
        setAuthState('login');
      }
    });
    const unsubscribeStatus = backend.onConnectionStatusChange((status) => {
      if (disposed || status !== 'connected') return;
      setAuthState((previous) =>
        previous === 'checking' || previous === 'unavailable' ? 'ready' : previous,
      );
    });
    void (async () => {
      let connectionAttempted = false;
      try {
        const authenticated = await backend.isAuthenticated();
        if (disposed) return;
        if (!authenticated) {
          setAuthState('login');
          return;
        }
        connectionAttempted = true;
        await backend.connect();
        if (!disposed) setAuthState('ready');
      } catch (error) {
        if (disposed) return;
        if (error instanceof AuthRequiredError) {
          setAuthState('login');
          return;
        }
        setAuthState('unavailable');
        if (!connectionAttempted) {
          void backend.connect().catch(() => undefined);
        }
      }
    })();
    return () => {
      disposed = true;
      unsubscribeStatus();
      backend.setAuthLostHandler(null);
    };
  }, [backend, resetSessionState]);

  useEffect(() => {
    let recovering = false;
    let recoverTimer: number | null = null;
    const clearRecoverTimer = () => {
      if (recoverTimer !== null) {
        window.clearTimeout(recoverTimer);
        recoverTimer = null;
      }
    };
    const unsubscribe = backend.onConnectionStatusChange((status) => {
      setConnectionStatus(status);
      if (status === 'reconnecting') {
        recovering = true;
        clearRecoverTimer();
        setConnectionRecovered(false);
        return;
      }
      if (status === 'connected') {
        if (!recovering) return;
        recovering = false;
        setConnectionRecovered(true);
        clearRecoverTimer();
        recoverTimer = window.setTimeout(() => {
          recoverTimer = null;
          setConnectionRecovered(false);
        }, 1800);
        return;
      }
      if (status === 'disconnected') {
        recovering = false;
        clearRecoverTimer();
        setConnectionRecovered(false);
      }
    });
    return () => {
      unsubscribe();
      clearRecoverTimer();
    };
  }, [backend]);

  const performLogout = useCallback(async () => {
    await backend.logout().catch(() => undefined);
    resetSessionState({ clearDrafts: true });
    setAuthState('login');
  }, [backend, resetSessionState]);

  const handleLogout = useCallback(() => {
    const draftCount = draftConversationIds.size;
    const dirty = hasUnsavedChanges();
    if (!dirty && draftCount === 0) {
      void performLogout();
      return;
    }
    const content = dirty
      ? draftCount > 0
        ? `当前有未保存的修改和 ${draftCount} 个尚未发送的会话草稿，退出登录后将会丢失。`
        : '当前有未保存的修改，退出登录后将会丢失。'
      : `当前有 ${draftCount} 个尚未发送的会话草稿，退出登录后将被清除。`;
    modal.confirm({
      title: '退出登录？',
      content,
      okText: '退出登录',
      cancelText: '取消',
      okButtonProps: { danger: true },
      centered: true,
      zIndex: 1200,
      onOk: () => performLogout(),
    });
  }, [draftConversationIds, modal, performLogout]);

  const handleLogin = useCallback(
    async (token: string) => {
      await backend.login(token);
      await backend.connect();
      // Drafts from before an expired session are kept so users can continue composing.
      resetSessionState({ clearDrafts: false });
      setAuthState('ready');
    },
    [backend, resetSessionState],
  );

  const retryConnect = useCallback(() => {
    setAuthState('checking');
    void backend
      .connect()
      .then(() => setAuthState('ready'))
      .catch(() => setAuthState('unavailable'));
  }, [backend]);

  const connectionNotice: 'reconnecting' | 'recovered' | null =
    authState === 'ready'
      ? connectionStatus === 'reconnecting'
        ? 'reconnecting'
        : connectionStatus === 'connected' && connectionRecovered
          ? 'recovered'
          : null
      : null;

  return {
    authState,
    connectionNotice,
    handleLogin,
    handleLogout,
    retryConnect,
  };
}
