import type { ReactNode } from 'react';
import { App as AntdApp } from 'antd';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { SettingsConfigView } from './SettingsConfigView';
import type { GatewayBackend } from './gatewayBackend';
import type { SettingsField, SettingsSnapshot } from './types';

vi.mock('./MotionFlex', () => ({
  MotionFlex: ({ children, className }: { children?: ReactNode; className?: string }) => (
    <div className={className}>{children}</div>
  ),
}));

function field(
  key: string,
  group: string,
  label: string,
  kind: SettingsField['kind'],
  value: string,
  extra: Partial<SettingsField> = {},
): SettingsField {
  return {
    key,
    group,
    label,
    description: `${label}说明`,
    kind,
    value,
    nullable: false,
    secret: false,
    configured: value !== '',
    envOverridden: false,
    restartRequired: true,
    ...extra,
  };
}

function makeSettings(overrides: Partial<SettingsSnapshot> = {}): SettingsSnapshot {
  return {
    configPath: '/tmp/pish/config.json',
    restartRequired: false,
    unusedKeys: [],
    groups: [
      { id: 'general', title: '工作区与预设', description: '默认人格预设与工作区目录。' },
      { id: 'telegram', title: 'Telegram', description: 'Telegram 通道设置。' },
    ],
    fields: [
      field('preset', 'general', '人格预设', 'text', 'default'),
      field('workspace', 'general', '工作区目录', 'text', '/tmp/workspace'),
    ],
    ...overrides,
  };
}

function makeBackend(overrides: Record<string, unknown> = {}) {
  return {
    getSettings: vi.fn(async () => makeSettings()),
    listModels: vi.fn(async () => ({ default: 'gpt-x', models: ['gpt-x'], error: null })),
    getRuntimeStatus: vi.fn(async () => ({})),
    updateSettings: vi.fn(async () => makeSettings()),
    ...overrides,
  } as unknown as GatewayBackend;
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((res) => {
    resolve = res;
  });
  return { promise, resolve };
}

function saveButton(): HTMLButtonElement {
  const buttons = screen.getAllByRole('button', { name: /保存配置/ });
  return buttons[buttons.length - 1] as HTMLButtonElement;
}

function savebarStatus(): string {
  return document.querySelector('.settings-savebar-status')?.textContent ?? '';
}

describe('SettingsConfigView save race', () => {
  it('keeps edits made while a save request is in flight', async () => {
    const first = deferred<SettingsSnapshot>();
    const second = deferred<SettingsSnapshot>();
    const updateSettings = vi
      .fn()
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(second.promise);
    const backend = makeBackend({ updateSettings });
    render(
      <AntdApp>
        <SettingsConfigView backend={backend} onOpenRuntime={vi.fn()} />
      </AntdApp>,
    );

    await screen.findByText('人格预设');
    const presetInput = document.getElementById('settings-field-preset') as HTMLInputElement;
    const workspaceInput = document.getElementById(
      'settings-field-workspace',
    ) as HTMLInputElement;

    fireEvent.change(presetInput, { target: { value: 'custom' } });
    expect(presetInput.value).toBe('custom');
    expect(savebarStatus()).toContain('1 项待保存');

    fireEvent.click(saveButton());
    await waitFor(() => expect(updateSettings).toHaveBeenCalledTimes(1));
    expect(updateSettings).toHaveBeenCalledWith({ preset: 'custom' });
    await waitFor(() => expect(saveButton().classList.contains('ant-btn-loading')).toBe(true));

    // While the request is pending, edit another field and revert the
    // submitted field back to its pre-save value.
    fireEvent.change(workspaceInput, { target: { value: '/tmp/new' } });
    fireEvent.change(presetInput, { target: { value: 'default' } });
    expect(presetInput.value).toBe('default');
    expect(workspaceInput.value).toBe('/tmp/new');
    expect(savebarStatus()).toContain('2 项待保存');

    const firstSaved = makeSettings({
      fields: makeSettings().fields.map((item) =>
        item.key === 'preset' ? { ...item, value: 'custom' } : item,
      ),
    });
    await act(async () => {
      first.resolve(firstSaved);
      await first.promise;
    });
    await waitFor(() => expect(saveButton().classList.contains('ant-btn-loading')).toBe(false));

    // The newer edits were not wiped by the save response and remain pending
    // against the updated snapshot.
    expect(presetInput.value).toBe('default');
    expect(workspaceInput.value).toBe('/tmp/new');
    expect(savebarStatus()).toContain('2 项待保存');

    // Saving again submits the preserved edits.
    fireEvent.click(saveButton());
    await waitFor(() => expect(updateSettings).toHaveBeenCalledTimes(2));
    expect(updateSettings).toHaveBeenLastCalledWith({
      preset: 'default',
      workspace: '/tmp/new',
    });
    const secondSaved = makeSettings({
      fields: makeSettings().fields.map((item) =>
        item.key === 'preset'
          ? { ...item, value: 'default' }
          : item.key === 'workspace'
            ? { ...item, value: '/tmp/new' }
            : item,
      ),
    });
    await act(async () => {
      second.resolve(secondSaved);
      await second.promise;
    });
    await waitFor(() => expect(saveButton().classList.contains('ant-btn-loading')).toBe(false));

    expect(savebarStatus()).toContain('所有更改已保存');
    expect(presetInput.value).toBe('default');
    expect(workspaceInput.value).toBe('/tmp/new');
  });

  it('keeps pricing edits typed while a save request is in flight', async () => {
    const pricingSettings = makeSettings({
      groups: [
        { id: 'model', title: '模型配置', description: 'API 凭据、默认模型与上下文参数。' },
        { id: 'pricing', title: '模型计费', description: '每百万 token 的美元单价。' },
      ],
      fields: [
        field('model', 'model', '默认模型', 'text', 'gpt-x'),
        field('pricing', 'pricing', '模型计费', 'pricing', '', {
          entries: [
            {
              model: 'gpt-x',
              inputPerMillion: '1',
              outputPerMillion: '2',
              cachedInputPerMillion: '0.5',
            },
          ],
        }),
      ],
    });
    const pending = deferred<SettingsSnapshot>();
    const updateSettings = vi.fn(() => pending.promise);
    const backend = makeBackend({
      getSettings: vi.fn(async () => pricingSettings),
      updateSettings,
    });
    render(
      <AntdApp>
        <SettingsConfigView backend={backend} onOpenRuntime={vi.fn()} mode="model" />
      </AntdApp>,
    );

    await waitFor(() =>
      expect(document.querySelectorAll('input[inputmode="decimal"]')).toHaveLength(3),
    );
    const pricingInputs = document.querySelectorAll<HTMLInputElement>(
      'input[inputmode="decimal"]',
    );

    fireEvent.change(pricingInputs[0]!, { target: { value: '5' } });
    expect(savebarStatus()).toContain('1 项待保存');
    fireEvent.click(saveButton());
    await waitFor(() => expect(updateSettings).toHaveBeenCalledTimes(1));
    expect(updateSettings).toHaveBeenCalledWith({
      pricing: {
        'gpt-x': {
          input_per_million: 5,
          output_per_million: 2,
          cached_input_per_million: 0.5,
        },
      },
    });
    await waitFor(() => expect(saveButton().classList.contains('ant-btn-loading')).toBe(true));

    // Edit a different pricing field while the save is in flight.
    fireEvent.change(pricingInputs[1]!, { target: { value: '9' } });
    expect(savebarStatus()).toContain('1 项待保存');

    const savedSnapshot = makeSettings({
      groups: pricingSettings.groups,
      fields: pricingSettings.fields.map((item) =>
        item.kind === 'pricing'
          ? {
              ...item,
              entries: [
                {
                  model: 'gpt-x',
                  inputPerMillion: '5',
                  outputPerMillion: '2',
                  cachedInputPerMillion: '0.5',
                },
              ],
            }
          : item,
      ),
    });
    await act(async () => {
      pending.resolve(savedSnapshot);
      await pending.promise;
    });
    await waitFor(() => expect(saveButton().classList.contains('ant-btn-loading')).toBe(false));

    expect(pricingInputs[0]!.value).toBe('5');
    expect(pricingInputs[1]!.value).toBe('9');
    expect(savebarStatus()).toContain('1 项待保存');
  });

  it('keeps secret clears requested while a save request is in flight', async () => {
    const secretSettings = makeSettings({
      fields: [
        field('telegram.bot_token', 'telegram', 'Bot Token', 'secret', '', {
          configured: true,
        }),
        field('webui.token', 'telegram', 'WebUI Token', 'secret', '', {
          configured: true,
        }),
      ],
    });
    const pending = deferred<SettingsSnapshot>();
    const updateSettings = vi.fn(() => pending.promise);
    const backend = makeBackend({
      getSettings: vi.fn(async () => secretSettings),
      updateSettings,
    });
    render(
      <AntdApp>
        <SettingsConfigView backend={backend} onOpenRuntime={vi.fn()} />
      </AntdApp>,
    );

    await waitFor(() => expect(screen.getAllByRole('button', { name: '清除' })).toHaveLength(2));
    const botTokenInput = document.getElementById(
      'settings-field-telegram-bot_token',
    ) as HTMLInputElement;
    const webuiTokenInput = document.getElementById(
      'settings-field-webui-token',
    ) as HTMLInputElement;

    fireEvent.click(screen.getAllByRole('button', { name: '清除' })[0]!);
    expect(botTokenInput.placeholder).toBe('保存后将清空');
    expect(savebarStatus()).toContain('1 项待保存');

    fireEvent.click(saveButton());
    await waitFor(() => expect(updateSettings).toHaveBeenCalledTimes(1));
    expect(updateSettings).toHaveBeenCalledWith({ 'telegram.bot_token': '' });
    await waitFor(() => expect(saveButton().classList.contains('ant-btn-loading')).toBe(true));

    // Clear the second secret while the first clear is being saved.
    fireEvent.click(screen.getByRole('button', { name: '清除' }));
    expect(webuiTokenInput.placeholder).toBe('保存后将清空');
    expect(savebarStatus()).toContain('2 项待保存');

    const savedSnapshot = makeSettings({
      fields: [
        { ...secretSettings.fields[0]!, configured: false },
        secretSettings.fields[1]!,
      ],
    });
    await act(async () => {
      pending.resolve(savedSnapshot);
      await pending.promise;
    });
    await waitFor(() => expect(saveButton().classList.contains('ant-btn-loading')).toBe(false));

    expect(botTokenInput.placeholder).toBe('未设置');
    expect(webuiTokenInput.placeholder).toBe('保存后将清空');
    expect(savebarStatus()).toContain('1 项待保存');
  });
});
