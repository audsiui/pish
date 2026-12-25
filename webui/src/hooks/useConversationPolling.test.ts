import type { Dispatch, SetStateAction } from 'react';
import { act, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useConversationPolling } from './useConversationPolling';
import type { GatewayBackend } from '../gatewayBackend';
import type {
  AppAuthState,
  AppView,
  BackgroundProcessInfo,
  SubagentDetailResult,
  SubagentInfo,
} from '../types';

function spySetter<T>() {
  const fn = vi.fn();
  return { fn, setter: fn as unknown as Dispatch<SetStateAction<T>> };
}

let hidden = false;

beforeEach(() => {
  vi.useFakeTimers();
  hidden = false;
  Object.defineProperty(document, 'hidden', {
    configurable: true,
    get: () => hidden,
  });
});

afterEach(() => {
  vi.useRealTimers();
});

async function flush(): Promise<void> {
  await act(async () => {
    for (let index = 0; index < 6; index += 1) await Promise.resolve();
  });
}

function subagent(id: string, overrides: Partial<SubagentInfo> = {}): SubagentInfo {
  return {
    subagentId: id,
    parentId: 'parent',
    goal: `Goal ${id}`,
    status: 'completed',
    startedAt: '2026-01-01T00:00:00Z',
    updatedAt: '2026-01-01T00:00:00Z',
    ...overrides,
  } as unknown as SubagentInfo;
}

function processInfo(id: string, status: string): BackgroundProcessInfo {
  return {
    id,
    command: 'echo hi',
    status,
    startedAt: '2026-01-01T00:00:00Z',
  } as unknown as BackgroundProcessInfo;
}

function subagentDetail(
  id: string,
  messages: Array<{ id: string; role: 'user'; text: string; at: string }>,
  options: { hasMore?: boolean; nextBeforeSeq?: number | null } = {},
): SubagentDetailResult {
  return {
    subagent: subagent(id),
    messages,
    hasMore: options.hasMore ?? false,
    nextBeforeSeq: options.nextBeforeSeq ?? null,
  } as unknown as SubagentDetailResult;
}

function makeHookProps(backend: Partial<GatewayBackend> & Record<string, unknown>, overrides: Record<string, unknown> = {}) {
  const setters = {
    setSubagents: spySetter<SubagentInfo[]>(),
    setSubagentsLoading: spySetter<boolean>(),
    setSubagentsError: spySetter<string | null>(),
    setProcesses: spySetter<BackgroundProcessInfo[]>(),
    setProcessesError: spySetter<string | null>(),
    setSubagentDetail: spySetter<SubagentDetailResult | null>(),
    setSubagentError: spySetter<string | null>(),
    setSubagentLoading: spySetter<boolean>(),
  };
  return {
    setters,
    props: {
      backend: backend as unknown as GatewayBackend,
      authState: 'ready' as AppAuthState,
      view: 'chat' as AppView,
      activeId: 'c1' as string | null,
      detailRunning: false,
      selectedSubagentId: null as string | null,
      subagentReloadToken: 0,
      setSubagents: setters.setSubagents.setter,
      setSubagentsLoading: setters.setSubagentsLoading.setter,
      setSubagentsError: setters.setSubagentsError.setter,
      setProcesses: setters.setProcesses.setter,
      setProcessesError: setters.setProcessesError.setter,
      setSubagentDetail: setters.setSubagentDetail.setter,
      setSubagentError: setters.setSubagentError.setter,
      setSubagentLoading: setters.setSubagentLoading.setter,
      ...overrides,
    },
  };
}

describe('useConversationPolling', () => {
  it('polls subagents/processes, deep-equals updates and respects running state', async () => {
    const listSubagents = vi.fn();
    const listProcesses = vi.fn();
    const getSubagent = vi.fn();
    const backend = { listSubagents, listProcesses, getSubagent };
    const sub = subagent('s1', { status: 'completed' });
    const proc = processInfo('p1', 'completed');
    listSubagents.mockResolvedValue({ subagents: [sub], runningCount: 0 });
    listProcesses.mockResolvedValue({ processes: [proc], runningCount: 0 });

    const { props, setters } = makeHookProps(backend, { detailRunning: true });
    const { rerender } = renderHook((p) => useConversationPolling(p), {
      initialProps: props,
    });
    await flush();
    expect(listSubagents).toHaveBeenCalledTimes(1);
    expect(listProcesses).toHaveBeenCalledTimes(1);
    expect(setters.setSubagents.fn).toHaveBeenCalledTimes(1);
    expect(setters.setSubagentsError.fn).toHaveBeenCalledWith(null);
    expect(setters.setSubagentsLoading.fn).toHaveBeenCalledWith(false);
    expect(setters.setProcessesError.fn).toHaveBeenCalledWith(null);

    // Since detailRunning=true and nothing is active, the next poll is 2s later.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    await flush();
    expect(listSubagents).toHaveBeenCalledTimes(2);
    expect(listProcesses).toHaveBeenCalledTimes(2);
    // Identical list payloads reuse the previous state reference.
    const subUpdater = setters.setSubagents.fn.mock.calls[1]?.[0] as (prev: SubagentInfo[]) => SubagentInfo[];
    const prevSubagents = [sub];
    expect(subUpdater(prevSubagents)).toBe(prevSubagents);
    const procUpdater = setters.setProcesses.fn.mock.calls[1]?.[0] as (prev: BackgroundProcessInfo[]) => BackgroundProcessInfo[];
    const prevProcesses = [proc];
    expect(procUpdater(prevProcesses)).toBe(prevProcesses);

    // Active subagents switch to the fast 1s cadence.
    listSubagents.mockResolvedValue({
      subagents: [subagent('s1', { status: 'running' })],
      runningCount: 1,
    });
    rerender({ ...props, detailRunning: true });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    await flush();
    expect(listSubagents).toHaveBeenCalledTimes(3);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000);
    });
    await flush();
    expect(listSubagents).toHaveBeenCalledTimes(4);

    // Idle conversations fall back to the slow cadence instead of stopping.
    listSubagents.mockResolvedValue({ subagents: [sub], runningCount: 0 });
    listProcesses.mockResolvedValue({ processes: [proc], runningCount: 0 });
    rerender({ ...props, detailRunning: false });
    await flush();
    expect(listSubagents).toHaveBeenCalledTimes(5);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10_000);
    });
    expect(listSubagents).toHaveBeenCalledTimes(5);
    expect(listProcesses).toHaveBeenCalledTimes(4);
  });

  it('handles not_found and retry backoff for subagent and process polls', async () => {
    const listSubagents = vi.fn();
    const listProcesses = vi.fn();
    const backend = { listSubagents, listProcesses, getSubagent: vi.fn() };
    listSubagents.mockRejectedValueOnce(new Error('transient')).mockResolvedValue({ subagents: [], runningCount: 0 });
    listProcesses.mockRejectedValueOnce({ code: 'not_found' }).mockResolvedValue({ processes: [], runningCount: 0 });
    const { props, setters } = makeHookProps(backend, { detailRunning: true });
    renderHook((p) => useConversationPolling(p), { initialProps: props });
    await flush();

    expect(setters.setSubagentsError.fn).toHaveBeenCalledWith('transient');
    expect(setters.setSubagentsLoading.fn).toHaveBeenCalledWith(false);
    expect(setters.setProcesses.fn).toHaveBeenCalledWith([]);
    expect(setters.setProcessesError.fn).toHaveBeenCalledWith(null);

    // Subagent poll backed off by 2s (attempt 1 failure); process poll stopped.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1999);
    });
    expect(listSubagents).toHaveBeenCalledTimes(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    await flush();
    expect(listSubagents).toHaveBeenCalledTimes(2);
    expect(listProcesses).toHaveBeenCalledTimes(1);
  });

  it('subagent detail: first failure sets error and stops, reload token retries same id, merges older messages', async () => {
    const getSubagent = vi.fn();
    const backend = { listSubagents: vi.fn().mockResolvedValue({ subagents: [], runningCount: 0 }), listProcesses: vi.fn().mockResolvedValue({ processes: [], runningCount: 0 }), getSubagent };
    const first = subagentDetail('s1', [
      { id: 'm1', role: 'user', text: 'older', at: '2026-01-01T00:00:00Z' },
    ], { hasMore: true, nextBeforeSeq: 4 });
    first.subagent = subagent('s1', { status: 'running' });
    getSubagent.mockRejectedValueOnce(new Error('network'));

    const { props, setters } = makeHookProps(backend, {
      selectedSubagentId: 's1',
      subagentReloadToken: 0,
      detailRunning: false,
    });
    const { rerender } = renderHook((p) => useConversationPolling(p), {
      initialProps: props,
    });
    await flush();
    expect(getSubagent).toHaveBeenCalledTimes(1);
    expect(getSubagent.mock.calls[0]?.[0]).toBe('c1');
    expect(getSubagent.mock.calls[0]?.[1]).toBe('s1');
    expect(setters.setSubagentDetail.fn).toHaveBeenCalledWith(null);
    expect(setters.setSubagentError.fn).toHaveBeenCalledWith('network');
    expect(setters.setSubagentLoading.fn).toHaveBeenCalledWith(false);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10_000);
    });
    expect(getSubagent).toHaveBeenCalledTimes(1);

    // Selecting the same subagent again bumps the reload token: a fresh request runs.
    getSubagent.mockResolvedValueOnce(first);
    rerender({ ...props, subagentReloadToken: 1 });
    await flush();
    expect(getSubagent).toHaveBeenCalledTimes(2);
    expect(setters.setSubagentError.fn).toHaveBeenLastCalledWith(null);
    expect(setters.setSubagentLoading.fn).toHaveBeenLastCalledWith(false);

    // Next poll returns newer page with live status; existing older messages are kept.
    const liveNext = subagentDetail(
      's1',
      [{ id: 'm2', role: 'user', text: 'newer', at: '2026-01-01T00:00:01Z' }],
      { hasMore: false, nextBeforeSeq: null },
    );
    liveNext.subagent = subagent('s1', { status: 'running' });
    getSubagent.mockResolvedValueOnce(liveNext);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000);
    });
    await flush();
    expect(getSubagent).toHaveBeenCalledTimes(3);
    const detailUpdater = setters.setSubagentDetail.fn.mock.calls.at(-1)?.[0] as (
      prev: SubagentDetailResult | null,
    ) => SubagentDetailResult | null;
    const merged = detailUpdater(first);
    expect(merged?.messages.map((message) => message.id)).toEqual(['m1', 'm2']);
    expect(merged?.hasMore).toBe(true);
    expect(merged?.nextBeforeSeq).toBe(4);
    // A different subagent id replaces the previous detail instead of merging.
    const other = detailUpdater(subagentDetail('s2', []));
    expect(other?.subagent.subagentId).toBe('s1');
    expect(other?.messages.map((message) => message.id)).toEqual(['m2']);
  });

  it('ignores stale live on terminal rows and falls back to slow idle polling', async () => {
    const listSubagents = vi.fn();
    const listProcesses = vi.fn();
    const backend = { listSubagents, listProcesses, getSubagent: vi.fn() };
    const staleDone = subagent('s1', {
      status: 'completed',
      live: { runningSeconds: 5 } as never,
    });
    const exited = processInfo('p1', 'exited');
    listSubagents.mockResolvedValue({ subagents: [staleDone], runningCount: 0 });
    listProcesses.mockResolvedValue({ processes: [exited], runningCount: 0 });

    const { props } = makeHookProps(backend, { detailRunning: false });
    renderHook((p) => useConversationPolling(p), { initialProps: props });
    await flush();
    expect(listSubagents).toHaveBeenCalledTimes(1);
    expect(listProcesses).toHaveBeenCalledTimes(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1_000);
    });
    await flush();
    // Terminal rows with leftover live data do not trigger the 1s active cadence.
    expect(listSubagents).toHaveBeenCalledTimes(1);
    expect(listProcesses).toHaveBeenCalledTimes(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(29_000);
    });
    await flush();
    // A slow fallback still refreshes intentionally idle conversations.
    expect(listSubagents).toHaveBeenCalledTimes(2);
    expect(listProcesses).toHaveBeenCalledTimes(2);
  });

  it('does nothing when auth is not ready or there is no active conversation', async () => {
    const listSubagents = vi.fn();
    const listProcesses = vi.fn();
    const backend = { listSubagents, listProcesses, getSubagent: vi.fn() };
    const { props } = makeHookProps(backend, { authState: 'checking', activeId: 'c1' });
    const { rerender } = renderHook((p) => useConversationPolling(p), {
      initialProps: props,
    });
    await flush();
    expect(listSubagents).not.toHaveBeenCalled();
    rerender({ ...props, authState: 'ready', activeId: null });
    await flush();
    expect(listSubagents).not.toHaveBeenCalled();
    rerender({ ...props, authState: 'ready', activeId: 'c1' });
    await flush();
    expect(listSubagents).toHaveBeenCalledTimes(1);
  });
});
