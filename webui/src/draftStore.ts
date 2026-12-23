import { clientId } from './utils/async';

const STORAGE_KEY = 'pish-conversation-drafts-v1';
const SAVE_DELAY_MS = 250;
const STORAGE_VERSION = 2;

interface DraftEntry {
  text: string;
  updatedAt: number;
  source: string;
}

type DraftListener = (text: string) => void;

const drafts = new Map<string, DraftEntry>();
const listeners = new Set<() => void>();
const draftListeners = new Map<string, Set<DraftListener>>();
/** Conversation ids edited locally whose latest text has not been persisted yet. */
const dirtyIds = new Set<string>();
const tabId = clientId();
let loaded = false;
let snapshot = '';
let saveTimer: number | null = null;
let clock = 0;

function nextTimestamp(): number {
  clock = Math.max(Date.now(), clock + 1);
  return clock;
}

function snapshotFromDrafts(): string {
  return Array.from(drafts.entries())
    .filter(([, entry]) => entry.text.trim().length > 0)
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

function notifyDraftListeners(conversationId: string, text: string): void {
  const current = draftListeners.get(conversationId);
  if (!current) return;
  for (const listener of [...current]) listener(text);
}

interface ParsedPayload {
  entries: Map<string, DraftEntry>;
  authoritative: boolean;
}

function parseStoredDrafts(raw: string | null): ParsedPayload {
  const entries = new Map<string, DraftEntry>();
  if (!raw) return { entries, authoritative: true };
  try {
    const parsed: unknown = JSON.parse(raw);
    if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
      return { entries, authoritative: false };
    }
    const record = parsed as Record<string, unknown>;
    const maybeDrafts =
      record.version === STORAGE_VERSION &&
      typeof record.drafts === 'object' &&
      record.drafts !== null &&
      !Array.isArray(record.drafts)
        ? (record.drafts as Record<string, unknown>)
        : record;
    for (const [id, value] of Object.entries(maybeDrafts)) {
      if (id === 'version' || id === 'drafts') continue;
      if (typeof value === 'string') {
        // Legacy v1 payload: flat map of conversation id -> text.
        if (value.length > 0) entries.set(id, { text: value, updatedAt: 0, source: 'legacy' });
        continue;
      }
      if (
        typeof value === 'object' &&
        value !== null &&
        typeof (value as Record<string, unknown>).text === 'string'
      ) {
        const item = value as Record<string, unknown>;
        const text = item.text as string;
        if (text.length === 0) continue;
        entries.set(id, {
          text,
          updatedAt: typeof item.updatedAt === 'number' ? item.updatedAt : 0,
          source: typeof item.source === 'string' ? item.source : 'unknown',
        });
        continue;
      }
      // Unexpected shape: treat the whole payload as corrupt rather than
      // clearing local drafts from a partially unreadable remote value.
      return { entries: new Map(), authoritative: false };
    }
    return { entries, authoritative: true };
  } catch {
    // Corrupted or unavailable storage should never block composing.
    return { entries, authoritative: false };
  }
}

function ensureLoaded(): void {
  if (loaded) return;
  loaded = true;
  if (typeof window === 'undefined') return;
  try {
    const parsed = parseStoredDrafts(window.localStorage.getItem(STORAGE_KEY));
    if (parsed.authoritative) {
      for (const [id, entry] of parsed.entries) {
        drafts.set(id, entry);
        clock = Math.max(clock, entry.updatedAt);
      }
    }
  } catch {
    // Corrupted or unavailable storage should never block composing.
  }
  snapshot = snapshotFromDrafts();
}

function serializeDrafts(): string | null {
  const payloadDrafts: Record<string, DraftEntry> = {};
  for (const [id, entry] of drafts) {
    if (entry.text.length > 0) payloadDrafts[id] = entry;
  }
  if (Object.keys(payloadDrafts).length === 0) return null;
  return JSON.stringify({ version: STORAGE_VERSION, drafts: payloadDrafts });
}

function writeNow(): void {
  if (typeof window === 'undefined') return;
  try {
    const raw = serializeDrafts();
    if (raw === null) window.localStorage.removeItem(STORAGE_KEY);
    else window.localStorage.setItem(STORAGE_KEY, raw);
    dirtyIds.clear();
  } catch {
    // Ignore quota or private-mode failures; in-memory drafts still work and
    // the dirty set keeps local edits protected from a later storage event.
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

function cancelSaveTimer(): void {
  if (saveTimer === null || typeof window === 'undefined') return;
  window.clearTimeout(saveTimer);
  saveTimer = null;
}

/**
 * Merge a cross-tab storage update without clobbering unsaved local edits.
 * Unsynced local ids win and are flushed immediately; otherwise remote entries
 * replace local state (including remote deletions). Changed conversations are
 * announced to per-draft subscribers so mounted composers can react.
 */
function applyRemoteDrafts(raw: string | null): void {
  const parsed = parseStoredDrafts(raw);
  if (!parsed.authoritative) return;
  const remote = parsed.entries;
  let changed = false;
  let localWins = false;

  for (const id of [...drafts.keys()]) {
    const local = drafts.get(id)!;
    if (dirtyIds.has(id)) {
      const remoteEntry = remote.get(id);
      if (!remoteEntry || remoteEntry.text !== local.text) localWins = true;
      continue;
    }
    const incoming = remote.get(id);
    if (!incoming) {
      drafts.delete(id);
      notifyDraftListeners(id, '');
      changed = true;
      continue;
    }
    if (incoming.text !== local.text) {
      drafts.set(id, incoming);
      notifyDraftListeners(id, incoming.text);
      changed = true;
    } else {
      drafts.set(id, incoming);
    }
    clock = Math.max(clock, incoming.updatedAt);
  }

  for (const [id, incoming] of remote) {
    if (drafts.has(id)) continue;
    if (dirtyIds.has(id)) {
      // A locally cleared draft is still pending persistence; keep it gone.
      localWins = true;
      continue;
    }
    drafts.set(id, incoming);
    notifyDraftListeners(id, incoming.text);
    changed = true;
    clock = Math.max(clock, incoming.updatedAt);
  }

  if (changed) notifyIfChanged();
  if (localWins) {
    cancelSaveTimer();
    writeNow();
  }
}

if (typeof window !== 'undefined') {
  window.addEventListener('pagehide', () => {
    if (dirtyIds.size === 0) return;
    cancelSaveTimer();
    writeNow();
  });
  // Keep drafts in sync when another tab edits or clears them.
  window.addEventListener('storage', (event) => {
    if (event.key !== null && event.key !== STORAGE_KEY) return;
    ensureLoaded();
    applyRemoteDrafts(event.newValue);
  });
}

export function subscribeDrafts(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** Subscribe to text changes for one conversation (cross-tab or external edits). */
export function subscribeDraft(
  conversationId: string,
  listener: DraftListener,
): () => void {
  let current = draftListeners.get(conversationId);
  if (!current) {
    current = new Set();
    draftListeners.set(conversationId, current);
  }
  current.add(listener);
  return () => {
    const set = draftListeners.get(conversationId);
    if (!set) return;
    set.delete(listener);
    if (set.size === 0) draftListeners.delete(conversationId);
  };
}

/** Stable snapshot of conversation ids that currently hold a non-blank draft. */
export function getDraftIdsSnapshot(): string {
  ensureLoaded();
  return snapshot;
}

export function getDraft(conversationId: string): string {
  ensureLoaded();
  return drafts.get(conversationId)?.text ?? '';
}

export function setDraft(conversationId: string, text: string): void {
  if (!conversationId) return;
  ensureLoaded();
  const current = drafts.get(conversationId);
  if ((current?.text ?? '') === text) return;
  if (text.length === 0) {
    if (!current) return;
    drafts.delete(conversationId);
  } else {
    drafts.set(conversationId, {
      text,
      updatedAt: nextTimestamp(),
      source: tabId,
    });
  }
  dirtyIds.add(conversationId);
  notifyDraftListeners(conversationId, text);
  notifyIfChanged();
  scheduleSave();
}

export function removeDraft(conversationId: string): void {
  ensureLoaded();
  if (!drafts.has(conversationId)) return;
  drafts.delete(conversationId);
  dirtyIds.add(conversationId);
  notifyDraftListeners(conversationId, '');
  notifyIfChanged();
  scheduleSave();
}

/** Clear every draft when the user logs out or switches sessions. */
export function clearAllDrafts(): void {
  ensureLoaded();
  const ids = [...drafts.keys()];
  drafts.clear();
  dirtyIds.clear();
  cancelSaveTimer();
  notifyIfChanged();
  for (const id of ids) notifyDraftListeners(id, '');
  writeNow();
}
