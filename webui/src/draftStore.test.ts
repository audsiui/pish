import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  clearAllDrafts,
  getDraft,
  getDraftIdsSnapshot,
  removeDraft,
  setDraft,
  subscribeDraft,
  subscribeDrafts,
} from './draftStore';

const STORAGE_KEY = 'pish-conversation-drafts-v1';

function v2(drafts: Record<string, { text: string; updatedAt?: number; source?: string }>): string {
  const payload: Record<string, { text: string; updatedAt: number; source: string }> = {};
  for (const [id, entry] of Object.entries(drafts)) {
    payload[id] = {
      text: entry.text,
      updatedAt: entry.updatedAt ?? 1000,
      source: entry.source ?? 'other-tab',
    };
  }
  return JSON.stringify({ version: 2, drafts: payload });
}

function emitStorage(newValue: string | null, key: string | null = STORAGE_KEY): void {
  window.dispatchEvent(new StorageEvent('storage', { key, newValue }));
}

function stored(): { version: number; drafts: Record<string, { text: string }> } | null {
  const raw = window.localStorage.getItem(STORAGE_KEY);
  return raw ? (JSON.parse(raw) as { version: number; drafts: Record<string, { text: string }> }) : null;
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date('2026-01-01T00:00:00Z'));
  window.localStorage.clear();
  clearAllDrafts();
});

afterEach(() => {
  clearAllDrafts();
  vi.useRealTimers();
  window.localStorage.clear();
});

describe('draftStore local persistence', () => {
  it('debounces writes, tracks draft ids, and flushes on pagehide', () => {
    const listener = vi.fn();
    const unsubscribe = subscribeDrafts(listener);
    setDraft('c1', 'hello');
    setDraft('c2', '   ');
    expect(getDraft('c1')).toBe('hello');
    expect(getDraft('c2')).toBe('   ');
    expect(getDraft('missing')).toBe('');
    expect(getDraftIdsSnapshot()).toBe('c1');
    expect(listener).toHaveBeenCalledTimes(1);
    expect(stored()).toBeNull();

    vi.advanceTimersByTime(249);
    expect(stored()).toBeNull();
    vi.advanceTimersByTime(1);
    expect(stored()).toEqual({
      version: 2,
      drafts: {
        c1: expect.objectContaining({ text: 'hello' }),
        c2: expect.objectContaining({ text: '   ' }),
      },
    });

    setDraft('c3', 'unsaved');
    window.dispatchEvent(new Event('pagehide'));
    expect(stored()?.drafts.c3?.text).toBe('unsaved');
    expect(vi.getTimerCount()).toBe(0);
    unsubscribe();
  });

  it('removes drafts and supports clearing all drafts with listeners', () => {
    setDraft('c1', 'one');
    setDraft('c2', 'two');
    vi.advanceTimersByTime(250);
    const localListener = vi.fn();
    const idListener = vi.fn();
    const unsubscribeLocal = subscribeDraft('c1', localListener);
    const unsubscribeIds = subscribeDrafts(idListener);

    removeDraft('c1');
    expect(getDraft('c1')).toBe('');
    expect(localListener).toHaveBeenLastCalledWith('');
    expect(idListener).toHaveBeenCalledTimes(1);
    vi.advanceTimersByTime(250);
    expect(stored()?.drafts).toEqual({ c2: expect.objectContaining({ text: 'two' }) });

    clearAllDrafts();
    expect(getDraft('c2')).toBe('');
    expect(getDraftIdsSnapshot()).toBe('');
    expect(stored()).toBeNull();
    expect(idListener).toHaveBeenCalledTimes(2);
    unsubscribeLocal();
    unsubscribeIds();
  });
});

describe('draftStore cross-tab storage sync', () => {
  it('applies remote updates and deletions, notifying per-draft subscribers', () => {
    setDraft('c1', 'local one');
    vi.advanceTimersByTime(250);

    const c1Listener = vi.fn();
    const c3Listener = vi.fn();
    const unsubscribeC1 = subscribeDraft('c1', c1Listener);
    const unsubscribeC3 = subscribeDraft('c3', c3Listener);
    const idsListener = vi.fn();
    const unsubscribeIds = subscribeDrafts(idsListener);

    emitStorage(
      v2({
        c1: { text: 'remote one', updatedAt: 2000 },
        c3: { text: 'remote three', updatedAt: 2000 },
      }),
    );

    expect(getDraft('c1')).toBe('remote one');
    expect(getDraft('c3')).toBe('remote three');
    expect(getDraftIdsSnapshot()).toBe('c1\nc3');
    expect(c1Listener).toHaveBeenCalledWith('remote one');
    expect(c3Listener).toHaveBeenCalledWith('remote three');
    expect(idsListener).toHaveBeenCalledTimes(1);

    emitStorage(v2({ c3: { text: 'remote three', updatedAt: 2000 } }));
    expect(getDraft('c1')).toBe('');
    expect(c1Listener).toHaveBeenLastCalledWith('');
    expect(idsListener).toHaveBeenCalledTimes(2);

    // Clearing storage in another tab clears everything for this tab too.
    emitStorage(null);
    expect(getDraft('c3')).toBe('');
    expect(getDraftIdsSnapshot()).toBe('');
    expect(c3Listener).toHaveBeenLastCalledWith('');
    unsubscribeC1();
    unsubscribeC3();
    unsubscribeIds();
  });

  it('preserves unsaved local input and flushes it over a competing remote write', () => {
    setDraft('c1', 'local typing');
    // Save timer is still pending: c1 is dirty and not yet persisted.
    const localListener = vi.fn();
    const unsubscribe = subscribeDraft('c1', localListener);

    emitStorage(v2({ c1: { text: 'remote older', updatedAt: 999 }, c2: { text: 'remote two' } }));

    expect(getDraft('c1')).toBe('local typing');
    expect(getDraft('c2')).toBe('remote two');
    // The merged state was flushed immediately so local input cannot be lost.
    expect(stored()?.drafts.c1?.text).toBe('local typing');
    expect(stored()?.drafts.c2?.text).toBe('remote two');
    // The local draft itself was not overwritten by the remote text.
    expect(localListener).not.toHaveBeenCalledWith('remote older');
    vi.advanceTimersByTime(500);
    expect(getDraft('c1')).toBe('local typing');
    unsubscribe();
  });

  it('keeps a locally cleared draft deleted against a stale remote write', () => {
    setDraft('c1', 'old');
    vi.advanceTimersByTime(250);
    expect(stored()?.drafts.c1?.text).toBe('old');
    removeDraft('c1');
    // Removal is dirty/pending; a stale remote snapshot still contains c1.
    emitStorage(v2({ c1: { text: 'old' }, c2: { text: 'two' } }));
    expect(getDraft('c1')).toBe('');
    expect(getDraft('c2')).toBe('two');
    expect(stored()?.drafts.c1).toBeUndefined();
    expect(stored()?.drafts.c2?.text).toBe('two');
  });

  it('accepts legacy flat payloads and ignores corrupt storage payloads', () => {
    emitStorage(JSON.stringify({ legacy: 'hello' }));
    expect(getDraft('legacy')).toBe('hello');
    emitStorage(JSON.stringify({ corrupt: 123 }));
    expect(getDraft('legacy')).toBe('hello');
    expect(() => emitStorage('not-json')).not.toThrow();
    expect(getDraft('legacy')).toBe('hello');
    // Unrelated storage keys are ignored.
    emitStorage(v2({ other: { text: 'ignored' } }), 'unrelated');
    expect(getDraft('other')).toBe('');
  });
});
