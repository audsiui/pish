import { useEffect } from 'react';

type Guard = () => boolean;

const guards = new Set<Guard>();

export function hasUnsavedChanges(): boolean {
  for (const guard of guards) {
    try {
      if (guard()) return true;
    } catch (error) {
      console.error('unsaved changes guard failed', error);
    }
  }
  return false;
}

/** Register an active dirty-state guard while a draft has unsaved changes. */
export function useUnsavedChangesGuard(dirty: boolean) {
  useEffect(() => {
    if (!dirty) return;
    const guard = () => true;
    guards.add(guard);
    return () => {
      guards.delete(guard);
    };
  }, [dirty]);
}
