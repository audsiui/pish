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

function renderComposer(
  overrides: Partial<{
    onSend: (raw: string, clearAfter?: boolean, delivery?: 'steer' | 'queue') => Promise<boolean>;
    running: boolean;
    onStop: () => void;
    stopping: boolean;
  }> = {},
) {
  const onSend = overrides.onSend ?? vi.fn(async () => true);
  render(
    <AntdApp>
      <ComposerInput
        conversationId="c1"
        pendingClarify={false}
        running={overrides.running ?? false}
        touchInput={false}
        hasStagedAttachments={false}
        uploading={0}
        steerDefault
        prefill={null}
        onPrefillConsumed={vi.fn()}
        onSteerDefaultChange={vi.fn()}
        onSend={onSend}
        onStop={overrides.onStop}
        stopping={overrides.stopping}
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

function deferredBoolean() {
  let resolve!: (value: boolean) => void;
  const promise = new Promise<boolean>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

describe('ComposerInput send safety and stop controls', () => {
  it('ignores duplicate sends while in flight and keeps text typed meanwhile', async () => {
    const pending = deferredBoolean();
    const onSend = vi.fn(() => pending.promise);
    const { textarea } = renderComposer({ onSend });

    fireEvent.change(textarea, { target: { value: 'first message' } });
    const sendButton = screen.getByRole('button', { name: '发送' });
    fireEvent.click(sendButton);
    fireEvent.click(sendButton);
    fireEvent.keyDown(textarea, { key: 'Enter' });
    expect(onSend).toHaveBeenCalledTimes(1);
    expect(onSend).toHaveBeenCalledWith('first message', true, undefined);

    // The user keeps composing while the request is still pending.
    fireEvent.change(textarea, { target: { value: 'next message' } });
    pending.resolve(true);
    await waitFor(() => expect(textarea.value).toBe('next message'));
    expect(getDraft('c1')).toBe('next message');
  });

  it('clears the submitted text only when it is unchanged after a successful send', async () => {
    const pending = deferredBoolean();
    const onSend = vi.fn(() => pending.promise);
    const { textarea } = renderComposer({ onSend });

    fireEvent.change(textarea, { target: { value: 'only message' } });
    fireEvent.click(screen.getByRole('button', { name: '发送' }));
    pending.resolve(true);
    await waitFor(() => expect(textarea.value).toBe(''));
    expect(getDraft('c1')).toBe('');
  });

  it('offers a stop control while running and stops via click or Escape', () => {
    const onStop = vi.fn();
    const { textarea } = renderComposer({ running: true, onStop });

    // With an empty composer the stop button replaces the disabled send button.
    expect(screen.queryByRole('button', { name: '发送' })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: '停止生成' }));
    expect(onStop).toHaveBeenCalledTimes(1);

    fireEvent.keyDown(textarea, { key: 'Escape' });
    expect(onStop).toHaveBeenCalledTimes(2);

    // Once the user types a steering/queue message, send is available again
    // next to the stop button.
    fireEvent.change(textarea, { target: { value: 'steer this' } });
    expect(screen.getByRole('button', { name: '发送' })).toBeTruthy();
    expect(screen.getByRole('button', { name: '停止生成' })).toBeTruthy();
  });
});
