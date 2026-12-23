import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import {
  getDraftIdsSnapshot,
  subscribeDrafts,
} from '../draftStore';
import type {
  AppView,
  ConversationDetail,
  ConversationMeta,
} from '../types';
import type { SettingsSection } from '../SettingsPage';

export interface PendingFocus {
  sessionId: string;
  messageId: string;
  snippet: string;
  tries: number;
  snapshotTried: boolean;
}

export function useChatSession() {
  const [booted, setBooted] = useState(false);
  const [conversations, setConversations] = useState<ConversationMeta[]>([]);
  const conversationsRef = useRef<ConversationMeta[]>([]);
  const [conversationsHasMore, setConversationsHasMore] = useState(false);
  const [conversationsLoading, setConversationsLoading] = useState(true);
  const [conversationsError, setConversationsError] = useState<string | null>(null);
  const [loadingMoreConversations, setLoadingMoreConversations] = useState(false);
  const [activeId, setActiveId] = useState<string | null>(null);
  const activeIdRef = useRef<string | null>(null);
  const [view, setView] = useState<AppView>('chat');
  const [settingsSection, setSettingsSection] = useState<SettingsSection>('config');
  const [detail, setDetail] = useState<ConversationDetail | null>(null);
  const [steerDefault, setSteerDefault] = useState(true);
  const [detailError, setDetailError] = useState<{
    conversationId: string;
    message: string;
  } | null>(null);
  const [detailRetryToken, setDetailRetryToken] = useState(0);
  const [syncedDetailId, setSyncedDetailId] = useState<string | null>(null);
  const [loadingHistory, setLoadingHistory] = useState(false);
  const [discarding, setDiscarding] = useState(false);
  const [retryingPaused, setRetryingPaused] = useState(false);
  const [pendingFocus, setPendingFocus] = useState<PendingFocus | null>(null);
  const [sidebarOpen, setSidebarOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [renameTarget, setRenameTarget] = useState<ConversationMeta | null>(null);
  const [renameValue, setRenameValue] = useState('');
  const [composerPrefill, setComposerPrefill] = useState<{
    conversationId: string;
    text: string;
    seq: number;
  } | null>(null);
  const composerPrefillSeqRef = useRef(0);

  useEffect(() => {
    activeIdRef.current = activeId;
  }, [activeId]);
  useEffect(() => {
    conversationsRef.current = conversations;
  }, [conversations]);

  const draftIdsSnapshot = useSyncExternalStore(
    subscribeDrafts,
    getDraftIdsSnapshot,
    () => '',
  );
  const draftConversationIds = useMemo(
    () => new Set(draftIdsSnapshot ? draftIdsSnapshot.split('\n') : []),
    [draftIdsSnapshot],
  );

  const resetConversation = useCallback(() => {
    activeIdRef.current = null;
    conversationsRef.current = [];
    setBooted(false);
    setActiveId(null);
    setView('chat');
    setDetail(null);
    setDetailError(null);
    setSyncedDetailId(null);
    setConversations([]);
    setConversationsHasMore(false);
    setConversationsLoading(true);
    setConversationsError(null);
    setLoadingMoreConversations(false);
    setPendingFocus(null);
    setComposerPrefill(null);
    setSidebarOpen(false);
    setSettingsOpen(false);
    setLoadingHistory(false);
    setDiscarding(false);
    setRetryingPaused(false);
    setRenameTarget(null);
    setRenameValue('');
  }, []);

  return {
    booted,
    setBooted,
    conversations,
    setConversations,
    conversationsRef,
    conversationsHasMore,
    setConversationsHasMore,
    conversationsLoading,
    setConversationsLoading,
    conversationsError,
    setConversationsError,
    loadingMoreConversations,
    setLoadingMoreConversations,
    activeId,
    setActiveId,
    activeIdRef,
    view,
    setView,
    settingsSection,
    setSettingsSection,
    detail,
    setDetail,
    steerDefault,
    setSteerDefault,
    detailError,
    setDetailError,
    detailRetryToken,
    setDetailRetryToken,
    syncedDetailId,
    setSyncedDetailId,
    loadingHistory,
    setLoadingHistory,
    discarding,
    setDiscarding,
    retryingPaused,
    setRetryingPaused,
    pendingFocus,
    setPendingFocus,
    sidebarOpen,
    setSidebarOpen,
    settingsOpen,
    setSettingsOpen,
    renameTarget,
    setRenameTarget,
    renameValue,
    setRenameValue,
    composerPrefill,
    setComposerPrefill,
    composerPrefillSeqRef,
    draftConversationIds,
    resetConversation,
  };
}

export type ChatSessionController = ReturnType<typeof useChatSession>;
