import {
  Alert,
  Avatar,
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
import { ErrorBoundary } from './ErrorBoundary';
import { UiCardsSkeleton, UiEmptyState } from './UiPrimitives';
import { UI_TEXT } from './messages';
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
import { retryReasonLabel } from './messages';
import type { SubagentInfo } from './types';

interface SubagentsDrawerProps {
  open: boolean;
  onClose: () => void;
  afterOpenChange?: (open: boolean) => void;
  subagents: SubagentInfo[];
  runningCount: number;
  loading?: boolean;
  error?: string | null;
  activeSubagentId: string | null;
  onSelect: (subagent: SubagentInfo) => void;
  onRefresh: () => void | Promise<void>;
}

function StatusIcon({ status }: { status: string }) {
  const { token } = theme.useToken();
  if (status === 'running') {
    return <LoadingOutlined spin aria-hidden="true" style={{ color: token.colorPrimary }} />;
  }
  if (status === 'stopping') {
    return <LoadingOutlined spin aria-hidden="true" style={{ color: token.colorWarning }} />;
  }
  if (status === 'completed') {
    return <CheckCircleOutlined aria-hidden="true" style={{ color: token.colorSuccess }} />;
  }
  if (status === 'failed') {
    return <CloseCircleOutlined aria-hidden="true" style={{ color: token.colorError }} />;
  }
  if (status === 'interrupted' || status === 'timeout') {
    return <WarningOutlined aria-hidden="true" style={{ color: token.colorWarning }} />;
  }
  return <ClockCircleOutlined aria-hidden="true" style={{ color: token.colorTextSecondary }} />;
}

function Metric({ label, value }: { label: string; value: ReactNode }) {
  return (
    <span className="subagent-metric-item">
      <span className="subagent-metric-label">{label}：</span>
      <span className="subagent-metric-value">{value}</span>
    </span>
  );
}

export function SubagentsDrawer({
  open,
  onClose,
  afterOpenChange,
  subagents,
  runningCount,
  loading = false,
  error = null,
  activeSubagentId,
  onSelect,
  onRefresh,
}: SubagentsDrawerProps) {
  const { token } = theme.useToken();

  return (
    <Drawer
      open={open}
      onClose={onClose}
      afterOpenChange={afterOpenChange}
      destroyOnHidden
      placement="right"
      size="min(94vw, 480px)"
      closable={{ placement: 'end' }}
      title={
        <Flex align="center" gap={8}>
          <ApartmentOutlined style={{ color: token.colorPrimary }} />
          <span>子代理</span>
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
            {UI_TEXT.refresh}
          </Button>
        </Tooltip>
      }
      rootClassName="subagents-drawer"
      styles={{ body: { padding: '8px 14px 24px' } }}
    >
      <ErrorBoundary
        compact
        title="面板内容渲染异常"
        description="可重试或关闭抽屉后继续其他操作。"
        resetKey={open}
        onClose={onClose}
      >
        <Flex vertical gap={10} style={{ minHeight: 0 }}>
          <Flex wrap gap={6}>
            <Tag color="processing" style={{ margin: 0 }}>
              运行中 {runningCount}
            </Tag>
            <Tag style={{ margin: 0 }}>共 {subagents.length} 个</Tag>
          </Flex>
          {loading && subagents.length === 0 ? (
            <UiCardsSkeleton cards={3} rows={2} />
          ) : error && subagents.length === 0 ? (
            <UiEmptyState
              compact
              tone="danger"
              icon={<CloseCircleOutlined />}
              title="加载子代理失败"
              description={error}
              actions={
                <Button
                  icon={<ReloadOutlined />}
                  loading={loading}
                  onClick={() => void onRefresh()}
                >
                  {UI_TEXT.retry}
                </Button>
              }
            />
          ) : subagents.length === 0 ? (
            <UiEmptyState
              compact
              icon={<ApartmentOutlined />}
              title="暂无子代理"
              description="当前会话还没有派发过子代理。派发后会在这里实时显示运行进度、工具调用和结果。"
            />
          ) : (
            <>
              {error && (
                <Alert
                  type="error"
                  showIcon
                  title="刷新子代理失败"
                  description={error}
                  action={
                    <Button
                      size="small"
                      loading={loading}
                      onClick={() => void onRefresh()}
                    >
                      {UI_TEXT.retry}
                    </Button>
                  }
                />
              )}
              <List
                dataSource={subagents}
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
                        display: 'block',
                        padding: '11px 12px',
                        marginBottom: 8,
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
                            <button
                              type="button"
                              className="card-title-action"
                              onClick={(event) => {
                                event.stopPropagation();
                                onSelect(item);
                              }}
                              aria-current={selected ? 'true' : undefined}
                              title={item.goal}
                              style={{ fontSize: 14, lineHeight: 1.4 }}
                            >
                              {item.goal}
                            </button>
                            <Flex wrap gap={6} align="center">
                              <Tag
                                color={subagentStatusColor(item.status)}
                                icon={<StatusIcon status={item.status} />}
                                className="ui-text-meta"
                                style={{ margin: 0 }}
                              >
                                {subagentStatusLabel(item.status)}
                              </Tag>
                              <Typography.Text type="secondary" className="ui-text-meta">
                                任务 {item.taskIndex + 1}
                              </Typography.Text>

                            </Flex>
                          </Flex>
                        </Flex>

                        <Typography.Text
                          type="secondary"
                          ellipsis={{ tooltip: subagentActivity(item) }}
                          className="ui-text-meta"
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
                                format={() => `${live.iteration}/${live.maxIterations} 轮`}
                              />
                            )}
                            <div className="subagent-metric-grid">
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
                            </div>
                            {live.lastText.trim() && (
                              <Typography.Paragraph
                                type="secondary"
                                ellipsis={{ rows: 2 }}
                                className="ui-text-meta"
                                style={{
                                  margin: 0,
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
                                description={retryReasonLabel(live.retry.reason)}
                                className="ui-text-meta"
                                style={{ padding: '5px 8px' }}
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
                                className="ui-text-meta"
                                style={{ padding: '5px 8px' }}
                              />
                            )}
                            <div className="subagent-metric-grid">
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
                            </div>
                            {result.summaryTruncated && (
                              <Typography.Text type="secondary" className="ui-text-meta">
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
            </>
          )}
        </Flex>
      </ErrorBoundary>
    </Drawer>
  );
}
