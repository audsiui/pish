import { useRef, type ReactNode } from 'react';
import { Alert, Button, Card, Descriptions, Flex, Space, Tag, Typography } from 'antd';
import { ReloadOutlined } from '@ant-design/icons';
import type { GatewayBackend } from './gatewayBackend';
import { formatCost, formatTokens } from './format';
import { usePolling } from './usePolling';
import { useResource } from './hooks/useResource';
import { UiCardsSkeleton } from './UiPrimitives';
import type {
  RuntimeStatus,
  RuntimeUsageSummary,
  UsageBreakdownInfo,
} from './types';

const SOURCE_KIND_LABELS: Record<string, string> = {
  user: '用户对话',
  cron: '计划任务',
  subagent: '子代理',
  ephemeral: '临时会话',
};

function sourceKindLabel(name: string): string {
  return SOURCE_KIND_LABELS[name] ?? (name || '未知来源');
}

function modelLabel(name: string): string {
  return name || '未知模型';
}

function UsageBreakdownList({
  rows,
  labelFor,
  actionFor,
}: {
  rows: UsageBreakdownInfo[];
  labelFor: (name: string) => string;
  actionFor?: (name: string) => ReactNode;
}) {
  if (rows.length === 0) {
    return (
      <Typography.Text type="secondary" className="ui-text-meta">
        暂无用量记录
      </Typography.Text>
    );
  }
  return (
    <Flex vertical gap={6}>
      {rows.map((row) => (
        <Flex
          key={row.name}
          justify="space-between"
          align="baseline"
          gap={12}
          wrap
          className="runtime-usage-row"
          style={{ padding: '6px 10px' }}
        >
          <Typography.Text strong style={{ fontSize: 13 }}>
            {labelFor(row.name)}
          </Typography.Text>
          <Flex align="center" gap={8} wrap>
            <Typography.Text className="ui-text-meta">
              {formatTokens(row.usage.promptTokens)} 输入 · {formatTokens(row.usage.completionTokens)} 输出 ·{' '}
              {formatTokens(row.usage.totalTokens)} 合计 · {formatTokens(row.usage.cachedTokens)} 缓存 ·{' '}
              {formatTokens(row.usage.reasoningTokens)} 思考 · {formatCost(row.usage.estimatedCostUsd)}
            </Typography.Text>
            {actionFor?.(row.name)}
          </Flex>
        </Flex>
      ))}
    </Flex>
  );
}

function UsagePricingAlert({
  summary,
  model,
  onOpenPricing,
  pricingDisabled,
}: {
  summary: RuntimeUsageSummary;
  model: string;
  onOpenPricing?: () => void;
  pricingDisabled?: boolean;
}) {
  const historicalUnpriced = summary.unpricedModels;
  const currentlyUnpriced = summary.currentlyUnpricedModels;
  const defaultModelMissing =
    summary.pricingConfigured &&
    !summary.currentModelPriced &&
    !currentlyUnpriced.includes(model);
  const needsWarning =
    !summary.pricingConfigured ||
    historicalUnpriced.length > 0 ||
    currentlyUnpriced.length > 0 ||
    defaultModelMissing;
  if (!needsWarning) return null;

  const title = !summary.pricingConfigured
    ? '未配置模型价格，之后新产生的用量按 $0 计'
    : historicalUnpriced.length > 0
      ? '部分历史用量缺价格，已按 $0 记录'
      : '部分模型缺少价格，之后新产生的用量按 $0 计';

  return (
    <Alert
      type="warning"
      showIcon
      title={title}
      description={
        <Flex vertical gap={6}>
          {!summary.pricingConfigured && (
            <span>
              当前未配置任何模型价格，之后新产生的用量按 $0 计；下方估算费用为历史已记录值（按记账时价格计算）。在下方“模型计费”中填写单价只对之后新产生的用量生效。
            </span>
          )}
          {historicalUnpriced.length > 0 && (
            <Space size={4} wrap>
              <span>以下模型的部分历史用量在记账时未配置价格，已按 $0 记录（实际花费更高）：</span>
              {historicalUnpriced.map((name) => (
                <Tag key={name} style={{ margin: 0 }}>
                  {name}
                </Tag>
              ))}
            </Space>
          )}
          {summary.pricingConfigured && currentlyUnpriced.length > 0 && (
            <Space size={4} wrap>
              <span>以下模型当前未配置价格，之后新产生的用量按 $0 计：</span>
              {currentlyUnpriced.map((name) => (
                <Tag key={name} style={{ margin: 0 }}>
                  {name}
                </Tag>
              ))}
            </Space>
          )}
          {defaultModelMissing && (
            <span>当前默认模型 {model} 未配置价格，之后新产生的用量按 $0 计。</span>
          )}
        </Flex>
      }
      action={
        onOpenPricing ? (
          <Button size="small" disabled={pricingDisabled} onClick={onOpenPricing}>
            维护价格
          </Button>
        ) : undefined
      }
    />
  );
}

export function UsageStatsCard({
  backend,
  active = true,
  onOpenPricing,
  onEditPricingModel,
  pricingDisabled = false,
}: {
  backend: GatewayBackend;
  active?: boolean;
  onOpenPricing?: () => void;
  onEditPricingModel?: (model: string) => void;
  pricingDisabled?: boolean;
}) {
  const hasLoadedRef = useRef(false);
  const {
    data: status,
    loading,
    error,
    reload,
  } = useResource<RuntimeStatus>(() => backend.getRuntimeStatus(), 'runtime-status', {
    onSuccess: () => {
      hasLoadedRef.current = true;
    },
  });

  usePolling(
    async () => {
      if (!hasLoadedRef.current) return 15000;
      await reload({ quiet: true, keepError: true });
      return 15000;
    },
    active,
    'usage-overview',
  );

  const cardTitle = <Typography.Text strong>用量统计</Typography.Text>;

  if (!status) {
    return (
      <Card size="small" title={cardTitle}>
        {error ? (
          <Alert
            type="error"
            showIcon
            title="读取用量统计失败"
            description={error}
            action={
              <Button size="small" onClick={() => void reload()}>
                重试
              </Button>
            }
          />
        ) : (
          <UiCardsSkeleton cards={1} rows={5} />
        )}
      </Card>
    );
  }

  const summary = status.usageSummary ?? null;
  const unpricedNow = new Set(summary?.currentlyUnpricedModels ?? []);
  if (!summary?.currentModelPriced && status.model) unpricedNow.add(status.model);
  const hasHistoricalUnpriced = (summary?.unpricedModels.length ?? 0) > 0;
  const hasCurrentPricingGap =
    summary !== null &&
    (!summary.pricingConfigured ||
      summary.currentlyUnpricedModels.length > 0 ||
      !summary.currentModelPriced);

  return (
    <Card
      size="small"
      title={cardTitle}
      extra={
        <Space size={8} wrap>
          {onOpenPricing && (
            <Button size="small" disabled={pricingDisabled} onClick={onOpenPricing}>
              维护模型价格
            </Button>
          )}
          <Button
            size="small"
            icon={<ReloadOutlined />}
            loading={loading}
            onClick={() => void reload()}
          >
            刷新
          </Button>
        </Space>
      }
    >
      <Flex vertical gap={14}>
        <Typography.Text type="secondary" className="ui-text-meta">
          用量持续累计（含已删除会话）；估算费用按记账时价格固化，之后修改价格只影响新用量。
        </Typography.Text>
        {error && (
          <Alert
            type="error"
            showIcon
            title="刷新用量统计失败"
            description={error}
            action={
              <Button size="small" onClick={() => void reload()}>
                重试
              </Button>
            }
          />
        )}
        {summary ? (
          <>
            <UsagePricingAlert
              summary={summary}
              model={status.model}
              onOpenPricing={onOpenPricing}
              pricingDisabled={pricingDisabled}
            />
            <Descriptions
              size="small"
              column={{ xs: 1, sm: 2, md: 3 }}
              colon={false}
              items={[
                {
                  key: 'prompt',
                  label: '输入 tokens',
                  children: formatTokens(summary.totals.promptTokens),
                },
                {
                  key: 'completion',
                  label: '输出 tokens',
                  children: formatTokens(summary.totals.completionTokens),
                },
                {
                  key: 'total',
                  label: '合计 tokens',
                  children: formatTokens(summary.totals.totalTokens),
                },
                {
                  key: 'cached',
                  label: '缓存命中 tokens',
                  children: formatTokens(summary.totals.cachedTokens),
                },
                {
                  key: 'reasoning',
                  label: '思考 tokens',
                  children: formatTokens(summary.totals.reasoningTokens),
                },
                {
                  key: 'cost',
                  label: '估算费用',
                  children: (
                    <Space size={6} wrap>
                      <span>{formatCost(summary.totals.estimatedCostUsd)}</span>
                      {hasHistoricalUnpriced && (
                        <Tag color="warning" style={{ margin: 0 }}>
                          含历史缺价用量（已按 $0 记录）
                        </Tag>
                      )}
                      {hasCurrentPricingGap && (
                        <Tag color="warning" style={{ margin: 0 }}>
                          当前缺价，之后新用量按 $0 计
                        </Tag>
                      )}
                    </Space>
                  ),
                },
              ]}
            />
            <Flex vertical gap={8}>
              <Typography.Text strong>按来源</Typography.Text>
              <UsageBreakdownList rows={summary.bySource} labelFor={sourceKindLabel} />
              <Typography.Text type="secondary" className="ui-text-meta">
                按会话类型拆分。后台自审、压缩摘要等调用会直接累加到所属会话，无法单独拆分；
                子代理使用独立会话，因此单独列出。用量持续累计，删除会话或清理计划任务会话不会减少。
              </Typography.Text>
            </Flex>
            <Flex vertical gap={8}>
              <Typography.Text strong>按模型</Typography.Text>
              <UsageBreakdownList
                rows={summary.byModel}
                labelFor={modelLabel}
                actionFor={
                  onEditPricingModel
                    ? (name) =>
                        unpricedNow.has(name) ? (
                          <Button
                            type="link"
                            size="small"
                            style={{ padding: 0 }}
                            disabled={pricingDisabled}
                            onClick={() => onEditPricingModel(name)}
                          >
                            设置价格
                          </Button>
                        ) : null
                    : undefined
                }
              />
              <Typography.Text type="secondary" className="ui-text-meta">
                按记账时的模型归因，中途切换会话模型不会改动历史用量。未配置价格的模型可点击“设置价格”快速维护。
              </Typography.Text>
            </Flex>
          </>
        ) : (
          <Typography.Text type="secondary" className="ui-text-meta">
            当前 daemon 未返回用量汇总信息。
          </Typography.Text>
        )}
      </Flex>
    </Card>
  );
}
