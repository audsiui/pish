import type { RefObject } from 'react';
import {
  Alert,
  Avatar,
  Button,
  Card,
  Descriptions,
  Flex,
  List,
  Tag,
  Tooltip,
  Typography,
  theme,
} from 'antd';
import {
  ArrowLeftOutlined,
  CloseCircleOutlined,
  FileSearchOutlined,
  FileTextOutlined,
  HistoryOutlined,
  MessageOutlined,
  ReloadOutlined,
  SelectOutlined,
  StopOutlined,
  ThunderboltOutlined,
  UnorderedListOutlined,
} from '@ant-design/icons';
import { AttachmentGrid } from './AttachmentGrid';
import { useNow } from './hooks/useNow';
import { Markdown } from './Markdown';
import { FADE_IN_TRANSITION } from './motionUi';
import { MotionFlex } from './MotionFlex';
import { UiCardsSkeleton, UiEmptyState } from './UiPrimitives';
import { JobDetailCard, PaneHeader, PaneState, Transcript } from './CronPrimitives';
import {
  deliveryColor,
  deliveryLabel,
  formatTime,
  runDuration,
  runStatusColor,
  runStatusIcon,
  runStatusLabel,
  runSourceLabel,
} from './cronFormat';
import { formatRelativeTime } from './format';
import type { CronJobInfo, CronRunDetailResult, CronRunInfo } from './types';

interface CronRunPaneProps {
  jobs: CronJobInfo[];
  jobsError: string | null;
  selectedJob: CronJobInfo | null;
  selectedJobId: string | null;
  runDetail: CronRunDetailResult | null;
  runLoading: boolean;
  runUnavailable: string | null;
  runDetailError: { runId: string; message: string } | null;
  runHistoryLoading: boolean;
  loadOlderButtonRef: RefObject<HTMLButtonElement | null>;
  sessionViewOpen: boolean;
  onSessionViewOpenChange: (open: boolean) => void;
  visibleRuns: CronRunInfo[];
  runsLoading: boolean;
  runsRefreshing: boolean;
  runsError: { jobId: string; message: string } | null;
  actionBusy: string | null;
  paneLoading: boolean;
  onRetryRunDetail: (runId: string) => void;
  onLoadRunDetail: (runId: string) => void;
  onRefreshRuns: () => void;
  onLoadOlderRunMessages: () => void;
  onCancelJob: (job: CronJobInfo) => void;
  onRunJob: (job: CronJobInfo) => void;
  onCloseRunDetail: () => void;
  compactLayout?: boolean;
  /** Narrow-screen drill-down: return from job detail to the job list. */
  onBackToJobs?: () => void;
  onClearRunUnavailable: () => void;
  onClearRunDetailError: () => void;
}

export function CronRunPane({
  jobs,
  jobsError,
  selectedJob,
  selectedJobId,
  runDetail,
  runLoading,
  runUnavailable,
  runDetailError,
  runHistoryLoading,
  loadOlderButtonRef,
  sessionViewOpen,
  onSessionViewOpenChange,
  visibleRuns,
  runsLoading,
  runsRefreshing,
  runsError,
  actionBusy,
  paneLoading,
  onRetryRunDetail,
  onLoadRunDetail,
  onRefreshRuns,
  onLoadOlderRunMessages,
  onCancelJob,
  onRunJob,
  onCloseRunDetail,
  compactLayout = false,
  onBackToJobs,
  onClearRunUnavailable,
  onClearRunDetailError,
}: CronRunPaneProps) {
  const { token } = theme.useToken();
  const detailRun = runDetail?.run;
  const resultText = runDetail?.resultText ?? null;
  const detailRunning = Boolean(
    detailRun && !detailRun.finishedAt && (detailRun.status === 'running' || detailRun.status === 'claimed'),
  );
  const nowMs = useNow(detailRunning);
  return (
    <Card
      className="cron-pane cron-runs-pane"
      style={{ height: '100%', minHeight: 0, display: 'flex', flexDirection: 'column', overflow: 'hidden' }}
      styles={{ body: { flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column', padding: 0 } }}
    >
      {runDetail ? (
        sessionViewOpen ? (
          <MotionFlex
            vertical
            gap={12}
            className="cron-scroll"
            style={{ flex: 1, minHeight: 0, overflowY: 'auto', padding: 16 }}
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            transition={FADE_IN_TRANSITION}
          >
            <Flex align="center" justify="space-between" gap={10} wrap="wrap" className="pane-nav">
              <Flex align="center" gap={10} style={{ minWidth: 0 }}>
                <Tooltip title="返回运行详情">
                  <Button
                    className="header-back-btn"
                    type="text"
                    shape="circle"
                    icon={<ArrowLeftOutlined />}
                    aria-label="返回运行详情"
                    onClick={() => onSessionViewOpenChange(false)}
                  />
                </Tooltip>
                <span className="header-divider" aria-hidden="true" />
                <Typography.Text strong style={{ fontSize: 15 }}>
                  运行会话
                </Typography.Text>
              </Flex>
              <Tag
                color="warning"
                variant="filled"
                icon={<UnorderedListOutlined />}
                style={{ margin: 0 }}
              >
                只读查看 · 不可继续会话
              </Tag>
            </Flex>
            <Alert
              type="info"
              showIcon
              title={
                <Typography.Text strong>{runDetail.run.jobName} · 运行会话</Typography.Text>
              }
              description={
                <Flex vertical gap={4}>
                  <Typography.Text>
                    此页面仅用于查看本次计划任务生成的会话记录与文件，不能在 Cron
                    会话中继续发送消息。
                  </Typography.Text>
                  {runDetail.run.sessionId && (
                    <Typography.Text
                      code
                      style={{ alignSelf: 'flex-start', wordBreak: 'break-all' }}
                    >
                      会话 ID：{runDetail.run.sessionId}
                    </Typography.Text>
                  )}
                </Flex>
              }
            />
            {runDetail.messages.length === 0 ? (
              <PaneState>
                <UiEmptyState
                  compact
                  icon={<MessageOutlined />}
                  title="运行会话暂无消息"
                  description="本次运行没有产生可显示的会话记录。"
                />
              </PaneState>
            ) : (
              <>
                {runDetail.hasMore && (
                  <Button
                    ref={loadOlderButtonRef}
                    className="history-more-btn"
                    size="small"
                    shape="round"
                    icon={<HistoryOutlined />}
                    loading={runHistoryLoading}
                    onClick={onLoadOlderRunMessages}
                  >
                    加载更早消息
                  </Button>
                )}
                <Transcript messages={runDetail.messages} />
              </>
            )}
          </MotionFlex>
        ) : (
          <MotionFlex
            vertical
            gap={14}
            className="cron-scroll"
            style={{ flex: 1, minHeight: 0, overflowY: 'auto', padding: 16 }}
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            transition={FADE_IN_TRANSITION}
          >
            <Flex align="center" justify="space-between" gap={10} wrap="wrap" className="pane-nav">
              <Flex align="center" gap={10} style={{ minWidth: 0 }}>
                <Tooltip title="返回运行列表">
                  <Button
                    className="header-back-btn"
                    type="text"
                    shape="circle"
                    icon={<ArrowLeftOutlined />}
                    aria-label="返回运行列表"
                    onClick={onCloseRunDetail}
                  />
                </Tooltip>
                <span className="header-divider" aria-hidden="true" />
                <Flex vertical gap={0} style={{ minWidth: 0 }}>
                  <Typography.Text strong ellipsis style={{ fontSize: 14 }}>
                    运行详情
                  </Typography.Text>
                  <Typography.Text type="secondary" ellipsis className="ui-text-meta">
                    {runDetail.run.jobName}
                  </Typography.Text>
                </Flex>
              </Flex>
              {runDetail.run.sessionId && (
                <Button
                  type="primary"
                  icon={<MessageOutlined />}
                  onClick={() => onSessionViewOpenChange(true)}
                >
                  查看运行会话
                </Button>
              )}
            </Flex>
            <Card size="small" styles={{ body: { padding: 16 } }}>
              <Flex vertical gap={12}>
                <Flex align="center" justify="space-between" gap={8}>
                  <Flex align="center" gap={8} style={{ minWidth: 0 }}>
                    <Avatar
                      shape="square"
                      size={28}
                      icon={<UnorderedListOutlined />}
                      style={{
                        flex: 'none',
                        background: token.colorPrimaryBg,
                        color: token.colorPrimary,
                        borderRadius: token.borderRadius,
                      }}
                    />
                    <Typography.Text strong ellipsis style={{ fontSize: 15 }}>
                      {runDetail.run.jobName}
                    </Typography.Text>
                  </Flex>
                  <Tag
                    color={runStatusColor(runDetail.run.status)}
                    variant="filled"
                    icon={runStatusIcon(runDetail.run.status)}
                    style={{ margin: 0 }}
                  >
                    {runStatusLabel(runDetail.run.status)}
                  </Tag>
                </Flex>
                <Descriptions
                  size="small"
                  column={compactLayout ? 1 : 2}
                  colon={false}
                  items={[
                    {
                      key: 'id',
                      label: '运行 ID',
                      children: (
                        <Typography.Text code style={{ wordBreak: 'break-all' }}>
                          {runDetail.run.id}
                        </Typography.Text>
                      ),
                    },
                    {
                      key: 'source',
                      label: '来源',
                      children: runSourceLabel(runDetail.run.source),
                    },
                    {
                      key: 'start',
                      label: '开始',
                      children: formatTime(runDetail.run.startedAt ?? runDetail.run.claimedAt),
                    },
                    {
                      key: 'end',
                      label: '结束',
                      children: formatTime(runDetail.run.finishedAt),
                    },
                    {
                      key: 'duration',
                      label: '耗时',
                      children: runDuration(runDetail.run, nowMs) || '—',
                    },
                    {
                      key: 'delivery',
                      label: '交付',
                      children: (
                        <Tag
                          color={deliveryColor(runDetail.run.deliveryOutcome)}
                          variant="filled"
                          style={{ margin: 0 }}
                        >
                          {deliveryLabel(runDetail.run.deliveryOutcome)}
                        </Tag>
                      ),
                    },
                  ]}
                />
                {runDetail.run.error && runDetail.run.status !== 'cancelled' && (
                  <Alert
                    type="error"
                    showIcon
                    title="运行错误"
                    description={runDetail.run.error}
                  />
                )}
                {runDetail.run.detail && (
                  <Alert type="info" showIcon title="运行详情" description={runDetail.run.detail} />
                )}
                {runDetail.run.attachments && runDetail.run.attachments.length > 0 && (
                  <Flex vertical gap={8}>
                    <Typography.Text
                      type="secondary"
                      className="ui-text-meta"
                      style={{
                        fontWeight: 600,
                        letterSpacing: '0.04em',
                        textTransform: 'uppercase',
                      }}
                    >
                      产出文件
                    </Typography.Text>
                    <AttachmentGrid attachments={runDetail.run.attachments} />
                  </Flex>
                )}
              </Flex>
            </Card>
            {resultText && (
              <Card
                size="small"
                className="cron-run-result"
                styles={{ body: { padding: 16 } }}
              >
                <Flex vertical gap={8}>
                  <Flex align="center" gap={6}>
                    <FileTextOutlined style={{ color: token.colorPrimary }} />
                    <Typography.Text strong style={{ fontSize: 14 }}>
                      返回内容
                    </Typography.Text>
                  </Flex>
                  <Markdown text={resultText} />
                </Flex>
              </Card>
            )}
            {!runDetail.run.sessionId ? (
              <UiEmptyState
                compact
                icon={<FileSearchOutlined />}
                title={runDetail.run.sessionCleared ? '运行会话已被清理' : '本次运行未创建会话'}
                description={
                  runDetail.run.sessionCleared
                    ? resultText
                      ? '完整会话历史不可再查看，本次运行的返回内容已保留在上方。'
                      : '仅保留本次运行的结果元数据，历史对话不可再查看。'
                    : resultText
                      ? '本次运行没有创建会话记录，返回内容已保留在上方。'
                      : '本次运行没有创建会话记录，也没有返回内容。'
                }
              />
            ) : runDetail.messages.length === 0 ? (
              <UiEmptyState
                compact
                icon={<MessageOutlined />}
                title="运行会话暂无消息"
                description="本次运行没有产生可显示的会话记录。"
              />
            ) : (
              <>
                {runDetail.hasMore && (
                  <Button
                    ref={loadOlderButtonRef}
                    className="history-more-btn"
                    size="small"
                    shape="round"
                    icon={<HistoryOutlined />}
                    loading={runHistoryLoading}
                    onClick={onLoadOlderRunMessages}
                  >
                    加载更早消息
                  </Button>
                )}
                <Transcript messages={runDetail.messages} />
              </>
            )}
          </MotionFlex>
        )
      ) : (
        <>
          <PaneHeader
            icon={<UnorderedListOutlined />}
            leading={
              onBackToJobs ? (
                <Button
                  className="header-back-btn"
                  type="text"
                  shape="circle"
                  icon={<ArrowLeftOutlined />}
                  aria-label="返回计划任务列表"
                  onClick={onBackToJobs}
                />
              ) : undefined
            }
            title={selectedJob?.name ?? '运行记录'}
            subtitle={selectedJob ? undefined : '选择左侧任务查看运行记录'}
            action={
              <Flex align="center" gap={6} style={{ flex: 'none' }}>
                {selectedJob?.running && (
                  <Button
                    size="small"
                    danger
                    icon={<StopOutlined />}
                    loading={actionBusy === `cancel:${selectedJob.id}`}
                    disabled={actionBusy !== null && actionBusy !== `cancel:${selectedJob.id}`}
                    onClick={() => onCancelJob(selectedJob)}
                  >
                    {actionBusy === `cancel:${selectedJob.id}` ? '正在取消' : '取消运行'}
                  </Button>
                )}
                {selectedJob?.running === false && selectedJob.state !== 'completed' && (
                  <Button
                    size="small"
                    type="primary"
                    ghost
                    icon={<ThunderboltOutlined />}
                    loading={actionBusy === `run:${selectedJob.id}`}
                    disabled={actionBusy !== null && actionBusy !== `run:${selectedJob.id}`}
                    onClick={() => onRunJob(selectedJob)}
                  >
                    {actionBusy === `run:${selectedJob.id}` ? '正在启动' : '立即运行'}
                  </Button>
                )}
                <Tooltip title="刷新运行记录">
                  <Button
                    size="small"
                    type="text"
                    shape="circle"
                    icon={<ReloadOutlined spin={runsLoading} />}
                    loading={runsLoading}
                    disabled={!selectedJobId}
                    aria-label="刷新运行记录"
                    onClick={onRefreshRuns}
                  />
                </Tooltip>
              </Flex>
            }
          />
          {paneLoading ? (
            <div className="cron-pane-skeleton">
              <UiCardsSkeleton cards={2} rows={4} />
            </div>
          ) : runUnavailable ? (
            <PaneState>
              <UiEmptyState
                tone="warning"
                icon={<FileSearchOutlined />}
                title="运行记录不可用"
                description={runUnavailable}
                actions={
                  <Button
                    type="primary"
                    icon={<ArrowLeftOutlined />}
                    aria-label="返回运行列表"
                    onClick={onClearRunUnavailable}
                  >
                    返回运行列表
                  </Button>
                }
              />
            </PaneState>
          ) : runDetailError ? (
            <PaneState>
              <UiEmptyState
                tone="danger"
                icon={<CloseCircleOutlined />}
                title="未能加载运行详情"
                description={runDetailError.message}
                actions={
                  <>
                    <Button
                      type="primary"
                      icon={<ReloadOutlined />}
                      loading={runLoading}
                      onClick={() => onRetryRunDetail(runDetailError.runId)}
                    >
                      重试
                    </Button>
                    <Button aria-label="返回运行列表" onClick={onClearRunDetailError}>
                      返回运行列表
                    </Button>
                  </>
                }
              />
            </PaneState>
          ) : !selectedJobId ? (
            <PaneState>
              <UiEmptyState
                icon={<SelectOutlined />}
                title={
                  jobsError
                    ? '运行记录待恢复'
                    : jobs.length === 0
                      ? '暂无运行记录'
                      : '选择一个计划任务'
                }
                description={
                  jobsError
                    ? '计划任务列表加载失败，请先在左侧重试。'
                    : jobs.length === 0
                      ? '创建计划任务并运行后，这里会显示运行历史与只读会话。'
                      : '从左侧选择任务，查看任务请求、运行状态、只读会话与产出文件。'
                }
              />
            </PaneState>
          ) : (
            <MotionFlex
              vertical
              gap={12}
              className="cron-scroll"
              style={{ flex: 1, minHeight: 0, overflowY: 'auto', padding: '0 16px 16px' }}
              initial={{ opacity: 0 }}
              animate={{ opacity: 1 }}
              transition={FADE_IN_TRANSITION}
            >
              {selectedJob && <JobDetailCard job={selectedJob} compactLayout={compactLayout} />}
              <Flex align="center" justify="space-between" gap={8}>
                <Typography.Text strong>运行记录</Typography.Text>
                {visibleRuns.length > 0 && (
                  <Typography.Text type="secondary" className="ui-text-meta">
                    {visibleRuns.length} 条
                  </Typography.Text>
                )}
              </Flex>
              {runsLoading && visibleRuns.length === 0 ? (
                <UiCardsSkeleton cards={1} rows={2} />
              ) : runsError?.jobId === selectedJobId && visibleRuns.length === 0 ? (
                <UiEmptyState
                  compact
                  tone="danger"
                  icon={<CloseCircleOutlined />}
                  title="未能加载运行记录"
                  description={runsError.message}
                  actions={
                    <Button
                      icon={<ReloadOutlined />}
                      loading={runsRefreshing}
                      onClick={onRefreshRuns}
                    >
                      重试
                    </Button>
                  }
                />
              ) : visibleRuns.length === 0 ? (
                <UiEmptyState
                  compact
                  icon={<UnorderedListOutlined />}
                  title="还没有运行记录"
                  description="任务触发后，这里会显示每次运行的状态、耗时与交付结果。"
                  actions={
                    <Button
                      icon={<ReloadOutlined />}
                      loading={runsLoading}
                      onClick={onRefreshRuns}
                    >
                      刷新运行记录
                    </Button>
                  }
                />
              ) : (
                <List
                  dataSource={visibleRuns}
                  rowKey={(run) => run.id}
                  split={false}
                  style={{ width: '100%' }}
                  renderItem={(run) => (
                    <List.Item style={{ padding: '5px 0', border: 0 }}>
                      <div style={{ width: '100%' }}>
                        <Card
                          size="small"
                          hoverable
                          role="button"
                          tabIndex={0}
                          aria-label={`查看运行详情：${runStatusLabel(run.status)}，${formatTime(run.startedAt ?? run.claimedAt)}`}
                          style={{ width: '100%' }}
                          styles={{ body: { padding: 12 } }}
                          onClick={() => onLoadRunDetail(run.id)}
                          onKeyDown={(event) => {
                            if (event.key === 'Enter' || event.key === ' ') {
                              event.preventDefault();
                              onLoadRunDetail(run.id);
                            }
                          }}
                        >
                          <Flex vertical gap={6}>
                            <Flex align="center" justify="space-between" gap={8}>
                              <Tag
                                color={runStatusColor(run.status)}
                                variant="filled"
                                icon={runStatusIcon(run.status)}
                                style={{ margin: 0 }}
                              >
                                {runStatusLabel(run.status)}
                              </Tag>
                              <Typography.Text type="secondary" className="ui-text-meta">
                                {formatRelativeTime(run.claimedAt)}
                              </Typography.Text>
                            </Flex>
                            <Typography.Text type="secondary" className="ui-text-meta">
                              {runSourceLabel(run.source)} ·{' '}
                              {formatTime(run.startedAt ?? run.claimedAt)}
                              {runDuration(run) ? ` · ${runDuration(run)}` : ''}
                            </Typography.Text>
                            {run.resultPreview && (
                              <Typography.Paragraph
                                ellipsis={{ rows: 2 }}
                                className="cron-run-result-preview"
                                style={{
                                  margin: 0,
                                  paddingInlineStart: 8,
                                  borderInlineStart: `2px solid ${token.colorBorderSecondary}`,
                                }}
                              >
                                {run.resultPreview}
                              </Typography.Paragraph>
                            )}
                            <Typography.Paragraph
                              type="secondary"
                              ellipsis={{ rows: 2 }}
                              className="ui-text-meta"
                              style={{ margin: 0 }}
                            >
                              交付：{deliveryLabel(run.deliveryOutcome)}
                              {run.error && run.status !== 'cancelled'
                                ? ` · ${run.error}`
                                : ''}
                            </Typography.Paragraph>
                          </Flex>
                        </Card>
                      </div>
                    </List.Item>
                  )}
                />
              )}
            </MotionFlex>
          )}
        </>
      )}
    </Card>
  );
}
