import { useCallback, useEffect, useRef, useState, type RefObject } from 'react';
import type { GatewayBackend } from '../gatewayBackend';
import { PAGE_SIZE } from '../constants';
import { describeError, isNotFoundError, prefixedError } from '../utils/errors';
import { mergeOlderMessages } from '../utils/messages';
import type { SubagentDetailResult, SubagentInfo } from '../types';

interface UseSubagentsOptions {
  backend: GatewayBackend;
  activeIdRef: RefObject<string | null>;
  onError: (message: string) => void;
}

export function useSubagents({ backend, activeIdRef, onError }: UseSubagentsOptions) {
  const [subagents, setSubagents] = useState<SubagentInfo[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [open, setOpen] = useState(false);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [reloadToken, setReloadToken] = useState(0);
  const [detail, setDetail] = useState<SubagentDetailResult | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState<string | null>(null);
  const [historyLoading, setHistoryLoading] = useState(false);
  const onErrorRef = useRef(onError);
  useEffect(() => {
    onErrorRef.current = onError;
  }, [onError]);

  const refresh = useCallback(async () => {
    const conversationId = activeIdRef.current;
    if (!conversationId) return;
    setLoading(true);
    setError(null);
    try {
      const result = await backend.listSubagents(conversationId);
      if (activeIdRef.current === conversationId) {
        setSubagents(result.subagents);
        setError(null);
      }
    } catch (err) {
      if (activeIdRef.current === conversationId) {
        if (isNotFoundError(err)) {
          setSubagents([]);
          setError(null);
        } else {
          setError(describeError(err));
        }
      }
    } finally {
      if (activeIdRef.current === conversationId) setLoading(false);
    }
  }, [activeIdRef, backend]);

  const clearList = useCallback(() => {
    setSubagents([]);
    setError(null);
    setLoading(false);
  }, []);

  const clearSelection = useCallback(() => {
    setSelectedId(null);
    setDetail(null);
    setDetailError(null);
    setDetailLoading(false);
    setHistoryLoading(false);
  }, []);

  const selectAndReload = useCallback((id: string) => {
    setSelectedId(id);
    setReloadToken((value) => value + 1);
    setDetail(null);
    setDetailError(null);
    setDetailLoading(true);
    setHistoryLoading(false);
  }, []);

  const retry = useCallback(() => {
    setDetailError(null);
    setDetail(null);
    setDetailLoading(true);
    setHistoryLoading(false);
    setReloadToken((value) => value + 1);
  }, []);

  const backToParent = useCallback(() => {
    clearSelection();
    setOpen(false);
  }, [clearSelection]);

  const loadOlder = useCallback(async () => {
    const conversationId = activeIdRef.current;
    const subagentId = selectedId;
    if (
      !conversationId ||
      !subagentId ||
      !detail?.hasMore ||
      detail.nextBeforeSeq == null ||
      historyLoading
    ) {
      return;
    }
    const beforeSeq = detail.nextBeforeSeq;
    setHistoryLoading(true);
    try {
      const page = await backend.getSubagent(
        conversationId,
        subagentId,
        beforeSeq,
        PAGE_SIZE.subagents,
      );
      setDetail((prev) => {
        if (!prev || prev.subagent.subagentId !== subagentId) return prev;
        return {
          ...prev,
          subagent: page.subagent,
          messages: mergeOlderMessages(prev.messages, page.messages),
          hasMore: page.hasMore,
          nextBeforeSeq: page.nextBeforeSeq,
        };
      });
    } catch (err) {
      onErrorRef.current(prefixedError('加载更早子代理消息失败', err));
    } finally {
      setHistoryLoading(false);
    }
  }, [activeIdRef, backend, detail, historyLoading, selectedId]);

  const bumpReload = useCallback(() => {
    setReloadToken((value) => value + 1);
  }, []);

  const reset = useCallback(() => {
    clearList();
    clearSelection();
    setOpen(false);
    setReloadToken(0);
  }, [clearList, clearSelection]);

  return {
    subagents,
    loading,
    error,
    open,
    setOpen,
    selectedId,
    setSelectedId,
    reloadToken,
    detail,
    detailLoading,
    detailError,
    historyLoading,
    setSubagents,
    setSubagentsLoading: setLoading,
    setSubagentsError: setError,
    setSubagentDetail: setDetail,
    setSubagentError: setDetailError,
    setSubagentLoading: setDetailLoading,
    clearList,
    clearSelection,
    selectAndReload,
    bumpReload,
    retry,
    backToParent,
    loadOlder,
    refresh,
    reset,
  };
}

export type SubagentsController = ReturnType<typeof useSubagents>;
