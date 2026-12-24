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
  return (
    <SettingsConfigView
      backend={backend}
      onOpenRuntime={onOpenRuntime}
      mode="model"
      renderOverview={({ onOpenPricing, onEditPricingModel, pricingDisabled }) => (
        <UsageStatsCard
          backend={backend}
          active={active}
          onOpenPricing={onOpenPricing}
          onEditPricingModel={onEditPricingModel}
          pricingDisabled={pricingDisabled}
        />
      )}
    />
  );
}
