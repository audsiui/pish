import { useCallback, useEffect, useRef, useState } from 'react';
import type { GatewayBackend } from '../gatewayBackend';
import { GatewayRequestError } from '../gatewayBackend';
import { PAGE_SIZE } from '../constants';
import { describeError, prefixedError } from '../utils/errors';
import { clientId } from '../utils/async';
import { mergeNewerItems, mergeOlderMessages } from '../utils/messages';
import { setDraft } from '../draftStore';
import type { useComposerAttachments } from './useComposerAttachments';
import type { ChatSessionController } from './useChatSession';
import type { ReasoningLevel } from '../types';

interface MessageApi {
  error: (content: string) => void;
  success: (content: string) => void;
  info: (content: string) => void;
  warning: (content: string) => void;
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

interface PendingSend {
  submissionId: string;
  text: string;
  attachmentIds: string[];
  delivery?: 'steer' | 'queue';
}

function samePendingSend(
  pending: PendingSend | undefined,
  text: string,
  attachmentIds: string[],
  delivery?: 'steer' | 'queue',
): pending is PendingSend {
  return (
    pending !== undefined &&
    pending.text === text &&
    pending.delivery === delivery &&
    pending.attachmentIds.length === attachmentIds.length &&
    pending.attachmentIds.every((id, index) => id === attachmentIds[index])
  );
}

interface UseConversationActionsOptions {
  backend: GatewayBackend;
  message: MessageApi;
  modal: ModalApi;
  session: ChatSessionController;
  attachments: ReturnType<typeof useComposerAttachments>;
  setModels: (updater: (previous: string[]) => string[]) => void;
}

export function useConversationActions({
  backend,
  message,
  modal,
  session,
  attachments,
  setModels,
}: UseConversationActionsOptions) {
  const {
    activeId,
    setActiveId,
    activeIdRef,
    detail,
    setDetail,
    setLoadingHistory,
    loadingHistory,
    setDiscarding,
    discarding,
    setRetryingPaused,
    retryingPaused,
    composerPrefillSeqRef,
    setComposerPrefill,
    conversations,
    setConversations,
    conversationsHasMore,
    setConversationsHasMore,
    conversationsRef,
    loadingMoreConversations,
    setLoadingMoreConversations,
    setConversationsLoading,
    setConversationsError,
  } = session;
  const {
    getStagedAttachments,
    hasActiveUploads,
    replaceStagedAttachments,
  } = attachments;

  const messageActionBusyRef = useRef(false);
  const pendingSendsRef = useRef<Map<string, PendingSend>>(new Map());
  const retrySubmissionIdsRef = useRef<Map<string, string>>(new Map());
  const modelRequestRef = useRef(0);
  const reasoningRequestRef = useRef(0);
  const loadOlderRef = useRef<() => void>(() => undefined);
  const [stoppingId, setStoppingId] = useState<string | null>(null);
  // Derived so switching conversations never shows the previous one's stop
  // spinner, without an extra effect-driven render.
  const stopping = stoppingId !== null && stoppingId === activeId;

  const handleClarifyAnswer = useCallback(
    async (clarifyId: string, values: string[]) => {
      const conversationId = activeIdRef.current;
      if (!conversationId) throw new Error('当前没有选中的会话，无法提交回答');
      await backend.answerClarify(conversationId, clarifyId, values);
    },
    [activeIdRef, backend],
  );

  const clearComposerPrefill = useCallback(() => {
    setComposerPrefill(null);
  }, [setComposerPrefill]);

  const handleRewindMessage = useCallback(
    (userOffset: number) => {
      const conversationId = activeIdRef.current;
      if (!conversationId || messageActionBusyRef.current) return;
      modal.confirm({
        title: '撤回这条消息？',
        content:
          '这条消息以及其后的回复会从当前对话上下文中移除，消息内容会放回输入框供你修改后重新发送。',
        okText: '撤回并编辑',
        cancelText: '取消',
        centered: true,
        onOk: async () => {
          if (messageActionBusyRef.current) return;
          messageActionBusyRef.current = true;
          try {
            const result = await backend.rewindConversation(conversationId, {
              userOffset,
            });
            setDraft(conversationId, result.editorText);
            pendingSendsRef.current.delete(conversationId);
            replaceStagedAttachments(conversationId, result.editorAttachments ?? []);
            if (activeIdRef.current !== conversationId) return;
            composerPrefillSeqRef.current += 1;
            setComposerPrefill({
              conversationId,
              text: result.editorText,
              seq: composerPrefillSeqRef.current,
            });
            try {
              const loaded = await backend.getConversation(conversationId);
              if (activeIdRef.current === conversationId) setDetail(loaded);
            } catch {
              // The rewind snapshot event still refreshes the subscribed view.
            }
            message.success('已撤回，可在输入框中修改后重新发送');
          } catch (error) {
            message.error(describeError(error));
          } finally {
            messageActionBusyRef.current = false;
          }
        },
      });
    },
    [
      activeIdRef,
      backend,
      composerPrefillSeqRef,
      message,
      modal,
      replaceStagedAttachments,
      setComposerPrefill,
      setDetail,
    ],
  );

  const handleRetryMessage = useCallback(() => {
    if (messageActionBusyRef.current) return;
    const conversationId = activeIdRef.current;
    if (!conversationId) return;
    messageActionBusyRef.current = true;
    const submissionId =
      retrySubmissionIdsRef.current.get(conversationId) ?? clientId();
    retrySubmissionIdsRef.current.set(conversationId, submissionId);
    void (async () => {
      try {
        const result = await backend.retryConversation(
          conversationId,
          undefined,
          submissionId,
        );
        retrySubmissionIdsRef.current.delete(conversationId);
        if (activeIdRef.current !== conversationId) return;
        if (result.paused) {
          message.warning(
            '队列仍在恢复暂停中：请先清空排队消息和待生效插话，或点击“丢弃未知回合”继续',
          );
        } else if (result.queued) {
          message.info(`已撤回上一条提问并排队（第 ${result.position ?? 1} 位）`);
        } else {
          message.success('已撤回上一条提问并重新发送');
        }
      } catch (error) {
        if (
          error instanceof GatewayRequestError &&
          (error.code === 'submission_cancelled' ||
            error.code === 'submission_incomplete')
        ) {
          retrySubmissionIdsRef.current.delete(conversationId);
        }
        if (activeIdRef.current === conversationId) message.error(describeError(error));
      } finally {
        messageActionBusyRef.current = false;
      }
    })();
  }, [activeIdRef, backend, message]);

  const sendText = useCallback(
    async (
      raw: string,
      clearAfter = false,
      delivery?: 'steer' | 'queue',
    ): Promise<boolean> => {
      const conversationId = activeIdRef.current;
      if (!conversationId) return false;
      const text = raw.trim();
      const pending = getStagedAttachments(conversationId);
      const attachmentIds = pending.map((item) => item.id);
      if (!text && attachmentIds.length === 0) return false;
      if (hasActiveUploads(conversationId)) {
        message.info('附件仍在上传，请稍候');
        return false;
      }
      const previous = pendingSendsRef.current.get(conversationId);
      const submissionId = samePendingSend(previous, text, attachmentIds, delivery)
        ? previous.submissionId
        : clientId();
      pendingSendsRef.current.set(conversationId, {
        submissionId,
        text,
        attachmentIds,
        delivery,
      });
      try {
        const result = await backend.sendMessage(
          conversationId,
          text,
          attachmentIds,
          delivery,
          submissionId,
        );
        if (pendingSendsRef.current.get(conversationId)?.submissionId === submissionId) {
          pendingSendsRef.current.delete(conversationId);
        }
        if (clearAfter && attachmentIds.length > 0) {
          // Remove only the attachments that were actually sent: files added
          // while the request was in flight must stay staged.
          const remaining = getStagedAttachments(conversationId).filter(
            (item) => !attachmentIds.includes(item.id),
          );
          replaceStagedAttachments(conversationId, remaining);
        }
        if (result.paused) {
          message.warning(
            '上一回合被中断，消息已排队但队列已暂停：请点击横幅的“重试上一轮”或“丢弃未知回合”恢复；重试前请先在“排队中”卡片点“清空”并逐条取消“待生效插话”',
          );
        } else if (result.steered) {
          message.info('已插话，将在下一步生效');
        } else if (result.queued) {
          message.info(`已排队（第 ${result.position ?? 1} 位）`);
        }
        return true;
      } catch (error) {
        if (error instanceof GatewayRequestError && error.code === 'submission_cancelled') {
          if (pendingSendsRef.current.get(conversationId)?.submissionId === submissionId) {
            pendingSendsRef.current.delete(conversationId);
          }
        }
        if (error instanceof GatewayRequestError && error.code === 'timeout') {
          message.error('发送请求超时：消息可能已经发出，请先核对聊天记录再决定是否重试');
        } else {
          message.error(describeError(error));
        }
        return false;
      }
    },
    [
      activeIdRef,
      backend,
      getStagedAttachments,
      hasActiveUploads,
      message,
      replaceStagedAttachments,
    ],
  );

  const handleStop = useCallback(async () => {
    const conversationId = activeIdRef.current;
    if (!conversationId || stoppingId === conversationId) return;
    setStoppingId(conversationId);
    try {
      const result = await backend.interrupt(conversationId);
      if (!result.ok && activeIdRef.current === conversationId) {
        message.info(result.message ?? '当前没有运行中的回合');
      }
    } catch (error) {
      if (activeIdRef.current === conversationId) message.error(describeError(error));
    } finally {
      setStoppingId((current) => (current === conversationId ? null : current));
    }
  }, [activeIdRef, backend, message, stoppingId]);

  const handleDiscard = useCallback(async () => {
    if (!activeId || discarding || retryingPaused) return;
    const conversationId = activeId;
    setDiscarding(true);
    try {
      const result = await backend.discardConversation(conversationId);
      const loaded = await backend.getConversation(conversationId).catch(() => null);
      if (loaded && activeIdRef.current === conversationId) setDetail(loaded);
      if (activeIdRef.current === conversationId) {
        message.success(
          result.resolved > 0
            ? `已丢弃 ${result.resolved} 个未知回合并恢复队列`
            : '当前没有待丢弃的未知回合',
        );
      }
    } catch (error) {
      const loaded = await backend.getConversation(conversationId).catch(() => null);
      if (loaded && activeIdRef.current === conversationId) setDetail(loaded);
      if (activeIdRef.current === conversationId) message.error(describeError(error));
    } finally {
      setDiscarding(false);
    }
  }, [
    activeId,
    activeIdRef,
    backend,
    discarding,
    message,
    retryingPaused,
    setDetail,
    setDiscarding,
  ]);

  const confirmDiscardUnknown = useCallback(() => {
    if (!activeId || discarding || retryingPaused) return;
    modal.confirm({
      title: '丢弃未知回合？',
      content:
        '将清除上次未正常结束的回合标记并恢复队列。该操作无法撤销，未完成的上下文可能不完整。',
      okText: '丢弃未知回合',
      cancelText: '取消',
      okButtonProps: { danger: true },
      centered: true,
      onOk: () => handleDiscard(),
    });
  }, [activeId, discarding, handleDiscard, modal, retryingPaused]);

  const handleRecoveryRetry = useCallback(async () => {
    if (!activeId || retryingPaused || discarding) return;
    const conversationId = activeId;
    const submissionId =
      retrySubmissionIdsRef.current.get(conversationId) ?? clientId();
    retrySubmissionIdsRef.current.set(conversationId, submissionId);
    setRetryingPaused(true);
    try {
      const result = await backend.retryConversation(
        conversationId,
        undefined,
        submissionId,
      );
      retrySubmissionIdsRef.current.delete(conversationId);
      const loaded = await backend.getConversation(conversationId).catch(() => null);
      if (loaded && activeIdRef.current === conversationId) setDetail(loaded);
      if (activeIdRef.current !== conversationId) return;
      if (result.paused) {
        retrySubmissionIdsRef.current.delete(conversationId);
        message.warning(
          '队列仍在恢复暂停中：请先在“排队中”卡片点“清空”并逐条取消“待生效插话”，或改用“丢弃未知回合”恢复',
        );
      } else if (result.queued) {
        message.info(`已重试上一轮并排队（第 ${result.position ?? 1} 位）`);
      } else {
        message.success('已解除中断标记并重试上一轮');
      }
    } catch (error) {
      if (
        error instanceof GatewayRequestError &&
        (error.code === 'submission_cancelled' ||
          error.code === 'submission_incomplete')
      ) {
        retrySubmissionIdsRef.current.delete(conversationId);
      }
      const loaded = await backend.getConversation(conversationId).catch(() => null);
      if (loaded && activeIdRef.current === conversationId) setDetail(loaded);
      if (activeIdRef.current === conversationId) message.error(describeError(error));
    } finally {
      setRetryingPaused(false);
    }
  }, [
    activeId,
    activeIdRef,
    backend,
    discarding,
    message,
    retryingPaused,
    setDetail,
    setRetryingPaused,
  ]);

  const loadMoreConversations = useCallback(async () => {
    if (loadingMoreConversations || !conversationsHasMore) return;
    setLoadingMoreConversations(true);
    try {
      const result = await backend.listConversations({
        limit: PAGE_SIZE.conversations,
        offset: conversations.length,
      });
      setConversations((prev) => mergeNewerItems(prev, result.conversations));
      setConversationsHasMore(result.hasMore);
    } catch (error) {
      message.error(describeError(error));
    } finally {
      setLoadingMoreConversations(false);
    }
  }, [
    backend,
    conversations.length,
    conversationsHasMore,
    loadingMoreConversations,
    message,
    setConversations,
    setConversationsHasMore,
    setLoadingMoreConversations,
  ]);

  const retryConversations = useCallback(async () => {
    setConversationsLoading(true);
    setConversationsError(null);
    try {
      const result = await backend.listConversations({
        limit: PAGE_SIZE.conversations,
        offset: 0,
      });
      setConversations(result.conversations);
      conversationsRef.current = result.conversations;
      setConversationsHasMore(result.hasMore);
      setActiveId((current) => current ?? result.conversations[0]?.id ?? null);
    } catch (error) {
      setConversationsError(describeError(error));
    } finally {
      setConversationsLoading(false);
    }
  }, [
    backend,
    conversationsRef,
    setActiveId,
    setConversations,
    setConversationsError,
    setConversationsHasMore,
    setConversationsLoading,
  ]);

  async function handleLoadOlder() {
    if (
      !activeId ||
      !detail?.hasMore ||
      detail.nextBeforeSeq == null ||
      loadingHistory
    ) {
      return;
    }
    setLoadingHistory(true);
    const conversationId = activeId;
    try {
      const page = await backend.loadHistory(
        conversationId,
        detail.nextBeforeSeq,
        PAGE_SIZE.history,
      );
      setDetail((prev) => {
        if (!prev || prev.meta.id !== conversationId) return prev;
        return {
          ...prev,
          messages: mergeOlderMessages(prev.messages, page.messages),
          hasMore: page.hasMore,
          nextBeforeSeq: page.nextBeforeSeq ?? undefined,
        };
      });
    } catch (error) {
      message.error(describeError(error));
    } finally {
      setLoadingHistory(false);
    }
  }

  const onLoadOlder = useCallback(() => {
    loadOlderRef.current();
  }, []);
  useEffect(() => {
    loadOlderRef.current = () => {
      void handleLoadOlder();
    };
  });

  const handleModelChange = useCallback(
    async (model: string): Promise<boolean> => {
      const conversationId = activeIdRef.current;
      if (!conversationId) return false;
      const requestId = ++modelRequestRef.current;
      try {
        const meta = await backend.setModel(conversationId, model);
        if (requestId !== modelRequestRef.current || activeIdRef.current !== conversationId) {
          return false;
        }
        setModels((prev) => (prev.includes(meta.model) ? prev : [meta.model, ...prev]));
        setDetail((prev) =>
          prev && prev.meta.id === conversationId ? { ...prev, meta } : prev,
        );
        return true;
      } catch (error) {
        if (requestId === modelRequestRef.current && activeIdRef.current === conversationId) {
          message.error(describeError(error));
        }
        return false;
      }
    },
    [activeIdRef, backend, message, setDetail, setModels],
  );

  const handleReasoningChange = useCallback(
    async (reasoning: ReasoningLevel): Promise<boolean> => {
      const conversationId = activeIdRef.current;
      if (!conversationId) return false;
      const requestId = ++reasoningRequestRef.current;
      try {
        const settings = await backend.setReasoning(conversationId, reasoning);
        if (requestId !== reasoningRequestRef.current || activeIdRef.current !== conversationId) {
          return false;
        }
        setDetail((prev) =>
          prev && prev.meta.id === conversationId ? { ...prev, settings } : prev,
        );
        return true;
      } catch (error) {
        if (requestId === reasoningRequestRef.current && activeIdRef.current === conversationId) {
          message.error(describeError(error));
        }
        return false;
      }
    },
    [activeIdRef, backend, message, setDetail],
  );

  const handleCompact = useCallback(async () => {
    if (!activeId) return;
    try {
      await backend.compact(activeId);
      session.setSettingsOpen(false);
      message.success('已压缩上下文');
    } catch (error) {
      message.error(describeError(error));
    }
  }, [activeId, backend, message, session]);

  const handleClearQueue = useCallback(async () => {
    const conversationId = activeIdRef.current;
    if (!conversationId) return;
    try {
      await backend.clearQueue(conversationId);
      message.success('已清空排队消息');
    } catch (error) {
      message.error(describeError(error));
    }
  }, [activeIdRef, backend, message]);

  const handleRemoveQueueItem = useCallback(
    async (itemId: string) => {
      if (!activeId) return;
      try {
        await backend.removeQueueItem(activeId, itemId);
      } catch (error) {
        message.error(prefixedError('移除排队消息失败', error));
      }
    },
    [activeId, backend, message],
  );

  const handleRemoveSteer = useCallback(
    async (itemId: string) => {
      if (!activeId) return;
      try {
        const ok = await backend.removeSteer(activeId, itemId);
        if (!ok) message.info('该插话已生效或不存在');
      } catch (error) {
        message.error(describeError(error));
      }
    },
    [activeId, backend, message],
  );

  const clearConversationSubmission = useCallback((conversationId: string) => {
    pendingSendsRef.current.delete(conversationId);
    retrySubmissionIdsRef.current.delete(conversationId);
  }, []);

  const resetSubmissionState = useCallback(() => {
    pendingSendsRef.current.clear();
    retrySubmissionIdsRef.current.clear();
    messageActionBusyRef.current = false;
  }, []);

  return {
    clearConversationSubmission,
    handleClarifyAnswer,
    clearComposerPrefill,
    handleRewindMessage,
    handleRetryMessage,
    sendText,
    handleStop,
    stopping,
    confirmDiscardUnknown,
    handleRecoveryRetry,
    handleModelChange,
    handleReasoningChange,
    handleCompact,
    handleClearQueue,
    handleRemoveQueueItem,
    handleRemoveSteer,
    handleLoadOlder,
    onLoadOlder,
    loadMoreConversations,
    retryConversations,
    resetSubmissionState,
  };
}
