import { useEffect, useRef, useState } from 'react';

export type DockStripKind = 'subagent' | 'process';

interface DismissedSnapshot {
  ids: string[];
  count: number;
}

function collapsedKey(kind: DockStripKind, conversationId: string): string {
  return `pish:${kind}-strip:collapsed:${conversationId}`;
}

function dismissedKey(kind: DockStripKind, conversationId: string): string {
  return `pish:${kind}-strip:dismissed:${conversationId}`;
}

function readCollapsed(key: string): boolean {
  if (typeof window === 'undefined') return true;
  try {
    const raw = window.localStorage.getItem(key);
    return raw === null ? true : raw !== '0';
  } catch {
    return true;
  }
}

function writeCollapsed(key: string, collapsed: boolean): void {
  try {
    window.localStorage.setItem(key, collapsed ? '1' : '0');
  } catch {
    // Private-mode or quota failures fall back to in-memory state.
  }
}

function readDismissed(key: string, activeIds: string[]): boolean {
  if (typeof window === 'undefined' || activeIds.length === 0) return false;
  try {
    const raw = window.localStorage.getItem(key);
    if (!raw) return false;
    const parsed = JSON.parse(raw) as Partial<DismissedSnapshot>;
    const ids = Array.isArray(parsed.ids)
      ? parsed.ids.filter((id): id is string => typeof id === 'string')
      : [];
    const count = typeof parsed.count === 'number' ? parsed.count : ids.length;
    const hasNewId = activeIds.some((id) => !ids.includes(id));
    const countIncreased = activeIds.length > count;
    if (hasNewId || countIncreased) return false;
    return true;
  } catch {
    return false;
  }
}

function writeDismissed(key: string, snapshot: DismissedSnapshot): void {
  try {
    window.localStorage.setItem(key, JSON.stringify(snapshot));
  } catch {
    // Ignore storage failures; dismissing still works for this mount.
  }
}

function clearDismissed(key: string): void {
  try {
    window.localStorage.removeItem(key);
  } catch {
    // Ignore storage failures.
  }
}

/**
 * Per-conversation collapse and dismiss state for dock status strips.
 * A dismissed strip reappears when a new active id arrives or the active
 * count grows, so newly started background work is never silently hidden.
 */
export function useDockStripState(
  kind: DockStripKind,
  conversationId: string | null,
  activeIds: string[],
) {
  const conversation = conversationId ?? '';
  const collapsedStorageKey = conversation ? collapsedKey(kind, conversation) : null;
  const dismissedStorageKey = conversation ? dismissedKey(kind, conversation) : null;
  const [collapsed, setCollapsed] = useState(() =>
    collapsedStorageKey ? readCollapsed(collapsedStorageKey) : true,
  );
  const [dismissedState, setDismissedState] = useState(() => ({
    conversation,
    value: dismissedStorageKey ? readDismissed(dismissedStorageKey, activeIds) : false,
  }));
  // Ignore state inherited from another conversation until the switch effect
  // has loaded that conversation's persisted preferences.
  const dismissed = dismissedState.conversation === conversation && dismissedState.value;
  const conversationRef = useRef(conversation);
  const previousIdsRef = useRef<string[] | null>(null);
  const signature = activeIds.join('\u0000');

  // Handle an in-place conversation switch if the parent did not remount.
  useEffect(() => {
    if (conversationRef.current === conversation) return;
    conversationRef.current = conversation;
    setCollapsed(collapsedStorageKey ? readCollapsed(collapsedStorageKey) : true);
    setDismissedState({
      conversation,
      value: dismissedStorageKey ? readDismissed(dismissedStorageKey, activeIds) : false,
    });
    previousIdsRef.current = null;
    // activeIds is intentionally read at the moment of the conversation switch.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [conversation, collapsedStorageKey, dismissedStorageKey]);

  // Drop a stale dismissed snapshot once it no longer applies (for example a
  // new active id was present on mount, or the strip was auto-re-shown).
  useEffect(() => {
    if (dismissedState.conversation !== conversation) return;
    if (dismissedState.value || !dismissedStorageKey || activeIds.length === 0) return;
    clearDismissed(dismissedStorageKey);
  }, [activeIds.length, conversation, dismissedState, dismissedStorageKey]);

  // Re-show a dismissed strip when active work appears or grows.
  useEffect(() => {
    const previous = previousIdsRef.current;
    previousIdsRef.current = activeIds;
    if (!dismissed || !previous) return;
    const hasNewId = activeIds.some((id) => !previous.includes(id));
    const countIncreased = activeIds.length > previous.length;
    if (!hasNewId && !countIncreased) return;
    setDismissedState({ conversation, value: false });
    if (dismissedStorageKey) clearDismissed(dismissedStorageKey);
  }, [signature, dismissed, conversation, dismissedStorageKey, activeIds]);

  const toggleCollapsed = () => {
    const next = !collapsed;
    setCollapsed(next);
    if (collapsedStorageKey) writeCollapsed(collapsedStorageKey, next);
  };

  const dismiss = () => {
    setDismissedState({ conversation, value: true });
    if (dismissedStorageKey) {
      writeDismissed(dismissedStorageKey, {
        ids: activeIds,
        count: activeIds.length,
      });
    }
  };

  return {
    collapsed,
    dismissed,
    toggleCollapsed,
    dismiss,
  };
}
