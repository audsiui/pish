import { act, renderHook } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { useNotifications } from './useNotifications';
import type { GatewayBackend } from '../gatewayBackend';

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe('useNotifications refresh guarding', () => {
  it('aborts and ignores superseded refresh responses and reset clears in-flight results', async () => {
    const requests: Array<{
      deferred: ReturnType<typeof deferred<{ notifications: Array<{ id: string }>; unreadCount: number }>>;
      signal: AbortSignal | undefined;
    }> = [];
    const listNotifications = vi.fn((_params?: unknown, signal?: AbortSignal) => {
      const next = deferred<{ notifications: Array<{ id: string }>; unreadCount: number }>();
      requests.push({ deferred: next, signal });
      return next.promise;
    });
    const backend = { listNotifications } as unknown as GatewayBackend;
    const message = { error: vi.fn() };
    const { result } = renderHook(() => useNotifications(backend, message));

    let first: Promise<void> | null = null;
    let second: Promise<void> | null = null;
    act(() => {
      first = result.current.refresh();
      second = result.current.refresh();
    });
    expect(requests).toHaveLength(2);
    expect(requests[0]?.signal?.aborted).toBe(true);
    expect(requests[1]?.signal?.aborted).toBe(false);
    expect(result.current.loading).toBe(true);

    await act(async () => {
      requests[1]?.deferred.resolve({
        notifications: [{ id: 'new' }],
        unreadCount: 3,
      } as never);
      requests[0]?.deferred.resolve({
        notifications: [{ id: 'stale' }],
        unreadCount: 99,
      } as never);
      await Promise.all([first, second]);
    });
    expect(result.current.overlay.notifications.map((item) => item.id)).toEqual(['new']);
    expect(result.current.unreadCount).toBe(3);
    expect(result.current.loading).toBe(false);

    let third: Promise<void> | null = null;
    act(() => {
      third = result.current.refresh();
    });
    expect(requests).toHaveLength(3);
    act(() => {
      result.current.reset();
    });
    expect(requests[2]?.signal?.aborted).toBe(true);
    await act(async () => {
      requests[2]?.deferred.resolve({
        notifications: [{ id: 'after-reset' }],
        unreadCount: 5,
      } as never);
      await third;
    });
    expect(result.current.overlay.notifications).toEqual([]);
    expect(result.current.unreadCount).toBe(0);
  });
});
