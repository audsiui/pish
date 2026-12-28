import { App as AntdApp } from 'antd';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { SettingsDrawer } from './SettingsDrawer';
import type { ConversationDetail, UsageInfo } from './types';

function usage(overrides: Partial<UsageInfo> = {}): UsageInfo {
  return {
    promptTokens: 1000,
    completionTokens: 200,
    totalTokens: 1200,
    cachedTokens: 300,
    costUsd: 0.0421,
    ...overrides,
  } as UsageInfo;
}

function detail(): ConversationDetail {
  return {
    meta: {
      id: 'conv-1',
      title: 'Demo session',
      model: 'gpt-x',
      preview: '',
      running: false,
      createdAt: '2026-01-01T00:00:00Z',
      updatedAt: '2026-01-01T00:00:00Z',
    },
    messages: [],
    running: false,
    paused: false,
    queue: [],
    hasMore: false,
    settings: { reasoning: 'medium' },
    usage: usage(),
    subagentUsage: usage({ promptTokens: 500, completionTokens: 100, totalTokens: 600, costUsd: 0.02 }),
    contextUsage: {
      contextWindow: 200000,
      compressionThreshold: 160000,
      usedTokens: 48200,
      messageTokens: 34000,
      systemPromptTokens: 6200,
      toolTokens: 5800,
      reservedOutputTokens: 8192,
      messageCount: 4,
      source: 'provider',
    },
  } as ConversationDetail;
}

function renderDrawer(
  onOpenGlobalSettings = vi.fn(),
  onModelChange = vi.fn(async () => true),
) {
  render(
    <AntdApp>
      <SettingsDrawer
        open
        onClose={vi.fn()}
        detail={detail()}
        models={['gpt-x', 'gpt-y']}
        modelsLoading={false}
        modelsError={null}
        onRefreshModels={vi.fn(async () => undefined)}
        onModelChange={onModelChange}
        onReasoningChange={vi.fn(async () => true)}
        onCompact={vi.fn(async () => undefined)}
        onDelete={vi.fn()}
        onOpenGlobalSettings={onOpenGlobalSettings}
      />
    </AntdApp>,
  );
  return { onOpenGlobalSettings, onModelChange };
}

describe('SettingsDrawer session vs global settings', () => {
  it('calls global settings navigation with models and config sections', () => {
    const { onOpenGlobalSettings } = renderDrawer();
    fireEvent.click(screen.getByRole('button', { name: /修改全局默认模型与价格/ }));
    expect(onOpenGlobalSettings).toHaveBeenCalledWith('models');
    fireEvent.click(screen.getByRole('button', { name: /调整全局压缩与上下文阈值/ }));
    expect(onOpenGlobalSettings).toHaveBeenCalledWith('config');
  });

  it('renders metric boxes in a grid without nested cards inside the usage card', () => {
    renderDrawer();
    const usageCard = document.querySelector('.session-usage-card');
    expect(usageCard?.querySelector('.session-metric-grid')).not.toBeNull();
    expect(usageCard?.querySelectorAll('.ant-card')).toHaveLength(0);
    expect(usageCard?.querySelectorAll('.ant-card.type-inner')).toHaveLength(0);
  });

  it('aligns the model and reasoning controls with the 40px action buttons', () => {
    renderDrawer();
    const drawer = document.querySelector('.settings-drawer');
    // AntD's large controls are 40px high, matching the themed 40px buttons.
    expect(drawer?.querySelectorAll('.ant-select-lg')).toHaveLength(2);
    expect(screen.getByText('中（medium）')).toBeTruthy();
  });

  it('submits a typed model on Enter after a closed dropdown left a stale active option', async () => {
    const user = userEvent.setup();
    const onModelChange = vi.fn(async () => true);
    renderDrawer(undefined, onModelChange);

    const input = screen.getByRole('combobox', { name: '模型' });
    await user.clear(input);
    await user.type(input, 'gpt-y');
    await user.tab();

    const staleDropdown = document.createElement('div');
    staleDropdown.className =
      'settings-model-popup ant-select-dropdown ant-select-dropdown-hidden';
    staleDropdown.innerHTML =
      '<div class="ant-select-item ant-select-item-option ant-select-item-option-active"></div>';
    document.body.appendChild(staleDropdown);

    fireEvent.keyDown(input, { key: 'Enter' });
    staleDropdown.remove();

    await waitFor(() => expect(onModelChange).toHaveBeenCalledWith('gpt-y'));
  });
});
