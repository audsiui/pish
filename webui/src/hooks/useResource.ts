import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type Dispatch,
  type SetStateAction,
} from 'react';
import { describeError } from '../utils/errors';

export interface ResourceReloadOptions {
  /** Refresh without toggling the loading indicator (keeps old content visible). */
  quiet?: boolean;
  /** Keep the previous error visible until this request succeeds. */
  keepError?: boolean;
}

export interface ResourceOptions<T> {
  enabled?: boolean;
  initialLoading?: boolean;
  errorText?: (error: unknown) => string;
  onSuccess?: (data: T) => void;
  onError?: (error: unknown) => void;
  /** Skip rendering an error (e.g. auth loss is handled globally). */
  ignoreError?: (error: unknown) => boolean;
  /** Clear the previous data as soon as a non-quiet reload starts. */
  resetOnReload?: boolean;
  /** Clear data/error/loading when `enabled` turns false (e.g. no selection). */
  clearWhenDisabled?: boolean;
}

/**
 * Distinguishes a real failure from a request that was superseded, aborted or
 * finished after unmount. Callers should only show failure feedback for
 * `'error'`; `'stale'` results are intentionally silent.
 */
export type ResourceReloadResult<T> =
  | { status: 'ok'; data: T }
  | { status: 'error'; error: unknown }
  | { status: 'stale' };

export interface Resource<T> {
  data: T | null;
  loading: boolean;
  error: string | null;
  setData: Dispatch<SetStateAction<T | null>>;
  setLoading: Dispatch<SetStateAction<boolean>>;
  setError: Dispatch<SetStateAction<string | null>>;
  reload: (options?: ResourceReloadOptions) => Promise<ResourceReloadResult<T>>;
  retry: () => Promise<ResourceReloadResult<T>>;
  /** True once the owning component unmounted; skips stale mutation updates. */
  isDisposed: () => boolean;
}

/**
 * Minimal server-state resource hook: owns data/loading/error, guards against
 * disposed components and out-of-order responses, and exposes reload/retry.
 */
export function useResource<T>(
  fetcher: (signal: AbortSignal) => Promise<T>,
  restartKey: string,
  options: ResourceOptions<T> = {},
): Resource<T> {
  const enabled = options.enabled ?? true;
  const [data, setData] = useState<T | null>(null);
  const [loading, setLoading] = useState(options.initialLoading ?? true);
  const [error, setError] = useState<string | null>(null);
  const mountedRef = useRef(true);
  const seqRef = useRef(0);
  const controllerRef = useRef<AbortController | null>(null);
  const fetcherRef = useRef(fetcher);
  const optionsRef = useRef(options);

  useEffect(() => {
    fetcherRef.current = fetcher;
    optionsRef.current = options;
  });

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      seqRef.current += 1;
      controllerRef.current?.abort();
      controllerRef.current = null;
    };
  }, []);

  const reload = useCallback(async (
    reloadOptions?: ResourceReloadOptions,
  ): Promise<ResourceReloadResult<T>> => {
    const seq = ++seqRef.current;
    controllerRef.current?.abort();
    const controller = new AbortController();
    controllerRef.current = controller;
    if (!reloadOptions?.quiet) {
      setLoading(true);
      if (optionsRef.current.resetOnReload) setData(null);
    }
    if (!reloadOptions?.keepError) setError(null);
    const stale = (): ResourceReloadResult<T> => ({ status: 'stale' });
    try {
      const next = await fetcherRef.current(controller.signal);
      if (!mountedRef.current || seq !== seqRef.current) return stale();
      setData(next);
      setError(null);
      optionsRef.current.onSuccess?.(next);
      return { status: 'ok', data: next };
    } catch (thrown) {
      if (controller.signal.aborted || !mountedRef.current || seq !== seqRef.current) {
        return stale();
      }
      optionsRef.current.onError?.(thrown);
      if (optionsRef.current.ignoreError?.(thrown)) return stale();
      const message = (optionsRef.current.errorText ?? ((err: unknown) => describeError(err)))(
        thrown,
      );
      setError(message);
      return { status: 'error', error: thrown };
    } finally {
      if (mountedRef.current && seq === seqRef.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (!enabled) return;
    // The initial/key-change fetch intentionally flips loading synchronously.
    // eslint-disable-next-line react/set-state-in-effect
    void reload();
    return () => {
      seqRef.current += 1;
      controllerRef.current?.abort();
      controllerRef.current = null;
    };
  }, [enabled, restartKey, reload]);

  const retry = useCallback(() => reload(), [reload]);
  const isDisposed = useCallback(() => !mountedRef.current, []);

  const cleared = !enabled && options.clearWhenDisabled === true;
  return {
    data: cleared ? null : data,
    loading: cleared ? false : loading,
    error: cleared ? null : error,
    setData,
    setLoading,
    setError,
    reload,
    retry,
    isDisposed,
  };
}
