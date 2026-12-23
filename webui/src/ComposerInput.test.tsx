import { App as AntdApp } from 'antd';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ComposerInput } from './ComposerInput';
import { clearAllDrafts, getDraft, setDraft } from './draftStore';

const STORAGE_KEY = 'pish-conversation-drafts-v1';

function remoteDraft(text: string, updatedAt = 50_000): void {
  window.dispatchEvent(
    new StorageEvent('storage', {
      key: STORAGE_KEY,
      newValue: JSON.stringify({
        version: 2,
        drafts: { c1: { text, updatedAt, source: 'other-tab' } },
      }),
    }),
  );
}

function renderComposer(onSend = vi.fn(async () => true)) {
  render(
    <AntdApp>
      <ComposerInput
        conversationId="c1"
        pendingClarify={false}
        running={false}
        touchInput={false}
        hasStagedAttachments={false}
        uploading={0}
        steerDefault
        prefill={null}
        onPrefillConsumed={vi.fn()}
        onSteerDefaultChange={vi.fn()}
        onSend={onSend}
        onFiles={vi.fn()}
      />
    </AntdApp>,
  );
  return {
    onSend,
    textarea: screen.getByLabelText('给 pish 发消息') as HTMLTextAreaElement,
  };
}

afterEach(() => {
  clearAllDrafts();
  window.localStorage.clear();
});

describe('ComposerInput cross-tab draft sync', () => {
  it('adopts remote draft edits while unfocused, but never overwrites active local typing', async () => {
    setDraft('c1', 'initial draft');
    window.dispatchEvent(new Event('pagehide'));
    const { textarea } = renderComposer();
    expect(textarea.value).toBe('initial draft');

    // Remote credential-free storage update while the composer is unfocused.
    remoteDraft('remote draft', 50_001);
    await waitFor(() => expect(textarea.value).toBe('remote draft'));

    // User starts typing: local text becomes dirty and is flushed on pagehide.
    fireEvent.focusIn(textarea);
    fireEvent.change(textarea, { target: { value: 'typing locally' } });
    expect(getDraft('c1')).toBe('typing locally');
    window.dispatchEvent(new Event('pagehide'));

    // A competing cross-tab update must not replace in-progress input; the
    // composer republishes the local text as the newest revision instead.
    remoteDraft('remote overwrite', 50_002);
    await waitFor(() => expect(getDraft('c1')).toBe('typing locally'));
    expect(textarea.value).toBe('typing locally');
    window.dispatchEvent(new Event('pagehide'));
    const stored = JSON.parse(window.localStorage.getItem(STORAGE_KEY) ?? '{}') as {
      drafts?: Record<string, { text: string }>;
    };
    expect(stored.drafts?.c1?.text).toBe('typing locally');

    // After blur the composer accepts external updates again.
    fireEvent.focusOut(textarea, { relatedTarget: null });
    remoteDraft('remote after blur', 90_000);
    await waitFor(() => expect(textarea.value).toBe('remote after blur'));
    expect(getDraft('c1')).toBe('remote after blur');
  });
});
