import { useEffect } from 'react';

type Guard = () => boolean;

const guards = new Set<Guard>();

/** Number of active dirty drafts. Each registered guard contributes one. */
export function countUnsavedChanges(): number {
  let count = 0;
  for (const guard of guards) {
    try {
      if (guard()) count += 1;
    } catch (error) {
      console.error('unsaved changes guard failed', error);
    }
  }
  return count;
}

export function hasUnsavedChanges(): boolean {
  return countUnsavedChanges() > 0;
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
