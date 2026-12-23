import { act, renderHook, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { useResource } from './useResource';

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe('useResource', () => {
  it('loads initial data and reports ok + error results distinctly', async () => {
    const fetcher = vi
      .fn<(signal: AbortSignal) => Promise<string>>()
      .mockResolvedValueOnce('first')
      .mockRejectedValueOnce(new Error('boom'));
    const { result } = renderHook(() => useResource(fetcher, 'key'));
    await waitFor(() => expect(result.current.data).toBe('first'));
    expect(result.current.loading).toBe(false);
    expect(result.current.error).toBeNull();

    let outcome: Awaited<ReturnType<typeof result.current.reload>> | null = null;
    await act(async () => {
      outcome = await result.current.reload();
    });
    expect(outcome).toEqual({ status: 'error', error: expect.any(Error) });
    expect(result.current.error).toBe('boom');
    expect(result.current.data).toBe('first');

    fetcher.mockResolvedValueOnce('second');
    await act(async () => {
      outcome = await result.current.retry();
    });
    expect(outcome).toEqual({ status: 'ok', data: 'second' });
    expect(result.current.data).toBe('second');
    expect(result.current.error).toBeNull();
  });

  it('returns stale instead of error when a reload is superseded by a newer request', async () => {
    // pending[0] is the initial auto-load; pending[1] is superseded; pending[2] wins.
    const pending = [deferred<string>(), deferred<string>(), deferred<string>()];
    let call = 0;
    const fetcher = vi.fn((_signal: AbortSignal) => pending[call++]!.promise);
    const { result } = renderHook(() => useResource(fetcher, 'key'));
    await waitFor(() => expect(fetcher).toHaveBeenCalledTimes(1));
    const first = result.current.reload();
    const second = result.current.reload();

    // The superseded first reload fails after the second started.
    await act(async () => {
      pending[2]?.resolve('second');
      pending[1]?.reject(new Error('late failure'));
      const [firstOutcome, secondOutcome] = await Promise.all([first, second]);
      expect(firstOutcome).toEqual({ status: 'stale' });
      expect(secondOutcome).toEqual({ status: 'ok', data: 'second' });
    });
    expect(result.current.error).toBeNull();
    expect(result.current.data).toBe('second');
  });

  it('marks aborted/disposed requests stale and honors ignoreError', async () => {
    const first = deferred<string>();
    const fetcher = vi.fn((_signal: AbortSignal) => first.promise);
    const ignoreError = vi.fn(() => true);
    const onError = vi.fn();
    const { result, unmount } = renderHook(() =>
      useResource(fetcher, 'key', { ignoreError, onError }),
    );
    await waitFor(() => expect(fetcher).toHaveBeenCalledTimes(1));

    let outcome: Awaited<ReturnType<typeof result.current.reload>> | null = null;
    const pending = result.current.reload();
    await act(async () => {
      first.reject(new Error('auth'));
      outcome = await pending;
    });
    expect(outcome).toEqual({ status: 'stale' });
    expect(onError).toHaveBeenCalledTimes(1);
    expect(result.current.error).toBeNull();

    const never = deferred<string>();
    fetcher.mockImplementationOnce(() => never.promise);
    let late: Awaited<ReturnType<typeof result.current.reload>> | null = null;
    act(() => {
      void result.current.reload().then((value) => {
        late = value;
      });
    });
    unmount();
    await act(async () => {
      never.resolve('too late');
      await Promise.resolve();
    });
    expect(late).toEqual({ status: 'stale' });
  });
});
