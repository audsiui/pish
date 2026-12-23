import { useCallback, useEffect, useRef, useState } from 'react';
import type { AttachmentInfo } from '../types';
import type { GatewayBackend } from '../gatewayBackend';
import { describeError } from '../utils/errors';

export interface UploadTask {
  id: string;
  conversationId: string;
  name: string;
  file: File;
  status: 'uploading' | 'error';
  progress: number;
  error?: string;
}

interface UploadMessages {
  error: (content: string) => void;
  warning: (content: string) => void;
}

interface UseComposerAttachmentsOptions {
  backend: GatewayBackend;
  activeId: string | null;
  message: UploadMessages;
}

function newUploadTaskId(): string {
  if (typeof crypto !== 'undefined' && 'randomUUID' in crypto) {
    return crypto.randomUUID();
  }
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

export function useComposerAttachments({
  backend,
  activeId,
  message,
}: UseComposerAttachmentsOptions) {
  const [stagedByConversation, setStagedByConversation] = useState<
    Map<string, AttachmentInfo[]>
  >(() => new Map());
  const [uploadTasksByConversation, setUploadTasksByConversation] = useState<
    Map<string, UploadTask[]>
  >(() => new Map());
  const uploadControllersRef = useRef<
    Map<string, { controller: AbortController; conversationId: string }>
  >(new Map());
  const activeIdRef = useRef<string | null>(activeId);

  useEffect(() => {
    activeIdRef.current = activeId;
  }, [activeId]);

  const activeStagedAttachments = activeId
    ? (stagedByConversation.get(activeId) ?? [])
    : [];
  const activeUploadTasks = activeId
    ? (uploadTasksByConversation.get(activeId) ?? [])
    : [];
  const activeUploading = activeUploadTasks.filter(
    (task) => task.status === 'uploading',
  ).length;

  const updateUploadTask = useCallback(
    (
      conversationId: string,
      taskId: string,
      patch: Partial<Pick<UploadTask, 'status' | 'progress' | 'error'>>,
    ) => {
      setUploadTasksByConversation((prev) => {
        const list = prev.get(conversationId);
        if (!list) return prev;
        let matched = false;
        const nextList = list.map((task) => {
          if (task.id !== taskId) return task;
          matched = true;
          return { ...task, ...patch };
        });
        if (!matched) return prev;
        const next = new Map(prev);
        next.set(conversationId, nextList);
        return next;
      });
    },
    [],
  );

  const removeUploadTask = useCallback((conversationId: string, taskId: string) => {
    setUploadTasksByConversation((prev) => {
      const list = prev.get(conversationId);
      if (!list) return prev;
      const nextList = list.filter((task) => task.id !== taskId);
      if (nextList.length === list.length) return prev;
      const next = new Map(prev);
      if (nextList.length === 0) next.delete(conversationId);
      else next.set(conversationId, nextList);
      return next;
    });
  }, []);

  const addStagedAttachments = useCallback(
    (conversationId: string, attachments: AttachmentInfo[]) => {
      setStagedByConversation((prev) => {
        const next = new Map(prev);
        if (attachments.length === 0) {
          next.delete(conversationId);
        } else {
          next.set(conversationId, [
            ...(next.get(conversationId) ?? []),
            ...attachments,
          ]);
        }
        return next;
      });
    },
    [],
  );

  const replaceStagedAttachments = useCallback(
    (conversationId: string, attachments: AttachmentInfo[]) => {
      setStagedByConversation((prev) => {
        if (attachments.length === 0) {
          if (!prev.has(conversationId)) return prev;
          const next = new Map(prev);
          next.delete(conversationId);
          return next;
        }
        const next = new Map(prev);
        next.set(conversationId, attachments);
        return next;
      });
    },
    [],
  );

  const clearStagedAttachments = useCallback(
    (conversationId: string) => {
      replaceStagedAttachments(conversationId, []);
    },
    [replaceStagedAttachments],
  );

  const runUploadTask = useCallback(
    async (
      conversationId: string,
      file: File,
      existingTaskId?: string,
    ): Promise<boolean> => {
      const taskId = existingTaskId ?? newUploadTaskId();
      const controller = new AbortController();
      uploadControllersRef.current.set(taskId, { controller, conversationId });
      const task: UploadTask = {
        id: taskId,
        conversationId,
        name: file.name || '附件',
        file,
        status: 'uploading',
        progress: 0,
      };
      setUploadTasksByConversation((prev) => {
        const list = prev.get(conversationId) ?? [];
        const exists = list.some((item) => item.id === taskId);
        const nextList = exists
          ? list.map((item) => (item.id === taskId ? task : item))
          : [...list, task];
        const next = new Map(prev);
        next.set(conversationId, nextList);
        return next;
      });
      let lastPercent = -1;
      try {
        const attachment = await backend.uploadAttachment(
          conversationId,
          file,
          controller.signal,
          (fraction) => {
            const percent = Math.min(99, Math.round(fraction * 100));
            if (percent === lastPercent) return;
            lastPercent = percent;
            updateUploadTask(conversationId, taskId, { progress: percent });
          },
        );
        uploadControllersRef.current.delete(taskId);
        removeUploadTask(conversationId, taskId);
        addStagedAttachments(conversationId, [attachment]);
        return true;
      } catch (error) {
        uploadControllersRef.current.delete(taskId);
        if (controller.signal.aborted) {
          removeUploadTask(conversationId, taskId);
          return false;
        }
        const errorMessage = describeError(error);
        updateUploadTask(conversationId, taskId, {
          status: 'error',
          error: errorMessage,
        });
        message.error(`${file.name || '附件'}: ${errorMessage}`);
        return true;
      }
    },
    [addStagedAttachments, backend, message, removeUploadTask, updateUploadTask],
  );

  const retryUploadTask = useCallback(
    (task: UploadTask) => {
      void runUploadTask(task.conversationId, task.file, task.id);
    },
    [runUploadTask],
  );

  const cancelUploadTask = useCallback(
    (task: UploadTask) => {
      const entry = uploadControllersRef.current.get(task.id);
      if (entry) {
        uploadControllersRef.current.delete(task.id);
        entry.controller.abort();
      }
      removeUploadTask(task.conversationId, task.id);
    },
    [removeUploadTask],
  );

  const handleFiles = useCallback(
    async (files: FileList | File[]) => {
      const conversationId = activeIdRef.current;
      if (!conversationId) {
        message.warning('请先选择或新建会话');
        return;
      }
      const list = Array.from(files);
      for (const file of list) {
        const keepGoing = await runUploadTask(conversationId, file);
        if (!keepGoing) break;
      }
    },
    [message, runUploadTask],
  );

  const abortUploadsForConversation = useCallback((conversationId: string) => {
    for (const [taskId, entry] of [...uploadControllersRef.current]) {
      if (entry.conversationId !== conversationId) continue;
      uploadControllersRef.current.delete(taskId);
      entry.controller.abort();
    }
  }, []);

  const abortAllUploads = useCallback(() => {
    for (const entry of [...uploadControllersRef.current.values()]) {
      entry.controller.abort();
    }
    uploadControllersRef.current.clear();
  }, []);

  const clearConversationAttachments = useCallback(
    (conversationId: string) => {
      abortUploadsForConversation(conversationId);
      clearStagedAttachments(conversationId);
      setUploadTasksByConversation((prev) => {
        if (!prev.has(conversationId)) return prev;
        const next = new Map(prev);
        next.delete(conversationId);
        return next;
      });
    },
    [abortUploadsForConversation, clearStagedAttachments],
  );

  const resetAttachments = useCallback(() => {
    abortAllUploads();
    setStagedByConversation(new Map());
    setUploadTasksByConversation(new Map());
  }, [abortAllUploads]);

  useEffect(
    () => () => {
      abortAllUploads();
    },
    [abortAllUploads],
  );

  return {
    activeStagedAttachments,
    activeUploadTasks,
    activeUploading,
    getStagedAttachments: (conversationId: string) =>
      stagedByConversation.get(conversationId) ?? [],
    hasActiveUploads: (conversationId: string) =>
      (uploadTasksByConversation.get(conversationId) ?? []).some(
        (task) => task.status === 'uploading',
      ),
    handleFiles,
    retryUploadTask,
    cancelUploadTask,
    replaceStagedAttachments,
    clearStagedAttachments,
    clearConversationAttachments,
    resetAttachments,
  };
}
