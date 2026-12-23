import { act, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { pollingRetryDelay, usePolling } from './usePolling';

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

async function flushMicrotasks(): Promise<void> {
  await act(async () => {
    await Promise.resolve();
  });
}

function setHidden(value: boolean): void {
  hidden = value;
  act(() => {
    document.dispatchEvent(new Event('visibilitychange'));
  });
}

describe('pollingRetryDelay', () => {
  it('backs off exponentially and caps at 30s', () => {
    expect(pollingRetryDelay(1)).toBe(2000);
    expect(pollingRetryDelay(2)).toBe(4000);
    expect(pollingRetryDelay(3)).toBe(8000);
    expect(pollingRetryDelay(4)).toBe(16000);
    expect(pollingRetryDelay(5)).toBe(30000);
    expect(pollingRetryDelay(10)).toBe(30000);
    expect(pollingRetryDelay(0)).toBe(2000);
  });
});

describe('usePolling', () => {
  it('runs immediately and repeats with the returned delay and attempt counter', async () => {
    const task = vi.fn(async (_signal: AbortSignal, attempt: number) => {
      return attempt < 3 ? 500 : null;
    });
    renderHook(() => usePolling(task, true, 'key'));
    await flushMicrotasks();
    expect(task).toHaveBeenCalledTimes(1);
    expect(task.mock.calls[0]?.[1]).toBe(1);
    expect(task.mock.calls[0]?.[0]).toBeInstanceOf(AbortSignal);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(499);
    });
    expect(task).toHaveBeenCalledTimes(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    await flushMicrotasks();
    expect(task).toHaveBeenCalledTimes(2);
    expect(task.mock.calls[1]?.[1]).toBe(2);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(500);
    });
    await flushMicrotasks();
    expect(task).toHaveBeenCalledTimes(3);
    expect(task.mock.calls[2]?.[1]).toBe(3);
    expect(vi.getTimerCount()).toBe(0);

    // Returning null stops polling; visibility changes must not restart it.
    setHidden(true);
    setHidden(false);
    await flushMicrotasks();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10_000);
    });
    expect(task).toHaveBeenCalledTimes(3);
  });

  it('pauses while hidden and resumes immediately when visible unless stopped', async () => {
    const task = vi.fn<(_signal: AbortSignal, attempt: number) => Promise<number | null>>(
      async () => 1000,
    );
    const { rerender } = renderHook(
      ({ enabled, restartKey }) => usePolling(task, enabled, restartKey),
      { initialProps: { enabled: true, restartKey: 'a' } },
    );
    await flushMicrotasks();
    expect(task).toHaveBeenCalledTimes(1);

    setHidden(true);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(task).toHaveBeenCalledTimes(1);
    expect(vi.getTimerCount()).toBe(0);

    setHidden(false);
    await flushMicrotasks();
    expect(task).toHaveBeenCalledTimes(2);
    expect(task.mock.calls[1]?.[1]).toBe(2);

    // A restartKey change resets attempt and starts a fresh immediate poll.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000);
    });
    await flushMicrotasks();
    expect(task).toHaveBeenCalledTimes(3);
    rerender({ enabled: true, restartKey: 'b' });
    await flushMicrotasks();
    expect(task).toHaveBeenCalledTimes(4);
    expect(task.mock.calls[3]?.[1]).toBe(1);

    rerender({ enabled: false, restartKey: 'b' });
    expect(vi.getTimerCount()).toBe(0);
    setHidden(true);
    setHidden(false);
    await flushMicrotasks();
    expect(task).toHaveBeenCalledTimes(4);
  });

  it('backs off after failures instead of stopping or rejecting', async () => {
    const task = vi.fn(async (_signal: AbortSignal, attempt: number) => {
      if (attempt === 1) throw new Error('temporary');
      return attempt === 2 ? 100 : null;
    });
    renderHook(() => usePolling(task, true, 'retry'));
    await flushMicrotasks();
    expect(task).toHaveBeenCalledTimes(1);
    expect(vi.getTimerCount()).toBe(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(pollingRetryDelay(1) - 1);
    });
    expect(task).toHaveBeenCalledTimes(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    await flushMicrotasks();
    expect(task).toHaveBeenCalledTimes(2);
    expect(task.mock.calls[1]?.[1]).toBe(2);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(100);
    });
    await flushMicrotasks();
    expect(task).toHaveBeenCalledTimes(3);
    expect(task.mock.calls[2]?.[1]).toBe(3);
  });

  it('aborts in-flight work and ignores late results after unmount', async () => {
    const holder: { resolve: ((value: number | null) => void) | null } = { resolve: null };
    const task = vi.fn(
      (signal: AbortSignal) =>
        new Promise<number | null>((resolve) => {
          holder.resolve = resolve;
          signal.addEventListener('abort', () => {
            holder.resolve = null;
          });
        }),
    );
    const { unmount } = renderHook(() => usePolling(task, true, 'unmount'));
    await flushMicrotasks();
    const signal = task.mock.calls[0]?.[0] as AbortSignal;
    expect(signal.aborted).toBe(false);

    unmount();
    expect(signal.aborted).toBe(true);
    expect(vi.getTimerCount()).toBe(0);

    // Even if the task resolves after unmount, no new timer is scheduled.
    holder.resolve?.(50);
    await flushMicrotasks();
    expect(vi.getTimerCount()).toBe(0);
  });
});
