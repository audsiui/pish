import { useEffect, useId, useRef, useState, type ReactNode } from 'react';
import {
  Alert,
  Button,
  Card,
  Flex,
  Space,
  Table,
  Tag,
  Tooltip,
  Typography,
  type TableColumnsType,
} from 'antd';
import {
  DownOutlined,
  ReloadOutlined,
  UpOutlined,
  WarningOutlined,
} from '@ant-design/icons';
import type { GatewayBackend } from './gatewayBackend';
import { formatCompactTokens, formatCost, formatTokens } from './format';
import { usePolling } from './usePolling';
import { subscribeSettingsChanged } from './settingsEvents';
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

const TOKEN_COLUMNS: Array<{
  key: keyof UsageBreakdownInfo['usage'];
  title: string;
  width: number;
}> = [
  { key: 'promptTokens', title: '输入', width: 96 },
  { key: 'completionTokens', title: '输出', width: 96 },
  { key: 'totalTokens', title: '合计', width: 96 },
  { key: 'cachedTokens', title: '缓存', width: 96 },
  { key: 'reasoningTokens', title: '思考', width: 96 },
];

function sourceKindLabel(name: string): string {
  return SOURCE_KIND_LABELS[name] ?? (name || '未知来源');
}

function modelLabel(name: string): string {
  return name || '未知模型';
}

function TokenValue({ label, value }: { label: string; value: number }) {
  const full = formatTokens(value);
  return (
    <Tooltip title={`${full} tokens`}>
      <span className="usage-num" aria-label={`${label} tokens：${full}`}>
        {full}
      </span>
    </Tooltip>
  );
}

function CostValue({ value }: { value: number }) {
  const text = formatCost(value);
  return (
    <Tooltip title={`估算费用 ${text}`}>
      <span className="usage-num usage-cost-cell" aria-label={`估算费用：${text}`}>
        {text}
      </span>
    </Tooltip>
  );
}

function UsageBreakdownTable({
  title,
  titleId,
  nameTitle,
  rows,
  labelFor,
  actionFor,
  note,
}: {
  title: string;
  titleId: string;
  nameTitle: string;
  rows: UsageBreakdownInfo[];
  labelFor: (name: string) => string;
  actionFor?: (name: string) => ReactNode;
  note: string;
}) {
  const columns: TableColumnsType<UsageBreakdownInfo> = [
    {
      title: nameTitle,
      dataIndex: 'name',
      key: 'name',
      width: actionFor ? 200 : 188,
      ellipsis: { showTitle: false },
      render: (name: string) => {
        const label = labelFor(name);
        return (
          <Tooltip title={label} placement="topLeft">
            <span className="usage-name-cell">{label}</span>
          </Tooltip>
        );
      },
    },
    ...TOKEN_COLUMNS.map((column) => ({
      title: column.title,
      key: column.key,
      width: column.width,
      align: 'right' as const,
      render: (_: unknown, row: UsageBreakdownInfo) => (
        <TokenValue label={column.title} value={row.usage[column.key]} />
      ),
    })),
    {
      title: '费用',
      key: 'cost',
      width: 112,
      align: 'right' as const,
      render: (_: unknown, row: UsageBreakdownInfo) => (
        <CostValue value={row.usage.estimatedCostUsd} />
      ),
    },
    ...(actionFor
      ? [
          {
            title: '操作',
            key: 'action',
            width: 92,
            align: 'right' as const,
            render: (_: unknown, row: UsageBreakdownInfo) => actionFor(row.name),
          },
        ]
      : []),
  ];
  const scrollX =
    188 +
    TOKEN_COLUMNS.reduce((total, column) => total + column.width, 0) +
    112 +
    (actionFor ? 104 : 0);

  return (
    <section className="usage-breakdown" aria-labelledby={titleId}>
      <Typography.Text id={titleId} strong className="usage-breakdown-title">
        {title}
      </Typography.Text>
      <div className="usage-table-shell">
        <Table<UsageBreakdownInfo>
          className="usage-breakdown-table"
          columns={columns}
          dataSource={rows}
          rowKey="name"
          size="small"
          pagination={false}
          tableLayout="fixed"
          scroll={{ x: scrollX }}
          rowClassName="runtime-usage-row"
          locale={{
            emptyText: (
              <Typography.Text type="secondary" className="ui-text-meta">
                暂无用量记录
              </Typography.Text>
            ),
          }}
        />
      </div>
      <Typography.Text type="secondary" className="ui-text-meta usage-breakdown-note">
        {note}
      </Typography.Text>
    </section>
  );
}

function UsagePricingNotice({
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
  const [expanded, setExpanded] = useState(false);
  const detailsId = useId();
  const historicalUnpriced = summary.unpricedModels;
  const currentlyUnpriced = summary.currentlyUnpricedModels;
  const defaultModelMissing =
    summary.pricingConfigured &&
    !summary.currentModelPriced &&
    Boolean(model) &&
    !currentlyUnpriced.includes(model);
  const hasCurrentGap =
    summary.pricingConfigured && (currentlyUnpriced.length > 0 || defaultModelMissing);
  const needsWarning =
    !summary.pricingConfigured || historicalUnpriced.length > 0 || hasCurrentGap;
  if (!needsWarning) return null;

  const detailGroups = [
    {
      key: 'current',
      label: '当前缺价',
      models: summary.pricingConfigured ? currentlyUnpriced : [],
    },
    {
      key: 'default',
      label: '默认模型缺价',
      models: defaultModelMissing ? [model] : [],
    },
    {
      key: 'history',
      label: '历史缺价',
      models: historicalUnpriced,
    },
  ].filter((group) => group.models.length > 0);

  const summaryParts: string[] = [];
  if (!summary.pricingConfigured) {
    summaryParts.push(
      '尚未配置任何模型价格，之后新产生的用量按 $0 计；估算费用为历史已记录值，在下方“模型计费”填写单价只影响之后的新用量',
    );
  } else {
    if (currentlyUnpriced.length > 0) {
      summaryParts.push(
        `${currentlyUnpriced.length} 个模型当前缺价，之后新产生的用量按 $0 计`,
      );
    }
    if (defaultModelMissing) {
      summaryParts.push(`默认模型 ${model} 未配置价格，之后新产生的用量按 $0 计`);
    }
  }
  if (historicalUnpriced.length > 0) {
    summaryParts.push(
      `${historicalUnpriced.length} 个模型的部分历史用量缺价，已按 $0 记录（实际花费更高）`,
    );
  }
  const title = !summary.pricingConfigured
    ? '未配置模型价格'
    : hasCurrentGap
      ? '部分模型缺少价格'
      : '部分历史用量缺价';

  return (
    <div className="usage-pricing-notice" role="note" aria-label={title}>
      <WarningOutlined className="usage-pricing-notice-icon" aria-hidden="true" />
      <div className="usage-pricing-notice-main">
        <div className="usage-pricing-notice-head">
          <Typography.Text strong>{title}</Typography.Text>
          <Typography.Text type="secondary" className="ui-text-meta">
            {summaryParts.join('；')}。
          </Typography.Text>
        </div>
        {detailGroups.length > 0 && (
          <div
            id={detailsId}
            className="usage-pricing-notice-details"
            hidden={!expanded}
          >
            {detailGroups.map((group) => (
              <div key={group.key} className="usage-pricing-notice-group">
                <span className="usage-pricing-notice-group-label">{group.label}</span>
                <div className="usage-pricing-notice-tags">
                  {group.models.map((name) => (
                    <Tag key={name} className="usage-pricing-tag">
                      {group.key === 'history' ? name : modelLabel(name)}
                    </Tag>
                  ))}
                </div>
              </div>
            ))}
          </div>
        )}
      </div>
      <div className="usage-pricing-notice-actions">
        {detailGroups.length > 0 && (
          <Button
            size="small"
            type="text"
            icon={expanded ? <UpOutlined /> : <DownOutlined />}
            aria-expanded={expanded}
            aria-controls={detailsId}
            onClick={() => setExpanded((value) => !value)}
          >
            {expanded ? '收起明细' : '查看缺价模型'}
          </Button>
        )}
        {onOpenPricing && (
          <Button size="small" disabled={pricingDisabled} onClick={onOpenPricing}>
            维护价格
          </Button>
        )}
      </div>
    </div>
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

  const reloadRef = useRef(reload);
  useEffect(() => {
    reloadRef.current = reload;
  }, [reload]);

  useEffect(() => {
    if (!active) return;
    return subscribeSettingsChanged(() => {
      void reloadRef.current({ quiet: true, keepError: true });
    });
  }, [active]);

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
      <Card size="small" className="usage-stats-card" title={cardTitle}>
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
  if (summary && !summary.currentModelPriced && status.model) unpricedNow.add(status.model);
  const hasPricingWarning = Boolean(
    summary &&
      (!summary.pricingConfigured ||
        (summary.unpricedModels?.length ?? 0) > 0 ||
        unpricedNow.size > 0),
  );

  const tokenItems: Array<{ key: string; label: string; value: number }> = summary
    ? [
        { key: 'total', label: '合计 tokens', value: summary.totals.totalTokens },
        { key: 'prompt', label: '输入 tokens', value: summary.totals.promptTokens },
        { key: 'completion', label: '输出 tokens', value: summary.totals.completionTokens },
        { key: 'cached', label: '缓存命中 tokens', value: summary.totals.cachedTokens },
        { key: 'reasoning', label: '思考 tokens', value: summary.totals.reasoningTokens },
      ]
    : [];

  return (
    <Card
      size="small"
      className="usage-stats-card"
      title={cardTitle}
      extra={
        <Space size={8} wrap>
          {onOpenPricing && !hasPricingWarning && (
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
            <div className="usage-kpi-grid">
              <div className="usage-kpi usage-kpi-cost">
                <span className="usage-kpi-label">估算费用</span>
                <Tooltip title={`估算费用 ${formatCost(summary.totals.estimatedCostUsd)}`}>
                  <span
                    className="usage-kpi-value usage-kpi-cost-value"
                    aria-label={`估算费用：${formatCost(summary.totals.estimatedCostUsd)}`}
                  >
                    {formatCost(summary.totals.estimatedCostUsd)}
                  </span>
                </Tooltip>
                <span className="usage-kpi-hint">按记账时价格固化</span>
              </div>
              {tokenItems.map((item) => {
                const full = formatTokens(item.value);
                return (
                  <div key={item.key} className="usage-kpi">
                    <span className="usage-kpi-label">{item.label}</span>
                    <Tooltip title={`${full} tokens`}>
                      <span
                        className="usage-kpi-value"
                        aria-label={`${item.label}：${full}`}
                      >
                        {formatCompactTokens(item.value)}
                      </span>
                    </Tooltip>
                  </div>
                );
              })}
            </div>
            <UsagePricingNotice
              summary={summary}
              model={status.model}
              onOpenPricing={onOpenPricing}
              pricingDisabled={pricingDisabled}
            />
            <div className="usage-breakdowns">
              <UsageBreakdownTable
                title="按来源"
                titleId="usage-by-source-title"
                nameTitle="来源"
                rows={summary.bySource}
                labelFor={sourceKindLabel}
                note="按会话类型拆分。后台自审、压缩摘要等调用会直接累加到所属会话，无法单独拆分；子代理使用独立会话，因此单独列出。用量持续累计，删除会话或清理计划任务会话不会减少。"
              />
              <UsageBreakdownTable
                title="按模型"
                titleId="usage-by-model-title"
                nameTitle="模型"
                rows={summary.byModel}
                labelFor={modelLabel}
                actionFor={
                  onEditPricingModel && summary.byModel.some((row) => unpricedNow.has(row.name))
                    ? (name) =>
                        unpricedNow.has(name) ? (
                          <Button
                            type="link"
                            size="small"
                            className="usage-price-action-btn"
                            style={{ padding: 0 }}
                            disabled={pricingDisabled}
                            onClick={() => onEditPricingModel(name)}
                          >
                            设置价格
                          </Button>
                        ) : null
                    : undefined
                }
                note="按记账时的模型归因，中途切换会话模型不会改动历史用量。未配置价格的模型可点击“设置价格”快速维护。"
              />
            </div>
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
