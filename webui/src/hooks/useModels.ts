import { useCallback, useEffect, useSyncExternalStore } from 'react';
import type { GatewayBackend } from '../gatewayBackend';
import { describeError } from '../utils/errors';

interface ModelsSnapshot {
  models: string[];
  loading: boolean;
  error: string | null;
  started: boolean;
}

const INITIAL: ModelsSnapshot = { models: [], loading: true, error: null, started: false };

let snapshot: ModelsSnapshot = INITIAL;
let requestSeq = 0;
const listeners = new Set<() => void>();

function publish(patch: Partial<ModelsSnapshot>): void {
  snapshot = { ...snapshot, ...patch };
  for (const listener of [...listeners]) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

function getSnapshot(): ModelsSnapshot {
  return snapshot;
}

export interface ModelRefreshOptions {
  refresh?: boolean;
  apiBase?: string;
  apiKey?: string;
}

async function requestModels(
  backend: GatewayBackend,
  options: ModelRefreshOptions,
): Promise<void> {
  const requestId = ++requestSeq;
  const apiBase = options.apiBase?.trim() || undefined;
  const apiKey = options.apiKey?.trim() || undefined;
  publish({ loading: true, started: true });
  try {
    const result = await backend.listModels({
      refresh: Boolean(options.refresh || apiBase || apiKey),
      ...(apiBase ? { apiBase } : {}),
      ...(apiKey ? { apiKey } : {}),
    });
    if (requestId !== requestSeq) return;
    const error = result.error ?? null;
    publish({
      models: result.models.length > 0 || !error ? result.models : snapshot.models,
      error,
      loading: false,
      started: error !== null ? false : true,
    });
  } catch (error) {
    if (requestId !== requestSeq) return;
    publish({ error: describeError(error), loading: false, started: false });
  }
}

/**
 * Shared provider model catalog used by the chat header settings drawer and
 * the config view. All callers observe the same store and deduplicate fetches.
 */
export function useModels(
  backend: GatewayBackend,
  options: { autoLoad?: boolean } = {},
) {
  const autoLoad = options.autoLoad ?? true;
  const current = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);

  const refresh = useCallback(
    async (refreshFlag = false): Promise<void> => {
      await requestModels(backend, { refresh: refreshFlag });
    },
    [backend],
  );

  const refreshWith = useCallback(
    async (refreshOptions: ModelRefreshOptions = {}): Promise<void> => {
      await requestModels(backend, refreshOptions);
    },
    [backend],
  );

  const setModels = useCallback((updater: (previous: string[]) => string[]) => {
    publish({ models: updater(snapshot.models) });
  }, []);

  useEffect(() => {
    if (!autoLoad || getSnapshot().started) return;
    void refreshWith({});
  }, [autoLoad, refreshWith]);

  return {
    models: current.models,
    loading: current.loading,
    error: current.error,
    refresh,
    refreshWith,
    setModels,
  };
}
