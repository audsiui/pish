import {
  Button,
  Card,
  Dropdown,
  Flex,
  List,
  Space,
  Tag,
  Tooltip,
  Typography,
  theme,
} from 'antd';
import {
  CalendarOutlined,
  ClockCircleOutlined,
  CloseCircleOutlined,
  DeleteOutlined,
  InboxOutlined,
  MessageOutlined,
  MoreOutlined,
  PauseCircleOutlined,
  PlayCircleOutlined,
  ReloadOutlined,
  StopOutlined,
  SyncOutlined,
  ThunderboltOutlined,
  WarningOutlined,
} from '@ant-design/icons';
import { motion } from 'motion/react';
import { FADE_IN_TRANSITION } from './motionUi';
import { UiCardsSkeleton, UiEmptyState } from './UiPrimitives';
import { MotionActionLabel, PaneHeader, PaneState } from './CronPrimitives';
import {
  deliveryTargetLabel,
  formatTime,
  jobStateLabel,
  jobStatusColor,
} from './cronFormat';
import { TERMS } from './messages';
import type { CronJobInfo } from './types';

interface CronJobsPaneProps {
  jobs: CronJobInfo[];
  jobsLoading: boolean;
  jobsError: string | null;
  selectedJobId: string | null;
  actionBusy: string | null;
  onRefresh: () => void;
  onSelectJob: (id: string) => void;
  onRun: (job: CronJobInfo) => void;
  onCancel: (job: CronJobInfo) => void;
  onPause: (job: CronJobInfo) => void;
  onResume: (job: CronJobInfo) => void;
  onDelete: (job: CronJobInfo) => void;
  onOpenChat?: () => void;
}

export function CronJobsPane({
  jobs,
  jobsLoading,
  jobsError,
  selectedJobId,
  actionBusy,
  onRefresh,
  onSelectJob,
  onRun,
  onCancel,
  onPause,
  onResume,
  onDelete,
  onOpenChat,
}: CronJobsPaneProps) {
  const { token } = theme.useToken();
  return (
    <Card
      className="cron-pane cron-jobs-pane"
      style={{ height: '100%', minHeight: 0, display: 'flex', flexDirection: 'column', overflow: 'hidden' }}
      styles={{ body: { flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column', padding: 0 } }}
    >
      <PaneHeader
        icon={<ClockCircleOutlined />}
        title={TERMS.cron}
        action={
          <Tooltip title="刷新计划任务">
            <Button
              type="text"
              shape="circle"
              icon={<ReloadOutlined spin={jobsLoading} />}
              loading={jobsLoading}
              aria-label="刷新计划任务"
              onClick={onRefresh}
            />
          </Tooltip>
        }
      />
      {jobsLoading && jobs.length === 0 && !jobsError ? (
        <div className="cron-list-skeleton">
          <UiCardsSkeleton cards={3} rows={3} />
        </div>
      ) : jobsError && jobs.length === 0 ? (
        <PaneState>
          <UiEmptyState
            compact
            tone="danger"
            icon={<CloseCircleOutlined />}
            title="未能加载计划任务"
            description={jobsError}
            actions={
              <Button
                type="primary"
                icon={<ReloadOutlined />}
                loading={jobsLoading}
                onClick={onRefresh}
              >
                重试
              </Button>
            }
          />
        </PaneState>
      ) : jobs.length === 0 ? (
        <PaneState>
          <UiEmptyState
            compact
            icon={<ClockCircleOutlined />}
            title="还没有计划任务"
            description={
              <>
                让 pish 使用 <Typography.Text code>cronjob_manage</Typography.Text>{' '}
                创建任务，运行结果会自动进入通知收件箱。
              </>
            }
            extra={
              <Card size="small" styles={{ body: { padding: '10px 12px' } }}>
                <Flex vertical gap={4}>
                  <Typography.Text
                    type="secondary"
                    className="ui-text-meta"
                    style={{ textTransform: 'uppercase', letterSpacing: '0.04em' }}
                  >
                    试试对它说
                  </Typography.Text>
                  <Typography.Text code>创建每天 9 点总结待办的计划任务</Typography.Text>
                </Flex>
              </Card>
            }
            actions={
              <>
                {onOpenChat ? (
                  <Button type="primary" icon={<MessageOutlined />} onClick={onOpenChat}>
                    去会话中创建
                  </Button>
                ) : null}
                <Button icon={<ReloadOutlined />} loading={jobsLoading} onClick={onRefresh}>
                  刷新
                </Button>
              </>
            }
          />
        </PaneState>
      ) : (
        <motion.div
          style={{ display: 'flex', flexDirection: 'column', flex: 1, minHeight: 0 }}
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          transition={FADE_IN_TRANSITION}
        >
          <List
            className="cron-jobs-list cron-scroll"
            dataSource={jobs}
            split={false}
            style={{ flex: 1, minHeight: 0, overflowY: 'auto', padding: '0 12px 12px' }}
            renderItem={(job) => {
              const selected = selectedJobId === job.id;
              const selectJob = () => onSelectJob(job.id);
              return (
                <List.Item style={{ padding: '5px 0', border: 0 }}>
                  <Card
                    size="small"
                    hoverable
                    style={{
                      width: '100%',
                      borderColor: selected ? token.colorPrimary : undefined,
                    }}
                    styles={{ body: { padding: 12 } }}
                    onClick={selectJob}
                  >
                    <Flex vertical gap={8}>
                      <Flex align="center" justify="space-between" gap={8}>
                        <button
                          type="button"
                          className="card-title-action"
                          onClick={(event) => {
                            event.stopPropagation();
                            selectJob();
                          }}
                          aria-current={selected ? 'true' : undefined}
                          title={job.name}
                          style={{ flex: '1 1 auto', fontSize: 14 }}
                        >
                          {job.name}
                        </button>
                        {job.running ? (
                          <Tag
                            color="processing"
                            variant="filled"
                            icon={<SyncOutlined spin />}
                            style={{ margin: 0 }}
                          >
                            运行中
                          </Tag>
                        ) : (
                          <Tag
                            color={jobStatusColor(job.state)}
                            variant="filled"
                            style={{ margin: 0 }}
                          >
                            {jobStateLabel(job.state)}
                          </Tag>
                        )}
                      </Flex>
                      <Flex wrap="wrap" gap={12}>
                        <Space size={4}>
                          <ClockCircleOutlined style={{ color: token.colorTextTertiary }} />
                          <Typography.Text type="secondary" className="ui-text-meta">
                            {job.schedule}
                          </Typography.Text>
                        </Space>
                        <Space size={4}>
                          <CalendarOutlined style={{ color: token.colorTextTertiary }} />
                          <Typography.Text type="secondary" className="ui-text-meta">
                            下次 {job.nextRunAt ? formatTime(job.nextRunAt) : '—'}
                          </Typography.Text>
                        </Space>
                      </Flex>
                      <Flex>
                        <Tag variant="filled" icon={<InboxOutlined />} style={{ margin: 0 }}>
                          {deliveryTargetLabel(job.deliver)}
                        </Tag>
                      </Flex>
                      {job.promptPreview && (
                        <Typography.Paragraph
                          type="secondary"
                          ellipsis={{ rows: 2 }}
                          className="ui-text-meta"
                          style={{ margin: 0 }}
                        >
                          {job.promptPreview}
                        </Typography.Paragraph>
                      )}
                      {job.lastError && (
                        <Flex align="flex-start" gap={4}>
                          <WarningOutlined style={{ color: token.colorError, marginTop: 3 }} />
                          <Typography.Text
                          type="danger"
                          className="ui-text-meta"
                          style={{ whiteSpace: 'pre-wrap' }}
                        >
                            {job.lastError}
                          </Typography.Text>
                        </Flex>
                      )}
                      <Flex
                        align="center"
                        justify="flex-end"
                        gap={4}
                        className="cron-card-actions"
                        onClick={(event) => event.stopPropagation()}
                      >
                        {job.running ? (
                          <Button
                            size="small"
                            danger
                            type="text"
                            className="cron-run-btn"
                            icon={<StopOutlined />}
                            loading={actionBusy === `cancel:${job.id}`}
                            disabled={
                              actionBusy !== null && actionBusy !== `cancel:${job.id}`
                            }
                            onClick={() => onCancel(job)}
                          >
                            <MotionActionLabel
                              text={
                                actionBusy === `cancel:${job.id}`
                                  ? '正在取消'
                                  : '取消运行'
                              }
                            />
                          </Button>
                        ) : job.state !== 'completed' ? (
                          <Button
                            size="small"
                            type="text"
                            className="cron-run-btn"
                            icon={<ThunderboltOutlined />}
                            loading={actionBusy === `run:${job.id}`}
                            disabled={
                              actionBusy !== null && actionBusy !== `run:${job.id}`
                            }
                            onClick={() => onRun(job)}
                          >
                            <MotionActionLabel
                              text={
                                actionBusy === `run:${job.id}`
                                  ? '正在启动'
                                  : '立即运行'
                              }
                            />
                          </Button>
                        ) : null}
                        {job.state === 'scheduled' && (
                          <Tooltip title="暂停任务">
                            <Button
                              size="small"
                              type="text"
                              className="cron-icon-btn"
                              icon={<PauseCircleOutlined />}
                              aria-label="暂停任务"
                              loading={actionBusy === `pause:${job.id}`}
                              disabled={
                                actionBusy !== null && actionBusy !== `pause:${job.id}`
                              }
                              onClick={() => onPause(job)}
                            />
                          </Tooltip>
                        )}
                        {job.state !== 'scheduled' && job.state !== 'completed' && (
                          <Tooltip title="恢复任务">
                            <Button
                              size="small"
                              type="text"
                              className="cron-icon-btn"
                              icon={<PlayCircleOutlined />}
                              aria-label="恢复任务"
                              loading={actionBusy === `resume:${job.id}`}
                              disabled={
                                actionBusy !== null && actionBusy !== `resume:${job.id}`
                              }
                              onClick={() => onResume(job)}
                            />
                          </Tooltip>
                        )}
                        <Dropdown
                          trigger={['click']}
                          menu={{
                            items: [
                              {
                                key: 'delete',
                                label: '删除计划任务',
                                icon: <DeleteOutlined />,
                                danger: true,
                              },
                            ],
                            onClick: ({ key }) => {
                              if (key === 'delete') onDelete(job);
                            },
                          }}
                        >
                          <Button
                            size="small"
                            type="text"
                            className="cron-icon-btn"
                            icon={<MoreOutlined />}
                            aria-label="更多任务操作"
                            disabled={actionBusy !== null}
                          />
                        </Dropdown>
                      </Flex>
                    </Flex>
                  </Card>
                </List.Item>
              );
            }}
          />
        </motion.div>
      )}
    </Card>
  );
}
