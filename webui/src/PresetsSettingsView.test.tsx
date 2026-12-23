import type { ReactNode } from 'react';
import { App as AntdApp } from 'antd';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { PresetsSettingsView } from './PresetsSettingsView';
import type { GatewayBackend } from './gatewayBackend';

vi.mock('./motionPrimitives', () => ({
  MotionFlex: ({ children, className }: { children?: ReactNode; className?: string }) => (
    <div className={className}>{children}</div>
  ),
}));

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function normalizedText(element: Element | null): string {
  return element?.textContent?.replace(/\s+/g, '') ?? '';
}

function editButtonFor(name: string): HTMLElement {
  const cards = Array.from(document.querySelectorAll('.preset-card'));
  const card = cards.find((item) => normalizedText(item).includes(name));
  if (!card) throw new Error(`preset card not found: ${name}`);
  const button = within(card as HTMLElement)
    .getAllByRole('button')
    .find((item) => normalizedText(item) === '编辑');
  if (!button) throw new Error(`edit button not found for: ${name}`);
  return button;
}

describe('PresetsSettingsView openEdit ordering', () => {
  it('keeps the latest edit target when earlier getPreset responses resolve late', async () => {
    const pending = new Map<string, ReturnType<typeof deferred<{ name: string; messages: Array<{ role: string; content: string }> }>>>();
    const getPreset = vi.fn((name: string) => {
      const next = deferred<{ name: string; messages: Array<{ role: string; content: string }> }>();
      pending.set(name, next);
      return next.promise;
    });
    const backend = {
      listPresets: vi.fn(async () => ({
        active: 'alpha',
        restartRequired: false,
        presets: [
          { name: 'alpha', active: true, chars: 10, messageCount: 2 },
          { name: 'beta', active: false, chars: 10, messageCount: 2 },
          { name: 'gamma', active: false, chars: 10, messageCount: 1, error: 'broken' },
        ],
      })),
      getPreset,
      savePreset: vi.fn(),
      activatePreset: vi.fn(),
      deletePreset: vi.fn(),
    } as unknown as GatewayBackend;

    render(
      <AntdApp>
        <PresetsSettingsView backend={backend} onOpenRuntime={vi.fn()} />
      </AntdApp>,
    );
    await waitFor(() => expect(document.querySelectorAll('.preset-card').length).toBe(3));

    fireEvent.click(editButtonFor('alpha'));
    await waitFor(() => expect(getPreset).toHaveBeenCalledWith('alpha'));
    await screen.findByText('编辑预设：alpha');

    fireEvent.click(editButtonFor('beta'));
    await waitFor(() => expect(getPreset).toHaveBeenCalledWith('beta'));
    await screen.findByText('编辑预设：beta');

    await act(async () => {
      pending.get('beta')?.resolve({
        name: 'beta',
        messages: [
          { role: 'user', content: 'beta user message' },
          { role: 'assistant', content: 'beta assistant reply' },
        ],
      });
    });
    await waitFor(() =>
      expect((screen.getByLabelText('第 1 轮用户消息') as HTMLTextAreaElement).value).toBe(
        'beta user message',
      ),
    );
    expect((screen.getByLabelText('预设名') as HTMLInputElement).value).toBe('beta');

    // The stale alpha response arrives after beta is displayed and must be ignored.
    await act(async () => {
      pending.get('alpha')?.resolve({
        name: 'alpha',
        messages: [
          { role: 'user', content: 'alpha stale message' },
          { role: 'assistant', content: 'alpha stale reply' },
        ],
      });
    });
    await act(async () => {
      await Promise.resolve();
    });
    expect((screen.getByLabelText('第 1 轮用户消息') as HTMLTextAreaElement).value).toBe(
      'beta user message',
    );
    expect((screen.getByLabelText('预设名') as HTMLInputElement).value).toBe('beta');
    expect(screen.queryByText('alpha stale message')).toBeNull();
  });

  it('ignores a stale load error from a superseded edit request', async () => {
    const pending = new Map<string, ReturnType<typeof deferred<{ name: string; messages: Array<{ role: string; content: string }> }>>>();
    const getPreset = vi.fn((name: string) => {
      const next = deferred<{ name: string; messages: Array<{ role: string; content: string }> }>();
      pending.set(name, next);
      return next.promise;
    });
    const backend = {
      listPresets: vi.fn(async () => ({
        active: 'alpha',
        restartRequired: false,
        presets: [
          { name: 'alpha', active: true, chars: 10, messageCount: 2 },
          { name: 'beta', active: false, chars: 10, messageCount: 2 },
        ],
      })),
      getPreset,
      savePreset: vi.fn(),
      activatePreset: vi.fn(),
      deletePreset: vi.fn(),
    } as unknown as GatewayBackend;

    render(
      <AntdApp>
        <PresetsSettingsView backend={backend} onOpenRuntime={vi.fn()} />
      </AntdApp>,
    );
    await waitFor(() => expect(document.querySelectorAll('.preset-card').length).toBe(2));
    fireEvent.click(editButtonFor('alpha'));
    await waitFor(() => expect(getPreset).toHaveBeenCalledWith('alpha'));
    fireEvent.click(editButtonFor('beta'));
    await waitFor(() => expect(getPreset).toHaveBeenCalledWith('beta'));

    await act(async () => {
      pending.get('beta')?.resolve({
        name: 'beta',
        messages: [{ role: 'user', content: 'beta user' }, { role: 'assistant', content: 'ok' }],
      });
      pending.get('alpha')?.reject(new Error('stale alpha failure'));
    });
    await waitFor(() => expect(screen.getByLabelText('第 1 轮用户消息')).toBeTruthy());
    expect(screen.queryByText('加载预设失败')).toBeNull();
    expect(screen.queryByText('stale alpha failure')).toBeNull();
  });
});
