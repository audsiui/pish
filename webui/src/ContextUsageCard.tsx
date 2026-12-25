import { memo } from 'react';
import { Card, Flex, Tag, Typography } from 'antd';
import { contextUsageView } from './contextUsage';
import { formatTokens } from './format';
import type { ContextUsageInfo } from './types';

export const ContextUsageCard = memo(function ContextUsageCard({
  usage,
}: {
  usage: ContextUsageInfo;
}) {
  const view = contextUsageView(usage);
  if (!view) return null;
  const approx = view.approximate ? '~' : '';
  const statusLabel =
    view.level === 'danger'
      ? '接近窗口上限'
      : view.level === 'warning'
        ? '已达压缩阈值'
        : '正常';
  const statusColor =
    view.level === 'danger' ? 'red' : view.level === 'warning' ? 'orange' : undefined;

  return (
    <Card
      size="small"
      className={`settings-section context-usage-card is-${view.level}`}
      title={
        <Flex align="center" gap={8} wrap>
          <Typography.Text strong>上下文占用</Typography.Text>
          <Tag color={statusColor} style={{ margin: 0 }}>
            {statusLabel}
          </Tag>
          <Typography.Text type="secondary" className="ui-text-meta">
            {view.approximate ? '估算' : '精确'}
          </Typography.Text>
        </Flex>
      }
      styles={{ body: { padding: 16 } }}
    >
      <Flex vertical gap={12}>
        <Flex align="baseline" gap={8} wrap>
          <Typography.Text strong style={{ fontSize: 24, lineHeight: 1.15 }}>
            {approx}
            {view.percent}%
          </Typography.Text>
          <Typography.Text type="secondary" className="ui-text-meta">
            {approx}
            {formatTokens(view.used)} / {formatTokens(view.limit)} tokens
          </Typography.Text>
        </Flex>

        <div
          className="context-usage-bar"
          role="progressbar"
          aria-label="上下文占用"
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={view.percent}
          aria-valuetext={`${approx}${view.percent}%`}
        >
          <span
            className="context-usage-fill"
            style={{ transform: `scaleX(${Math.min(100, Math.max(0, view.fillPercent)) / 100})` }}
          />
          {view.thresholdPercent > 0 && view.thresholdPercent < 100 && (
            <span
              className="context-usage-threshold"
              style={{ left: `${view.thresholdPercent}%` }}
              aria-hidden="true"
            />
          )}
        </div>

        <Flex justify="space-between" wrap gap={6}>
          <Typography.Text type="secondary" className="ui-text-meta">
            自动压缩阈值 {formatTokens(view.threshold)} tokens（窗口{' '}
            {view.thresholdPercent.toFixed(1)}%）
          </Typography.Text>
          <Typography.Text
            type={view.remainingToThreshold > 0 ? 'secondary' : 'warning'}
            className="ui-text-meta"
          >
            {view.remainingToThreshold > 0
              ? `距阈值还剩 ${formatTokens(view.remainingToThreshold)} tokens`
              : '下次模型请求前会自动压缩'}
          </Typography.Text>
        </Flex>

        <div className="context-usage-breakdown">
          <div className="context-usage-breakdown-row">
            <span>系统提示词</span>
            <b>{formatTokens(usage.systemPromptTokens)}</b>
          </div>
          <div className="context-usage-breakdown-row">
            <span>工具定义</span>
            <b>{formatTokens(usage.toolTokens)}</b>
          </div>
          <div className="context-usage-breakdown-row">
            <span>对话消息（{usage.messageCount} 条）</span>
            <b>{formatTokens(usage.messageTokens)}</b>
          </div>
          <div className="context-usage-breakdown-row">
            <span>预留输出</span>
            <b>{formatTokens(usage.reservedOutputTokens)}</b>
          </div>
        </div>

        <Typography.Text type="secondary" className="ui-text-meta" style={{ lineHeight: 1.6 }}>
          {view.approximate
            ? '分项为估算值，总占用以模型返回的 Token 用量为准。'
            : '总占用基于模型返回的精确用量，分项按上下文构成拆分。'}
        </Typography.Text>
      </Flex>
    </Card>
  );
});
