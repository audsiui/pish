import {
  Alert,
  Avatar,
  Button,
  Card,
  Collapse,
  Descriptions,
  Flex,
  Progress,
  Space,
  Tag,
  Typography,
  theme,
} from 'antd';
import {
  ApartmentOutlined,
  ArrowLeftOutlined,
  ClockCircleOutlined,
  HistoryOutlined,
  ReloadOutlined,
  UserOutlined,
} from '@ant-design/icons';
import { AssistantTurn } from './AssistantTurn';
import { AttachmentGrid } from './AttachmentGrid';
import { Markdown } from './Markdown';
import { SystemNoticeCard } from './SystemNoticeCard';
import { FADE_IN_TRANSITION } from './motionUi';
import { MotionFlex } from './motionPrimitives';
import { UiCardsSkeleton, UiEmptyState } from './UiPrimitives';
import {
  cacheHitRate,
  formatCacheHitRate,
  formatCost,
  formatTokens,
} from './format';
import {
  formatSubagentDuration,
  isSubagentActive,
  subagentStatusColor,
  subagentStatusLabel,
} from './subagentFormat';
import { retryReasonLabel, subagentExitReasonLabel } from './messages';
import type { SubagentDetailResult } from './types';


interface SubagentViewProps {
  detail: SubagentDetailResult | null;
  loading: boolean;
  error: string | null;
  onBack: () => void;
  onOpenList: () => void;
  onRetry?: () => void;
  onLoadOlder: () => Promise<void> | void;
  loadingOlder: boolean;
}

const noopClarifyAnswer = async () => undefined;

export function SubagentView({
  detail,
  loading,
  error,
  onBack,
  onOpenList,
  onRetry,
  onLoadOlder,
  loadingOlder,
}: SubagentViewProps) {
  const { token } = theme.useToken();

  if (!detail) {
    if (error) {
      return (
        <Flex flex={1} align="center" justify="center" className="empty-wrap">
          <Card size="small" style={{ maxWidth: 520, width: '100%' }}>
            <Flex vertical gap={12}>
              <Alert type="error" showIcon title="无法加载子代理" description={error} />
              <Space wrap>
                {onRetry && (
                  <Button
                    type="primary"
                    icon={<ReloadOutlined />}
                    loading={loading}
                    onClick={onRetry}
                  >
                    重试
                  </Button>
                )}
                <Button icon={<ArrowLeftOutlined />} onClick={onBack}>
                  返回父会话
                </Button>
                <Button icon={<ReloadOutlined />} onClick={onOpenList}>
                  查看子代理列表
                </Button>
              </Space>
            </Flex>
          </Card>
        </Flex>
      );
    }
    return (
      <Flex
        vertical
        flex={1}
        className="subagent-view"
        style={{ minHeight: 0 }}
        role="status"
        aria-live="polite"
        aria-label={loading ? '正在加载子代理' : '正在准备子代理视图'}
      >
        <div className="subagent-view-scroll">
          <div className="subagent-view-inner">
            <UiCardsSkeleton cards={2} rows={5} />
          </div>
        </div>
      </Flex>
    );
  }

  const subagent = detail.subagent;
  const live = subagent.live ?? null;
  const result = subagent.result ?? null;
  const active = isSubagentActive(subagent.status);
  const model = subagent.model || live?.model || result?.model || '沿用父代理模型';
  const durationSeconds = live?.runningSeconds ?? result?.durationSeconds ?? 0;
  const requests = live?.requests ?? result?.apiCalls ?? 0;
  const promptTokens = live?.promptTokens ?? result?.promptTokens ?? 0;
  const completionTokens = live?.completionTokens ?? result?.completionTokens ?? 0;
  const cachedTokens = live?.cachedTokens ?? result?.cachedTokens ?? 0;
  const cacheRate = cacheHitRate(cachedTokens, promptTokens);
  const cacheRateLabel = formatCacheHitRate(cachedTokens, promptTokens);
  const costUsd = live?.estimatedCostUsd ?? result?.costUsd ?? 0;
  const contextTokens = live?.contextTokens ?? 0;
  const livePercent =
    live && live.maxIterations > 0
      ? Math.min(100, Math.round((live.iteration / live.maxIterations) * 100))
      : null;

  return (
    <MotionFlex
      vertical
      flex={1}
      className="subagent-view"
      style={{ minHeight: 0 }}
      initial={{ opacity: 0 }}
      animate={{ opacity: 1 }}
      transition={FADE_IN_TRANSITION}
    >
      <div className="subagent-view-scroll">
        <Flex vertical gap={12} className="subagent-view-inner">
          <Card size="small" className="subagent-status-card">
            <Flex vertical gap={12}>
              <Flex align="flex-start" gap={10} style={{ minWidth: 0 }}>
                <Avatar
                  shape="square"
                  size={40}
                  icon={<ApartmentOutlined />}
                  style={{
                    flex: 'none',
                    background: active ? token.colorPrimaryBg : token.colorFillTertiary,
                    color: active ? token.colorPrimary : token.colorTextSecondary,
                    borderRadius: token.borderRadiusLG,
                  }}
                />
                <Flex vertical gap={6} style={{ flex: 1, minWidth: 0 }}>
                  <Flex wrap gap={6} align="center">
                    <Tag
                      color={subagentStatusColor(subagent.status)}
                      icon={
                        active ? (
                          <ClockCircleOutlined spin={subagent.status === 'running'} />
                        ) : undefined
                      }
                      style={{ margin: 0 }}
                    >
                      {subagentStatusLabel(subagent.status)}
                    </Tag>
                    <Tag style={{ margin: 0 }}>任务 {subagent.taskIndex + 1}</Tag>
                    <Tag style={{ margin: 0 }}>只读</Tag>
                    <Typography.Text type="secondary" className="ui-text-meta">
                      {subagent.delegationId} · {subagent.subagentId}
                    </Typography.Text>
                  </Flex>
                  <Typography.Paragraph
                    strong
                    style={{
                      margin: 0,
                      fontSize: 14,
                      lineHeight: 1.55,
                      whiteSpace: 'pre-wrap',
                      wordBreak: 'break-word',
                    }}
                  >
                    {subagent.goal}
                  </Typography.Paragraph>
                </Flex>
              </Flex>

              <Descriptions
                size="small"
                column={{ xs: 1, sm: 2, md: 3 }}
                colon={false}
                items={[
                  { key: 'model', label: '模型', children: model },
                  {
                    key: 'duration',
                    label: '耗时',
                    children: formatSubagentDuration(durationSeconds),
                  },
                  { key: 'requests', label: '模型调用', children: requests },
                  ...(live
                    ? [{ key: 'tools', label: '工具调用', children: live.toolCount }]
                    : []),
                  {
                    key: 'tokens',
                    label: '输入 / 输出',
                    children: `${formatTokens(promptTokens)} / ${formatTokens(completionTokens)}`,
                  },
                  {
                    key: 'cached',
                    label: '缓存命中',
                    children: `${formatTokens(cachedTokens)} tokens`,
                  },
                  {
                    key: 'cacheRate',
                    label: '缓存命中率',
                    children: (
                      <Flex align="center" gap={6} style={{ minWidth: 0 }}>
                        <Progress
                          percent={Number(cacheRate.toFixed(1))}
                          showInfo={false}
                          size="small"
                          style={{ margin: 0, flex: 1, minWidth: 48 }}
                        />
                        <Typography.Text className="ui-text-meta">
                          {cacheRateLabel}
                        </Typography.Text>
                      </Flex>
                    ),
                  },
                  ...(contextTokens > 0
                    ? [
                        {
                          key: 'context',
                          label: '上下文',
                          children: formatTokens(contextTokens),
                        },
                      ]
                    : []),
                  { key: 'cost', label: '费用', children: formatCost(costUsd) },
                ]}
              />

              {live && (
                <Flex vertical gap={8}>
                  {livePercent != null && (
                    <Progress
                      percent={livePercent}
                      size="small"
                      format={() => `第 ${live.iteration}/${live.maxIterations} 轮`}
                    />
                  )}
                  <Flex wrap gap={8} align="center">
                    {live.lastTool && (
                      <>
                        <Typography.Text type="secondary" className="ui-text-meta">
                          当前工具
                        </Typography.Text>
                        <Tag color="processing" style={{ margin: 0 }}>
                          {live.lastTool}
                        </Tag>
                      </>
                    )}
                    {live.lastToolPreview && (
                      <Typography.Text
                        type="secondary"
                        ellipsis={{ tooltip: live.lastToolPreview }}
                        className="ui-text-meta"
                        style={{ minWidth: 0 }}
                      >
                        {live.lastToolPreview}
                      </Typography.Text>
                    )}
                    {live.requests > 0 && (
                      <Typography.Text type="secondary" className="ui-text-meta">
                        请求 {live.requests} 次
                      </Typography.Text>
                    )}
                  </Flex>
                  {live.retry && (
                    <Alert
                      type="warning"
                      showIcon
                      title={`模型重试 ${live.retry.attempt}/${live.retry.maxAttempts}`}
                      description={retryReasonLabel(live.retry.reason)}
                    />
                  )}
                  {live.lastText.trim() && (
                    <div className="subagent-live-output">
                      <Typography.Text type="secondary" className="ui-text-meta">
                        实时输出（节选）
                      </Typography.Text>
                      <Typography.Paragraph
                        style={{
                          margin: '4px 0 0',
                          fontSize: 12.5,
                          lineHeight: 1.55,
                          whiteSpace: 'pre-wrap',
                          wordBreak: 'break-word',
                        }}
                      >
                        {live.lastText}
                      </Typography.Paragraph>
                    </div>
                  )}
                </Flex>
              )}

              {result && (
                <Flex vertical gap={8}>
                  {result.error?.trim() && (
                    <Alert
                      type="error"
                      showIcon
                      title="子代理执行失败"
                      description={result.error}
                    />
                  )}
                  {result.summary?.trim() && (
                    <Collapse
                      size="small"
                      ghost
                      className="subagent-result-collapse"
                      defaultActiveKey={detail.messages.length === 0 ? ['summary'] : []}
                      items={[
                        {
                          key: 'summary',
                          label: '最终结果摘要',
                          children: <Markdown text={result.summary} />,
                        },
                      ]}
                    />
                  )}
                  {result.summaryTruncated && (
                    <Typography.Text type="secondary" className="ui-text-meta">
                      摘要已截断
                      {result.summaryFullPath ? ` · 完整输出：${result.summaryFullPath}` : ''}
                    </Typography.Text>
                  )}
                  {result.missedSteer?.trim() && (
                    <Alert
                      type="warning"
                      showIcon
                      title="有未送达的插话"
                      description={result.missedSteer}
                    />
                  )}
                  {result.exitReason !== 'completed' && !result.error?.trim() && (
                    <Typography.Text type="secondary" className="ui-text-meta">
                      退出原因：{subagentExitReasonLabel(result.exitReason)}
                    </Typography.Text>
                  )}
                </Flex>
              )}

              {error && (
                <Alert
                  type="warning"
                  showIcon
                  title="状态刷新失败"
                  description={error}
                  style={{ padding: '6px 10px' }}
                />
              )}
            </Flex>
          </Card>

          <Flex
            align="center"
            justify="space-between"
            gap={8}
            wrap
            className="subagent-transcript-head"
          >
            <Typography.Text strong>对话记录</Typography.Text>
            <Space size={6} wrap>
              {detail.hasMore && (
                <Button
                  size="small"
                  icon={<HistoryOutlined />}
                  loading={loadingOlder}
                  onClick={() => void onLoadOlder()}
                >
                  加载更早
                </Button>
              )}
              <Button size="small" onClick={onOpenList}>
                切换子代理
              </Button>
            </Space>
          </Flex>

          {detail.messages.length > 0 ? (
            <Flex vertical gap={12} className="subagent-message-list">
              {detail.messages.map((message) => {
                if (message.role === 'user') {
                  return (
                    <Card
                      key={message.id}
                      size="small"
                      className="subagent-message-card"
                      styles={{ body: { padding: 12 } }}
                    >
                      <Flex vertical gap={8}>
                        <Space size={6}>
                          <Avatar
                            shape="square"
                            size={20}
                            icon={<UserOutlined />}
                            style={{
                              background: token.colorFillTertiary,
                              color: token.colorTextSecondary,
                              borderRadius: token.borderRadiusSM,
                            }}
                          />
                          <Typography.Text type="secondary" className="ui-text-meta">
                            任务输入
                          </Typography.Text>
                        </Space>
                        <Typography.Paragraph
                          style={{
                            margin: 0,
                            whiteSpace: 'pre-wrap',
                            wordBreak: 'break-word',
                          }}
                        >
                          {message.text}
                        </Typography.Paragraph>
                        <AttachmentGrid attachments={message.attachments} compact />
                      </Flex>
                    </Card>
                  );
                }
                if (message.role === 'system') {
                  return <SystemNoticeCard key={message.id} text={message.text} tone={message.tone} />;
                }
                return (
                  <Card
                    key={message.id}
                    size="small"
                    className="subagent-message-card"
                    styles={{ body: { padding: 12 } }}
                  >
                    <Flex vertical gap={8}>
                      <Space size={6}>
                        <Avatar
                          shape="square"
                          size={20}
                          icon={<ApartmentOutlined />}
                          style={{
                            background: token.colorPrimaryBg,
                            color: token.colorPrimary,
                            borderRadius: token.borderRadiusSM,
                          }}
                        />
                        <Typography.Text type="secondary" className="ui-text-meta">
                          子代理
                        </Typography.Text>
                      </Space>
                      <AssistantTurn
                        message={message}
                        onClarifyAnswer={noopClarifyAnswer}
                        readOnly
                      />
                    </Flex>
                  </Card>
                );
              })}
            </Flex>
          ) : (
            <Card size="small" className="subagent-empty-card" styles={{ body: { padding: 16 } }}>
              <UiEmptyState
                compact
                icon={<ApartmentOutlined />}
                title={active ? '等待子代理产生消息…' : '暂无对话记录'}
                description={
                  active
                    ? '子代理尚未写入首条可见消息，上方实时状态会持续更新。'
                    : '子代理会话可能已被清理，仅保留运行状态与结果。'
                }
              />
            </Card>
          )}
        </Flex>
      </div>
    </MotionFlex>
  );
}
