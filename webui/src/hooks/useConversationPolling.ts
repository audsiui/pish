import type { Dispatch, SetStateAction } from 'react';
import type { GatewayBackend } from '../gatewayBackend';
import type {
  AppAuthState,
  AppView,
  BackgroundProcessInfo,
  SubagentDetailResult,
  SubagentInfo,
} from '../types';
import { PAGE_SIZE } from '../constants';
import { isProcessRunning } from '../processFormat';
import { isSubagentActive } from '../subagentFormat';
import { pollingRetryDelay, usePolling } from '../usePolling';
import { deepEqual } from '../utils/compare';
import { describeError, isNotFoundError } from '../utils/errors';
import { mergeOlderMessages } from '../utils/messages';

const IDLE_POLL_MS = 30_000;

function mergeSubagentDetail(
  prev: SubagentDetailResult | null,
  next: SubagentDetailResult,
): SubagentDetailResult {
  if (!prev || prev.subagent.subagentId !== next.subagent.subagentId) return next;
  const latestIds = new Set(next.messages.map((item) => item.id));
  const older = prev.messages.filter((item) => !latestIds.has(item.id));
  if (older.length === 0) return next;
  return {
    ...next,
    messages: mergeOlderMessages(next.messages, older),
    hasMore: prev.hasMore,
    nextBeforeSeq: prev.nextBeforeSeq,
  };
}

interface UseConversationPollingOptions {
  backend: GatewayBackend;
  authState: AppAuthState;
  view: AppView;
  activeId: string | null;
  detailRunning: boolean;
  selectedSubagentId: string | null;
  subagentReloadToken: number;
  setSubagents: Dispatch<SetStateAction<SubagentInfo[]>>;
  setSubagentsLoading: Dispatch<SetStateAction<boolean>>;
  setSubagentsError: Dispatch<SetStateAction<string | null>>;
  setProcesses: Dispatch<SetStateAction<BackgroundProcessInfo[]>>;
  setProcessesError: Dispatch<SetStateAction<string | null>>;
  setSubagentDetail: Dispatch<SetStateAction<SubagentDetailResult | null>>;
  setSubagentError: Dispatch<SetStateAction<string | null>>;
  setSubagentLoading: Dispatch<SetStateAction<boolean>>;
}

export function useConversationPolling({
  backend,
  authState,
  view,
  activeId,
  detailRunning,
  selectedSubagentId,
  subagentReloadToken,
  setSubagents,
  setSubagentsLoading,
  setSubagentsError,
  setProcesses,
  setProcessesError,
  setSubagentDetail,
  setSubagentError,
  setSubagentLoading,
}: UseConversationPollingOptions): void {
  usePolling(
    async (signal, attempt) => {
      if (!activeId) return null;
      try {
        const result = await backend.listSubagents(activeId, signal);
        if (signal.aborted) return null;
        setSubagents((prev) =>
          deepEqual(prev, result.subagents) ? prev : result.subagents,
        );
        setSubagentsError(null);
        setSubagentsLoading(false);
        const active = result.subagents.some((item) => isSubagentActive(item.status));
        if (active) return 1000;
        if (detailRunning) return 2000;
        // Slow idle fallback so background work started outside the current
        // turn still surfaces without keeping the fast active cadence.
        return IDLE_POLL_MS;
      } catch (error) {
        if (signal.aborted) return null;
        setSubagentsLoading(false);
        if (isNotFoundError(error)) {
          setSubagents([]);
          setSubagentsError(null);
          return null;
        }
        setSubagentsError(describeError(error));
        return pollingRetryDelay(attempt);
      }
    },
    authState === 'ready' && view === 'chat' && Boolean(activeId),
    `${activeId ?? ''}:${detailRunning}`,
  );

  usePolling(
    async (signal, attempt) => {
      if (!activeId) return null;
      try {
        const result = await backend.listProcesses(activeId, signal);
        if (signal.aborted) return null;
        setProcesses((prev) =>
          deepEqual(prev, result.processes) ? prev : result.processes,
        );
        setProcessesError(null);
        const active = result.processes.some((item) => isProcessRunning(item.status));
        if (active) return 1000;
        if (detailRunning) return 2000;
        return IDLE_POLL_MS;
      } catch (error) {
        if (signal.aborted) return null;
        if (isNotFoundError(error)) {
          setProcesses([]);
          setProcessesError(null);
          return null;
        }
        setProcessesError(describeError(error));
        return pollingRetryDelay(attempt);
      }
    },
    authState === 'ready' && view === 'chat' && Boolean(activeId),
    `${activeId ?? ''}:${detailRunning}`,
  );

  usePolling(
    async (signal, attempt) => {
      if (!activeId || !selectedSubagentId) return null;
      try {
        const result = await backend.getSubagent(
          activeId,
          selectedSubagentId,
          null,
          PAGE_SIZE.subagents,
          signal,
        );
        if (signal.aborted) return null;
        setSubagentDetail((prev) => mergeSubagentDetail(prev, result));
        setSubagentError(null);
        setSubagentLoading(false);
        const active = isSubagentActive(result.subagent.status);
        return active ? 1000 : null;
      } catch (error) {
        if (signal.aborted) return null;
        setSubagentLoading(false);
        if (attempt === 1) {
          setSubagentDetail(null);
          setSubagentError(describeError(error));
          return null;
        }
        if (isNotFoundError(error)) {
          setSubagentError(describeError(error));
          return null;
        }
        return pollingRetryDelay(attempt);
      }
    },
    authState === 'ready' &&
      view === 'chat' &&
      Boolean(activeId) &&
      Boolean(selectedSubagentId),
    `${activeId ?? ''}:${selectedSubagentId ?? ''}:${subagentReloadToken}`,
  );
}
