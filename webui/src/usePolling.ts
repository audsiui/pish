import { useEffect, useEffectEvent } from 'react';

type PollTask = (signal: AbortSignal, attempt: number) => Promise<number | null>;

export function pollingRetryDelay(attempt: number): number {
  return Math.min(30_000, 2_000 * 2 ** Math.min(Math.max(attempt - 1, 0), 4));
}

/**
 * Runs `task` immediately, then repeats after the delay it resolves to.
 * Resolving `null` stops polling until `enabled` or `restartKey` changes.
 * Polling pauses while the page is hidden and resumes immediately when the
 * tab becomes visible again. `attempt` restarts at 1 for every effect run.
 */
export function usePolling(task: PollTask, enabled: boolean, restartKey: string): void {
  const runTask = useEffectEvent(task);

  useEffect(() => {
    if (!enabled) return;

    let disposed = false;
    let loading = false;
    let attempt = 0;
    let timer: number | undefined;
    const controller = new AbortController();

    function clearTimer() {
      if (timer === undefined) return;
      window.clearTimeout(timer);
      timer = undefined;
    }

    function schedule(delay: number) {
      if (disposed || controller.signal.aborted || document.hidden) return;
      clearTimer();
      timer = window.setTimeout(() => void load(), delay);
    }

    async function load() {
      if (disposed || loading) return;
      clearTimer();
      loading = true;
      attempt += 1;
      try {
        const delay = await runTask(controller.signal, attempt);
        if (!disposed && delay !== null) schedule(delay);
      } catch {
        // A task that throws should back off instead of becoming an unhandled rejection.
        if (!disposed) schedule(pollingRetryDelay(attempt));
      } finally {
        loading = false;
      }
    }

    const onVisibility = () => {
      if (document.hidden) clearTimer();
      else void load();
    };

    document.addEventListener('visibilitychange', onVisibility);
    void load();
    return () => {
      disposed = true;
      controller.abort();
      clearTimer();
      document.removeEventListener('visibilitychange', onVisibility);
    };
  }, [enabled, restartKey]);
}
