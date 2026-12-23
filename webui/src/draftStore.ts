const STORAGE_KEY = 'pish-conversation-drafts-v1';
const SAVE_DELAY_MS = 250;

const drafts = new Map<string, string>();
const listeners = new Set<() => void>();
let loaded = false;
let snapshot = '';
let saveTimer: number | null = null;

function snapshotFromDrafts(): string {
  return Array.from(drafts.entries())
    .filter(([, text]) => text.trim().length > 0)
    .map(([id]) => id)
    .sort()
    .join('\n');
}

function notifyIfChanged(): void {
  const next = snapshotFromDrafts();
  if (next === snapshot) return;
  snapshot = next;
  for (const listener of listeners) listener();
}

function ensureLoaded(): void {
  if (loaded) return;
  loaded = true;
  if (typeof window === 'undefined') return;
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return;
    const parsed: unknown = JSON.parse(raw);
    if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) return;
    for (const [id, value] of Object.entries(parsed)) {
      if (typeof value === 'string' && value.length > 0) drafts.set(id, value);
    }
  } catch {
    // Corrupted or unavailable storage should never block composing.
  }
  snapshot = snapshotFromDrafts();
}

function writeNow(): void {
  if (typeof window === 'undefined') return;
  try {
    const payload: Record<string, string> = {};
    for (const [id, text] of drafts) {
      if (text.length > 0) payload[id] = text;
    }
    if (Object.keys(payload).length === 0) window.localStorage.removeItem(STORAGE_KEY);
    else window.localStorage.setItem(STORAGE_KEY, JSON.stringify(payload));
  } catch {
    // Ignore quota or private-mode failures; in-memory drafts still work.
  }
}

function scheduleSave(): void {
  if (typeof window === 'undefined') return;
  if (saveTimer !== null) window.clearTimeout(saveTimer);
  saveTimer = window.setTimeout(() => {
    saveTimer = null;
    writeNow();
  }, SAVE_DELAY_MS);
}

if (typeof window !== 'undefined') {
  window.addEventListener('pagehide', () => {
    if (saveTimer === null) return;
    window.clearTimeout(saveTimer);
    saveTimer = null;
    writeNow();
  });
}

export function subscribeDrafts(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** Stable snapshot of conversation ids that currently hold a non-blank draft. */
export function getDraftIdsSnapshot(): string {
  ensureLoaded();
  return snapshot;
}

export function getDraft(conversationId: string): string {
  ensureLoaded();
  return drafts.get(conversationId) ?? '';
}

export function setDraft(conversationId: string, text: string): void {
  if (!conversationId) return;
  ensureLoaded();
  if (drafts.get(conversationId) === text) return;
  if (text.length === 0) drafts.delete(conversationId);
  else drafts.set(conversationId, text);
  notifyIfChanged();
  scheduleSave();
}

export function removeDraft(conversationId: string): void {
  ensureLoaded();
  if (!drafts.has(conversationId)) return;
  drafts.delete(conversationId);
  notifyIfChanged();
  scheduleSave();
}

/** Clear every draft when the user logs out or switches sessions. */
export function clearAllDrafts(): void {
  ensureLoaded();
  drafts.clear();
  if (saveTimer !== null) {
    window.clearTimeout(saveTimer);
    saveTimer = null;
  }
  notifyIfChanged();
  writeNow();
}
