import { act, renderHook } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { useSubagents } from './useSubagents';
import type { GatewayBackend } from '../gatewayBackend';

describe('useSubagents selection retry', () => {
  it('bumps the reload token even when reselecting the same subagent and clears stale detail', () => {
    const backend = {
      listSubagents: vi.fn(),
      getSubagent: vi.fn(),
    } as unknown as GatewayBackend;
    const activeIdRef = { current: 'c1' };
    const onError = vi.fn();
    const { result } = renderHook(() => useSubagents({ backend, activeIdRef, onError }));

    expect(result.current.reloadToken).toBe(0);
    act(() => result.current.selectAndReload('s1'));
    expect(result.current.selectedId).toBe('s1');
    expect(result.current.reloadToken).toBe(1);
    expect(result.current.detail).toBeNull();
    expect(result.current.detailError).toBeNull();
    expect(result.current.detailLoading).toBe(true);

    act(() => {
      result.current.setSubagentDetail({ subagent: { subagentId: 's1' } } as never);
      result.current.setSubagentError('failed once');
    });
    act(() => result.current.selectAndReload('s1'));
    expect(result.current.selectedId).toBe('s1');
    expect(result.current.reloadToken).toBe(2);
    expect(result.current.detail).toBeNull();
    expect(result.current.detailError).toBeNull();
    expect(result.current.detailLoading).toBe(true);

    act(() => {
      result.current.setSubagentError('still failed');
      result.current.setSubagentDetail({ subagent: { subagentId: 's1' } } as never);
    });
    act(() => result.current.retry());
    expect(result.current.reloadToken).toBe(3);
    expect(result.current.detail).toBeNull();
    expect(result.current.detailError).toBeNull();
    expect(result.current.historyLoading).toBe(false);
  });

  it('ignores list responses from a conversation that is no longer active', async () => {
    let resolveList: ((value: { subagents: never[]; runningCount: number }) => void) | null = null;
    const listSubagents = vi.fn(
      () =>
        new Promise<{ subagents: never[]; runningCount: number }>((resolve) => {
          resolveList = resolve;
        }),
    );
    const backend = { listSubagents, getSubagent: vi.fn() } as unknown as GatewayBackend;
    const activeIdRef = { current: 'c1' as string | null };
    const { result } = renderHook(() =>
      useSubagents({ backend, activeIdRef, onError: vi.fn() }),
    );
    let pending: Promise<void> | null = null;
    act(() => {
      pending = result.current.refresh();
    });
    activeIdRef.current = 'c2';
    await act(async () => {
      resolveList?.({ subagents: [], runningCount: 0 });
      await pending;
    });
    expect(result.current.subagents).toEqual([]);
    // Neither data nor the loading flag from the stale conversation is applied.
    expect(result.current.loading).toBe(true);
  });
});
