import { useState } from 'react';
import { Segmented } from 'antd';
import type { GatewayBackend } from './gatewayBackend';
import { SettingsConfigView } from './SettingsConfigView';
import { UsageStatsCard } from './UsageStatsCard';

export function ModelUsageSettingsView({
  backend,
  active = true,
  onOpenRuntime,
}: {
  backend: GatewayBackend;
  active?: boolean;
  onOpenRuntime: () => void;
}) {
  const [tab, setTab] = useState<'config' | 'usage'>('config');

  const runAfterShowForm = (fn: () => void) => {
    setTab('config');
    requestAnimationFrame(() => requestAnimationFrame(fn));
  };

  const switcher = (
    <Segmented
      className="model-usage-switch"
      value={tab}
      onChange={(value) => setTab(value as 'config' | 'usage')}
      options={[
        { value: 'config', label: '模型配置' },
        { value: 'usage', label: '用量统计' },
      ]}
      aria-label="模型与用量视图切换"
    />
  );

  return (
    <SettingsConfigView
      backend={backend}
      onOpenRuntime={onOpenRuntime}
      mode="model"
      headerExtra={switcher}
      overviewOnly={tab === 'usage'}
      renderOverview={({ onOpenPricing, onEditPricingModel, pricingDisabled }) => (
        <div style={{ display: tab === 'usage' ? 'block' : 'none' }}>
          <UsageStatsCard
            backend={backend}
            active={active && tab === 'usage'}
            onOpenPricing={() => runAfterShowForm(onOpenPricing)}
            onEditPricingModel={(model) =>
              runAfterShowForm(() => onEditPricingModel(model))
            }
            pricingDisabled={pricingDisabled}
          />
        </div>
      )}
    />
  );
}
