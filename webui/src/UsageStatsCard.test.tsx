import { App as AntdApp } from 'antd';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { UsageStatsCard } from './UsageStatsCard';
import type { GatewayBackend } from './gatewayBackend';
import type { RuntimeStatus, RuntimeUsageSummary, UsageBreakdownInfo } from './types';

function breakdown(name: string, overrides: Partial<UsageBreakdownInfo['usage']> = {}): UsageBreakdownInfo {
  return {
    name,
    usage: {
      promptTokens: 100,
      completionTokens: 50,
      totalTokens: 150,
      cachedTokens: 10,
      reasoningTokens: 5,
      estimatedCostUsd: 0.01,
      ...overrides,
    },
  };
}

function statusWith(summary: RuntimeUsageSummary): RuntimeStatus {
  return {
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
    usageSummary: summary,
    version: '0.0.0',
    workspace: '/tmp/workspace',
  };
}

function makeBackend(summary: RuntimeUsageSummary) {
  return {
    getRuntimeStatus: vi.fn(async () => statusWith(summary)),
  } as unknown as GatewayBackend;
}

const EMPTY_SUMMARY: RuntimeUsageSummary = {
  totals: {
    promptTokens: 0,
    completionTokens: 0,
    totalTokens: 0,
    cachedTokens: 0,
    reasoningTokens: 0,
    estimatedCostUsd: 0,
  },
  bySource: [],
  byModel: [],
  pricingConfigured: true,
  currentModelPriced: true,
  currentlyUnpricedModels: [],
  unpricedModels: [],
};

describe('UsageStatsCard edge states', () => {
  it(
    'renders empty breakdown tables without a pricing notice',
    async () => {
      render(
        <AntdApp>
          <UsageStatsCard backend={makeBackend(EMPTY_SUMMARY)} active={false} />
        </AntdApp>,
      );

      await screen.findByText('用量统计');
      await waitFor(() => expect(screen.getAllByText('暂无用量记录')).toHaveLength(2), {
        timeout: 8000,
      });
      expect(document.querySelector('.usage-stats-card')).toBeTruthy();
      expect(document.querySelector('.usage-pricing-notice')).toBeNull();
      expect(document.querySelectorAll('.usage-breakdown-table')).toHaveLength(2);
      expect(document.querySelectorAll('.runtime-usage-row')).toHaveLength(0);
      expect(screen.getAllByText('$0.0000').length).toBeGreaterThan(0);
    },
    20000,
  );

  it(
    'shows a collapsible unconfigured-pricing notice and calls the pricing shortcut',
    async () => {
      const summary: RuntimeUsageSummary = {
        ...EMPTY_SUMMARY,
        totals: {
          promptTokens: 100,
          completionTokens: 50,
          totalTokens: 150,
          cachedTokens: 10,
          reasoningTokens: 5,
          estimatedCostUsd: 0.01,
        },
        bySource: [breakdown('user')],
        byModel: [breakdown('old-model', { estimatedCostUsd: 0 })],
        pricingConfigured: false,
        currentModelPriced: false,
        currentlyUnpricedModels: [],
        unpricedModels: ['old-model'],
      };
      const onOpenPricing = vi.fn();
      render(
        <AntdApp>
          <UsageStatsCard
            backend={makeBackend(summary)}
            active={false}
            onOpenPricing={onOpenPricing}
          />
        </AntdApp>,
      );

      await screen.findByText('用量统计');
      await waitFor(() => expect(screen.getByText('未配置模型价格')).toBeTruthy(), {
        timeout: 8000,
      });
      expect(screen.getByText(/尚未配置任何模型价格/)).toBeTruthy();
      expect(screen.getByText(/1 个模型的部分历史用量缺价/)).toBeTruthy();

      const toggle = screen.getByRole('button', { name: /查看缺价模型/ });
      const detailsId = toggle.getAttribute('aria-controls');
      expect(detailsId).toBeTruthy();
      const details = document.getElementById(detailsId!);
      expect(details).toBeTruthy();
      expect(details?.hasAttribute('hidden')).toBe(true);
      expect(details?.textContent).toContain('old-model');

      fireEvent.click(toggle);
      expect(toggle.getAttribute('aria-expanded')).toBe('true');
      expect(details?.hasAttribute('hidden')).toBe(false);
      expect(details?.textContent).toContain('old-model');

      fireEvent.click(screen.getByRole('button', { name: /收起明细/ }));
      expect(toggle.getAttribute('aria-expanded')).toBe('false');
      expect(details?.hasAttribute('hidden')).toBe(true);

      fireEvent.click(screen.getByRole('button', { name: '维护价格' }));
      expect(onOpenPricing).toHaveBeenCalledTimes(1);
    },
    20000,
  );
});
