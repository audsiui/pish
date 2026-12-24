import type { ReactNode } from 'react';
import { App as AntdApp } from 'antd';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { ModelUsageSettingsView } from './ModelUsageSettingsView';
import { SettingsConfigView } from './SettingsConfigView';
import type { GatewayBackend } from './gatewayBackend';
import type { RuntimeStatus, SettingsField, SettingsSnapshot } from './types';

vi.mock('./motionPrimitives', () => ({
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

const SETTINGS: SettingsSnapshot = {
  configPath: '/tmp/pish/config.json',
  restartRequired: false,
  unusedKeys: [],
  groups: [
    { id: 'general', title: '工作区与预设', description: '默认人格预设与工作区目录。' },
    { id: 'model', title: '模型配置', description: 'API 凭据、默认模型与上下文参数。' },
    { id: 'context', title: '回合与缓存', description: '单回合限制与超时。' },
    { id: 'pricing', title: '模型计费', description: '每百万 token 的美元单价。' },
  ],
  fields: [
    field('preset', 'general', '人格预设', 'text', 'default'),
    field('workspace', 'general', '工作区目录', 'text', '/tmp/workspace'),
    field('api_base', 'model', 'API Base URL', 'text', 'https://api.example.com/v1'),
    field('api_key', 'model', 'API Key', 'secret', '', { configured: true }),
    field('model', 'model', '默认模型', 'text', 'gpt-x'),
    field('reasoning_effort', 'model', '默认思考强度', 'select', 'auto', {
      nullable: true,
      options: ['auto', 'low', 'high'],
    }),
    field('vision_model', 'model', '视觉模型', 'text', ''),
    field('context_window', 'model', '上下文窗口（tokens）', 'int', '128000'),
    field('max_output_tokens', 'model', '最大输出 tokens', 'int', ''),
    field('turn_inactivity_timeout_seconds', 'context', '回合空闲超时（秒）', 'int', '1800'),
    field('max_turn_iterations', 'context', '单回合最大模型轮次', 'int', '500'),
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
};

const STATUS: RuntimeStatus = {
  configPath: '/tmp/pish/config.json',
  home: '/tmp/pish',
  model: 'gpt-x',
  pid: 1,
  restartRequired: false,
  service: { installed: false, name: 'pish', path: '' },
  sessions: 1,
  telegramEnabled: false,
  telegramState: 'disabled',
  update: { available: false, currentVersion: '0.0.0' },
  usage: {
    promptTokens: 0,
    completionTokens: 0,
    totalTokens: 0,
    cachedTokens: 0,
    costUsd: 0,
  },
  usageSummary: {
    totals: {
      promptTokens: 100,
      completionTokens: 50,
      totalTokens: 150,
      cachedTokens: 10,
      reasoningTokens: 5,
      estimatedCostUsd: 0.01,
    },
    bySource: [
      {
        name: 'user',
        usage: {
          promptTokens: 100,
          completionTokens: 50,
          totalTokens: 150,
          cachedTokens: 10,
          reasoningTokens: 5,
          estimatedCostUsd: 0.01,
        },
      },
    ],
    byModel: [
      {
        name: 'gpt-x',
        usage: {
          promptTokens: 100,
          completionTokens: 50,
          totalTokens: 150,
          cachedTokens: 10,
          reasoningTokens: 5,
          estimatedCostUsd: 0.01,
        },
      },
      {
        name: 'gpt-z',
        usage: {
          promptTokens: 20,
          completionTokens: 10,
          totalTokens: 30,
          cachedTokens: 0,
          reasoningTokens: 0,
          estimatedCostUsd: 0,
        },
      },
    ],
    pricingConfigured: true,
    currentModelPriced: true,
    currentlyUnpricedModels: ['gpt-z'],
    unpricedModels: [],
  },
  version: '0.0.0',
  workspace: '/tmp/workspace',
};

function makeBackend(overrides: Record<string, unknown> = {}) {
  return {
    getSettings: vi.fn(async () => SETTINGS),
    listModels: vi.fn(async () => ({ default: 'gpt-x', models: ['gpt-x', 'gpt-y'], error: null })),
    getRuntimeStatus: vi.fn(async () => STATUS),
    updateSettings: vi.fn(async () => SETTINGS),
    ...overrides,
  } as unknown as GatewayBackend;
}

describe('Settings model / usage separation', () => {
  it('keeps model fields and pricing out of the general settings view', async () => {
    const backend = makeBackend();
    render(
      <AntdApp>
        <SettingsConfigView backend={backend} onOpenRuntime={vi.fn()} />
      </AntdApp>,
    );

    await screen.findByText('人格预设');
    expect(screen.getByText('工作区目录')).toBeTruthy();
    expect(screen.queryByText('API Base URL')).toBeNull();
    expect(screen.queryByText('默认模型')).toBeNull();
    expect(screen.queryByText('上下文窗口（tokens）')).toBeNull();
    expect(screen.queryByText('模型计费')).toBeNull();

    fireEvent.click(screen.getByText(/高级 \d+/));
    await screen.findByText('回合空闲超时（秒）');
    expect(screen.queryByText('API Base URL')).toBeNull();
    expect(screen.queryByText('默认模型')).toBeNull();
    expect(screen.queryByText('视觉模型')).toBeNull();
    expect(screen.queryByText('模型计费')).toBeNull();
  });

  it('shows usage stats, model config and quick pricing in the model pane', async () => {
    const updateSettings = vi.fn(async () => SETTINGS);
    const backend = makeBackend({ updateSettings });
    render(
      <AntdApp>
        <ModelUsageSettingsView backend={backend} active onOpenRuntime={vi.fn()} />
      </AntdApp>,
    );

    await screen.findByText('用量统计');
    await screen.findByText('默认模型');
    expect(screen.getByText('API Base URL')).toBeTruthy();
    expect(screen.getByText('上下文窗口（tokens）')).toBeTruthy();
    expect(screen.getAllByText('模型计费').length).toBeGreaterThan(0);

    expect(screen.getByText('估算费用')).toBeTruthy();
    expect(screen.getAllByText('$0.0100').length).toBeGreaterThan(0);
    expect(screen.getByText(/1 个模型当前缺价/)).toBeTruthy();
    expect(document.querySelectorAll('.usage-breakdown-table').length).toBe(2);
    expect(document.querySelectorAll('.usage-breakdown-table thead th').length).toBeGreaterThan(8);

    const noticeToggle = screen.getByRole('button', { name: /查看缺价模型/ });
    fireEvent.click(noticeToggle);
    expect(noticeToggle.getAttribute('aria-expanded')).toBe('true');
    expect(document.querySelector('.usage-pricing-notice-details')?.textContent).toContain('gpt-z');

    const modelRows = await waitFor(() => {
      const rows = Array.from(document.querySelectorAll('.runtime-usage-row'));
      if (!rows.some((item) => item.textContent?.includes('gpt-z'))) {
        throw new Error('gpt-z usage row not rendered yet');
      }
      return rows;
    });
    expect(modelRows.length).toBeGreaterThan(0);
    fireEvent.click(screen.getByRole('button', { name: '设置价格' }));

    await waitFor(() => expect(document.querySelectorAll('.pricing-card').length).toBe(2));
    expect(screen.getByText(/1 项待保存/)).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: /保存配置/ }));

    await waitFor(() => expect(updateSettings).toHaveBeenCalledTimes(1));
    expect(updateSettings).toHaveBeenCalledWith({
      pricing: {
        'gpt-x': {
          input_per_million: 1,
          output_per_million: 2,
          cached_input_per_million: 0.5,
        },
        'gpt-z': {
          input_per_million: 0,
          output_per_million: 0,
          cached_input_per_million: 0,
        },
      },
    });
  });

  it('keeps env metadata, reset-to-default and secret clearing usable in the grid layout', async () => {
    const layoutSettings: SettingsSnapshot = {
      ...SETTINGS,
      groups: [
        { id: 'general', title: '工作区与预设', description: '默认人格预设与工作区目录。' },
        { id: 'telegram', title: 'Telegram', description: 'Telegram 通道设置。' },
      ],
      fields: [
        field('preset', 'general', '人格预设', 'text', 'custom', {
          defaultValue: 'default',
          envVars: ['PISH_PRESET'],
          envOverridden: true,
        }),
        field('telegram.bot_token', 'telegram', 'Bot Token', 'secret', '', {
          configured: true,
        }),
      ],
    };
    const backend = makeBackend({ getSettings: vi.fn(async () => layoutSettings) });
    render(
      <AntdApp>
        <SettingsConfigView backend={backend} onOpenRuntime={vi.fn()} />
      </AntdApp>,
    );

    await screen.findByText('人格预设');
    expect(screen.getByText('被环境变量覆盖')).toBeTruthy();
    expect(screen.getByText('环境变量：PISH_PRESET')).toBeTruthy();
    expect(screen.getByText('默认：default')).toBeTruthy();
    expect(document.querySelectorAll('.settings-field-head').length).toBe(2);
    expect(document.querySelectorAll('.settings-field-control').length).toBe(2);

    const presetInput = document.getElementById('settings-field-preset') as HTMLInputElement;
    fireEvent.click(screen.getByRole('button', { name: '恢复默认' }));
    expect(presetInput.value).toBe('default');
    expect(screen.getByText(/1 项待保存/)).toBeTruthy();

    const secretInput = document.getElementById(
      'settings-field-telegram-bot_token',
    ) as HTMLInputElement;
    expect(secretInput.placeholder).toBe('已设置（留空保持不变）');
    fireEvent.click(screen.getByRole('button', { name: '清除' }));
    expect(secretInput.placeholder).toBe('保存后将清空');
    expect(screen.getByText(/2 项待保存/)).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: '取消清空' }));
    expect(secretInput.placeholder).toBe('已设置（留空保持不变）');
    expect(screen.getByText(/1 项待保存/)).toBeTruthy();
  });
});
