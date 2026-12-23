import { useCallback, useRef } from 'react';

export interface DrawerActionController {
  /** Run an action immediately, or after the drawer close animation finishes. */
  runAfterClose: (open: boolean, setOpen: (open: boolean) => void, action: () => void) => void;
  /** Flush the pending action from a drawer's `afterOpenChange` callback. */
  flush: () => void;
}

/** Centralizes the pending drawer action refs used by sidebar/notifications/subagents. */
export function useDrawerAction(): DrawerActionController {
  const pendingRef = useRef<(() => void) | null>(null);
  const runAfterClose = useCallback(
    (open: boolean, setOpen: (open: boolean) => void, action: () => void) => {
      if (!open) {
        action();
        return;
      }
      pendingRef.current = action;
      setOpen(false);
    },
    [],
  );
  const flush = useCallback(() => {
    const action = pendingRef.current;
    pendingRef.current = null;
    action?.();
  }, []);
  return { runAfterClose, flush };
}
