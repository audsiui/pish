import { useCallback, useState, type RefObject } from 'react';
import type { GatewayBackend } from '../gatewayBackend';
import { describeError, isNotFoundError } from '../utils/errors';
import type { BackgroundProcessInfo } from '../types';

interface UseProcessesOptions {
  backend: GatewayBackend;
  activeIdRef: RefObject<string | null>;
}

export function useProcesses({ backend, activeIdRef }: UseProcessesOptions) {
  const [processes, setProcesses] = useState<BackgroundProcessInfo[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [open, setOpen] = useState(false);
  const [selectedId, setSelectedId] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    const conversationId = activeIdRef.current;
    if (!conversationId) return;
    setLoading(true);
    setError(null);
    try {
      const result = await backend.listProcesses(conversationId);
      if (activeIdRef.current === conversationId) {
        setProcesses(result.processes);
        setError(null);
      }
    } catch (err) {
      if (activeIdRef.current === conversationId) {
        if (isNotFoundError(err)) {
          setProcesses([]);
          setError(null);
        } else {
          setError(describeError(err));
        }
      }
    } finally {
      if (activeIdRef.current === conversationId) setLoading(false);
    }
  }, [activeIdRef, backend]);

  const clearList = useCallback(() => {
    setProcesses([]);
    setError(null);
    setLoading(false);
  }, []);

  const clearSelection = useCallback(() => {
    setSelectedId(null);
  }, []);

  const openDrawer = useCallback(() => {
    // Open into the roster list; strip clicks use selectFromStrip for direct detail.
    setSelectedId(null);
    setOpen(true);
    void refresh();
  }, [refresh]);

  const selectFromStrip = useCallback(
    (process: BackgroundProcessInfo) => {
      setSelectedId(process.id);
      setOpen(true);
      void refresh();
    },
    [refresh],
  );

  const reset = useCallback(() => {
    clearList();
    clearSelection();
    setOpen(false);
  }, [clearList, clearSelection]);

  return {
    processes,
    loading,
    error,
    open,
    setOpen,
    selectedId,
    setSelectedId,
    setProcesses,
    setProcessesLoading: setLoading,
    setProcessesError: setError,
    refresh,
    clearList,
    clearSelection,
    openDrawer,
    selectFromStrip,
    reset,
  };
}

export type ProcessesController = ReturnType<typeof useProcesses>;
