import type { Dispatch, SetStateAction } from 'react';
import type { GatewayBackend } from '../gatewayBackend';
import type {
  BackgroundProcessInfo,
  SubagentDetailResult,
  SubagentInfo,
} from '../types';
import { isSubagentActive } from '../subagentFormat';
import { pollingRetryDelay, usePolling } from '../usePolling';
import { describeError, isNotFoundError } from '../utils/errors';

const SUBAGENT_PAGE_SIZE = 50;

function sameLiveInfo(a: SubagentInfo['live'], b: SubagentInfo['live']): boolean {
  if (!a || !b) return !a && !b;
  return (
    a.cachedTokens === b.cachedTokens &&
    a.completionTokens === b.completionTokens &&
    a.contextTokens === b.contextTokens &&
    a.estimatedCostUsd === b.estimatedCostUsd &&
    a.iteration === b.iteration &&
    a.lastText === b.lastText &&
    a.lastTool === b.lastTool &&
    a.lastToolPreview === b.lastToolPreview &&
    a.maxIterations === b.maxIterations &&
    a.model === b.model &&
    a.promptTokens === b.promptTokens &&
    a.requests === b.requests &&
    a.runningSeconds === b.runningSeconds &&
    a.toolCount === b.toolCount &&
    a.retry?.attempt === b.retry?.attempt &&
    a.retry?.delayMs === b.retry?.delayMs &&
    a.retry?.maxAttempts === b.retry?.maxAttempts &&
    a.retry?.reason === b.retry?.reason
  );
}

function sameSubagentResult(
  a: SubagentInfo['result'],
  b: SubagentInfo['result'],
): boolean {
  if (!a || !b) return !a && !b;
  return (
    a.apiCalls === b.apiCalls &&
    a.cachedTokens === b.cachedTokens &&
    a.completionTokens === b.completionTokens &&
    a.costUsd === b.costUsd &&
    a.durationSeconds === b.durationSeconds &&
    a.error === b.error &&
    a.errorFullPath === b.errorFullPath &&
    a.exitReason === b.exitReason &&
    a.missedSteer === b.missedSteer &&
    a.missedSteerFullPath === b.missedSteerFullPath &&
    a.model === b.model &&
    a.promptTokens === b.promptTokens &&
    a.status === b.status &&
    a.summary === b.summary &&
    a.summaryFullPath === b.summaryFullPath &&
    a.summaryTruncated === b.summaryTruncated &&
    a.truncated === b.truncated
  );
}

function sameSubagentList(prev: SubagentInfo[], next: SubagentInfo[]): boolean {
  if (prev.length !== next.length) return false;
  return prev.every((left, index) => {
    const right = next[index];
    return (
      right !== undefined &&
      left.subagentId === right.subagentId &&
      left.childSessionId === right.childSessionId &&
      left.delegationId === right.delegationId &&
      left.delegationStatus === right.delegationStatus &&
      left.goal === right.goal &&
      left.model === right.model &&
      left.status === right.status &&
      left.taskIndex === right.taskIndex &&
      left.updatedAt === right.updatedAt &&
      sameLiveInfo(left.live, right.live) &&
      sameSubagentResult(left.result, right.result)
    );
  });
}

function sameProcessList(
  prev: BackgroundProcessInfo[],
  next: BackgroundProcessInfo[],
): boolean {
  if (prev.length !== next.length) return false;
  return prev.every((left, index) => {
    const right = next[index];
    return (
      right !== undefined &&
      left.id === right.id &&
      left.command === right.command &&
      left.status === right.status &&
      left.pid === right.pid &&
      left.exitCode === right.exitCode &&
      left.startedAt === right.startedAt
    );
  });
}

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
    messages: [...older, ...next.messages],
    hasMore: prev.hasMore,
    nextBeforeSeq: prev.nextBeforeSeq,
  };
}

type AppAuthState = 'checking' | 'login' | 'unavailable' | 'ready';
type AppView = 'chat' | 'cron' | 'settings';

interface UseConversationPollingOptions {
  backend: GatewayBackend;
  authState: AppAuthState;
  view: AppView;
  activeId: string | null;
  detailRunning: boolean;
  selectedSubagentId: string | null;
  setSubagents: Dispatch<SetStateAction<SubagentInfo[]>>;
  setSubagentsLoading: Dispatch<SetStateAction<boolean>>;
  setProcesses: Dispatch<SetStateAction<BackgroundProcessInfo[]>>;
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
  setSubagents,
  setSubagentsLoading,
  setProcesses,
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
          sameSubagentList(prev, result.subagents) ? prev : result.subagents,
        );
        setSubagentsLoading(false);
        const active =
          result.runningCount > 0 ||
          result.subagents.some((item) => isSubagentActive(item.status) || Boolean(item.live));
        if (active) return 1000;
        return detailRunning ? 2000 : null;
      } catch (error) {
        if (signal.aborted) return null;
        setSubagentsLoading(false);
        if (isNotFoundError(error)) {
          setSubagents([]);
          return null;
        }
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
          sameProcessList(prev, result.processes) ? prev : result.processes,
        );
        const active =
          result.runningCount > 0 ||
          result.processes.some((item) => item.status === 'running');
        if (active) return 1000;
        return detailRunning ? 2000 : null;
      } catch (error) {
        if (signal.aborted) return null;
        if (isNotFoundError(error)) {
          setProcesses([]);
          return null;
        }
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
          SUBAGENT_PAGE_SIZE,
          signal,
        );
        if (signal.aborted) return null;
        setSubagentDetail((prev) => mergeSubagentDetail(prev, result));
        setSubagentError(null);
        setSubagentLoading(false);
        const live =
          Boolean(result.subagent.live) ||
          result.subagent.status === 'running' ||
          result.subagent.status === 'stopping';
        return live ? 1000 : null;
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
    `${activeId ?? ''}:${selectedSubagentId ?? ''}`,
  );
}
