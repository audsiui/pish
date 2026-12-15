import {
  Alert,
  Avatar,
  Badge,
  Button,
  Drawer,
  Flex,
  List,
  Progress,
  Tag,
  Tooltip,
  Typography,
  theme,
} from 'antd';
import {
  ApartmentOutlined,
  CheckCircleOutlined,
  ClockCircleOutlined,
  CloseCircleOutlined,
  LoadingOutlined,
  ReloadOutlined,
  WarningOutlined,
} from '@ant-design/icons';
import type { ReactNode } from 'react';
import { UiEmptyState } from './UiState';
import {
  formatSubagentDuration,
  isSubagentActive,
  oneLineText,
  subagentActivity,
  subagentStatusColor,
  subagentStatusLabel,
} from './subagentFormat';
import {
  formatCacheHitRate,
  formatCost,
  formatTokens,
} from './format';
import type { SubagentInfo } from './types';

interface SubagentsDrawerProps {
  open: boolean;
  onClose: () => void;
  subagents: SubagentInfo[];
  runningCount: number;
  loading?: boolean;
  activeSubagentId: string | null;
  onSelect: (subagent: SubagentInfo) => void;
  onRefresh: () => void | Promise<void>;
}

function StatusIcon({ status }: { status: string }) {
  const { token } = theme.useToken();
  if (status === 'running') return <LoadingOutlined spin style={{ color: token.colorPrimary }} />;
  if (status === 'stopping') return <LoadingOutlined spin style={{ color: token.colorWarning }} />;
  if (status === 'completed') return <CheckCircleOutlined style={{ color: token.colorSuccess }} />;
  if (status === 'failed') return <CloseCircleOutlined style={{ color: token.colorError }} />;
  if (status === 'interrupted' || status === 'timeout') {
    return <WarningOutlined style={{ color: token.colorWarning }} />;
  }
  return <ClockCircleOutlined style={{ color: token.colorTextSecondary }} />;
}

function Metric({ label, value }: { label: string; value: ReactNode }) {
  return (
    <Typography.Text type="secondary" style={{ fontSize: 11.5 }}>
      {label} <Typography.Text style={{ fontSize: 11.5 }}>{value}</Typography.Text>
    </Typography.Text>
  );
}

export function SubagentsDrawer({
  open,
  onClose,
  subagents,
  runningCount,
  loading = false,
  activeSubagentId,
  onSelect,
  onRefresh,
}: SubagentsDrawerProps) {
  const { token } = theme.useToken();

  return (
    <Drawer
      open={open}
      onClose={onClose}
      placement="right"
      size="min(92vw, 460px)"
      title={
        <Flex align="center" gap={8}>
          <ApartmentOutlined style={{ color: token.colorPrimary }} />
          <span>子代理</span>
          {subagents.length > 0 && (
            <Badge
              count={runningCount > 0 ? runningCount : subagents.length}
              showZero
              color={runningCount > 0 ? token.colorPrimary : token.colorTextTertiary}
              size="small"
            />
          )}
        </Flex>
      }
      extra={
        <Tooltip title="刷新子代理状态">
          <Button
            size="small"
            icon={<ReloadOutlined />}
            loading={loading}
            onClick={() => void onRefresh()}
          >
            刷新
          </Button>
        </Tooltip>
      }
      rootClassName="subagents-drawer"
      styles={{ body: { padding: '8px 14px 24px' } }}
    >
      <Flex vertical gap={10} style={{ minHeight: 0 }}>
        <Typography.Paragraph type="secondary" style={{ margin: 0, fontSize: 12.5, lineHeight: 1.55 }}>
          WebUI 会话通过 delegate_task 派发的子代理。模型与工具集和父代理保持一致；点击任意一项切换查看实时状态与只读对话记录。
        </Typography.Paragraph>
        <Flex wrap gap={6}>
          <Tag color="processing" style={{ margin: 0 }}>
            运行中 {runningCount}
          </Tag>
          <Tag style={{ margin: 0 }}>共 {subagents.length} 个</Tag>
        </Flex>
        {subagents.length === 0 ? (
          <UiEmptyState
            compact
            icon={<ApartmentOutlined />}
            title="暂无子代理"
            description="当前会话还没有派发过子代理。派发后会在这里实时显示运行进度、工具调用和结果。"
          />
        ) : (
          <List
            dataSource={subagents}
            loading={loading}
            split={false}
            rowKey={(item) => item.subagentId}
            style={{ marginTop: 2 }}
            renderItem={(item) => {
              const live = item.live;
              const result = item.result;
              const active = isSubagentActive(item.status);
              const selected = item.subagentId === activeSubagentId;
              const summary = result?.error?.trim()
                ? oneLineText(result.error)
                : result?.summary?.trim()
                  ? oneLineText(result.summary, 260)
                  : '';
              return (
                <List.Item
                  key={item.subagentId}
                  className={`subagent-roster-item${selected ? ' is-active' : ''}`}
                  onClick={() => onSelect(item)}
                  style={{
                    cursor: 'pointer',
                    display: 'block',
                    padding: '11px 12px',
                    marginBottom: 8,
                    borderRadius: 14,
                    border: `1px solid ${selected ? token.colorPrimary : token.colorBorderSecondary}`,
                    background: selected ? token.colorPrimaryBg : token.colorBgContainer,
                    transition: 'border-color 160ms ease, background 160ms ease',
                  }}
                >
                  <Flex vertical gap={7} style={{ minWidth: 0 }}>
                    <Flex align="flex-start" gap={9} style={{ minWidth: 0 }}>
                      <Avatar
                        shape="square"
                        size={32}
                        icon={<ApartmentOutlined />}
                        style={{
                          flex: 'none',
                          background: active ? token.colorPrimaryBg : token.colorFillTertiary,
                          color: active ? token.colorPrimary : token.colorTextSecondary,
                          borderRadius: token.borderRadius,
                        }}
                      />
                      <Flex vertical gap={3} style={{ flex: 1, minWidth: 0 }}>
                        <Typography.Text
                          strong
                          ellipsis={{ tooltip: item.goal }}
                          style={{ fontSize: 13.5, lineHeight: 1.4 }}
                        >
                          {item.goal}
                        </Typography.Text>
                        <Flex wrap gap={6} align="center">
                          <Tag
                            color={subagentStatusColor(item.status)}
                            icon={<StatusIcon status={item.status} />}
                            style={{ margin: 0, fontSize: 11.5 }}
                          >
                            {subagentStatusLabel(item.status)}
                          </Tag>
                          <Typography.Text type="secondary" style={{ fontSize: 11.5 }}>
                            任务 {item.taskIndex + 1} · {item.delegationId}
                          </Typography.Text>
                        </Flex>
                      </Flex>
                    </Flex>

                    <Typography.Text
                      type="secondary"
                      ellipsis={{ tooltip: subagentActivity(item) }}
                      style={{ fontSize: 12 }}
                    >
                      {active ? subagentActivity(item) : summary || subagentActivity(item)}
                    </Typography.Text>

                    {live && (
                      <Flex vertical gap={5}>
                        {live.maxIterations > 0 && (
                          <Progress
                            percent={Math.min(
                              100,
                              Math.round((live.iteration / live.maxIterations) * 100),
                            )}
                            size="small"
                            format={() => `${live.iteration}/${live.maxIterations}`}
                          />
                        )}
                        <Flex wrap gap={8} style={{ rowGap: 3 }}>
                          <Metric label="运行" value={formatSubagentDuration(live.runningSeconds)} />
                          <Metric label="工具" value={live.toolCount} />
                          <Metric label="请求" value={live.requests} />
                          <Metric
                            label="输入 / 输出"
                            value={`${formatTokens(live.promptTokens)} / ${formatTokens(live.completionTokens)}`}
                          />
                          <Metric
                            label="缓存"
                            value={`${formatTokens(live.cachedTokens)} (${formatCacheHitRate(live.cachedTokens, live.promptTokens)})`}
                          />
                          <Metric label="费用" value={formatCost(live.estimatedCostUsd)} />
                        </Flex>
                        {live.lastText.trim() && (
                          <Typography.Paragraph
                            type="secondary"
                            ellipsis={{ rows: 2 }}
                            style={{
                              margin: 0,
                              fontSize: 12,
                              whiteSpace: 'pre-wrap',
                              wordBreak: 'break-word',
                            }}
                          >
                            {live.lastText}
                          </Typography.Paragraph>
                        )}
                        {live.retry && (
                          <Alert
                            type="warning"
                            showIcon
                            title={`重试 ${live.retry.attempt}/${live.retry.maxAttempts}`}
                            description={live.retry.reason}
                            style={{ padding: '5px 8px', fontSize: 12 }}
                          />
                        )}
                      </Flex>
                    )}

                    {result && (
                      <Flex vertical gap={5}>
                        {result.error?.trim() && (
                          <Alert
                            type="error"
                            showIcon
                            title={oneLineText(result.error, 240)}
                            style={{ padding: '5px 8px', fontSize: 12 }}
                          />
                        )}
                        <Flex wrap gap={8} style={{ rowGap: 3 }}>
                          <Metric
                            label="耗时"
                            value={formatSubagentDuration(result.durationSeconds)}
                          />
                          <Metric label="模型调用" value={result.apiCalls} />
                          <Metric
                            label="输入 / 输出"
                            value={`${formatTokens(result.promptTokens)} / ${formatTokens(result.completionTokens)}`}
                          />
                          <Metric
                            label="缓存"
                            value={`${formatTokens(result.cachedTokens)} (${formatCacheHitRate(result.cachedTokens, result.promptTokens)})`}
                          />
                          <Metric label="费用" value={formatCost(result.costUsd)} />
                        </Flex>
                        {result.summaryTruncated && (
                          <Typography.Text type="secondary" style={{ fontSize: 11.5 }}>
                            摘要已截断
                            {result.summaryFullPath ? ` · 完整输出：${result.summaryFullPath}` : ''}
                          </Typography.Text>
                        )}
                      </Flex>
                    )}
                  </Flex>
                </List.Item>
              );
            }}
          />
        )}
      </Flex>
    </Drawer>
  );
}
