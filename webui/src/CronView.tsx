import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import {
  Alert,
  App as AntdApp,
  Avatar,
  Button,
  Card,
  Descriptions,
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
  ArrowLeftOutlined,
  CalendarOutlined,
  CheckCircleOutlined,
  ClockCircleOutlined,
  CloseCircleOutlined,
  DeleteOutlined,
  FileSearchOutlined,
  HistoryOutlined,
  InboxOutlined,
  LockOutlined,
  MessageOutlined,
  MoreOutlined,
  PauseCircleOutlined,
  PlayCircleOutlined,
  ReloadOutlined,
  SelectOutlined,
  StopOutlined,
  SyncOutlined,
  ThunderboltOutlined,
  UnorderedListOutlined,
  UserOutlined,
  WarningOutlined,
} from '@ant-design/icons';
import { AnimatePresence, motion } from 'motion/react';
import { AttachmentGrid } from './AttachmentGrid';
import { AssistantTurn } from './AssistantTurn';
import { Markdown } from './Markdown';
import { EASE_OUT, FADE_IN_TRANSITION, MotionFlex } from './motionUi';
import { UiCardsSkeleton, UiEmptyState } from './UiState';
import { formatRelativeTime } from './format';
import type {
  ChatMessage,
  CronJobInfo,
  CronRunDetailResult,
  CronRunInfo,
} from './types';

export interface CronBackend {
  listCron(): Promise<CronJobInfo[]>;
  listCronRuns(jobId?: string, limit?: number): Promise<CronRunInfo[]>;
  getCronRun(
    id: string,
    beforeSeq?: number | null,
    limit?: number,
  ): Promise<CronRunDetailResult>;
  cronPause(id: string): Promise<void>;
  cronResume(id: string): Promise<void>;
  cronRemove(id: string): Promise<void>;
  cronRun(id: string): Promise<void>;
  cronCancel(id: string): Promise<void>;
}

interface CronViewProps {
  backend: CronBackend;
  openRunId?: string | null;
  onOpenRunConsumed?: () => void;
  onJobRemoved?: () => void;
  onRunUnavailable?: () => void;
  onOpenChat?: () => void;
  onError: (message: string) => void;
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function isNotFoundError(error: unknown): boolean {
  return typeof error === 'object' && error !== null && 'code' in error && error.code === 'not_found';
}

function jobStatusColor(state: string): string {
  switch (state) {
    case 'scheduled':
      return 'processing';
    case 'paused':
      return 'warning';
    case 'completed':
      return 'success';
    case 'error':
      return 'error';
    default:
      return 'default';
  }
}

function runStatusColor(status: string): string {
  switch (status) {
    case 'completed':
      return 'success';
    case 'running':
    case 'claimed':
      return 'processing';
    case 'failed':
    case 'interrupted':
    case 'unknown':
      return 'error';
    case 'cancelled':
    case 'missed':
      return 'warning';
    default:
      return 'default';
  }
}

function deliveryColor(outcome?: string | null): string {
  switch (outcome) {
    case 'delivered':
      return 'success';
    case 'failed':
      return 'error';
    case 'skipped':
      return 'warning';
    default:
      return 'default';
  }
}

function runStatusIcon(status: string) {
  switch (status) {
    case 'completed':
      return <CheckCircleOutlined />;
    case 'running':
    case 'claimed':
      return <ClockCircleOutlined />;
    case 'failed':
    case 'interrupted':
    case 'unknown':
      return <CloseCircleOutlined />;
    case 'cancelled':
    case 'missed':
      return <PauseCircleOutlined />;
    default:
      return <ClockCircleOutlined />;
  }
}

function jobStateLabel(state: string): string {
  switch (state) {
    case 'scheduled':
      return '等待运行';
    case 'paused':
      return '已暂停';
    case 'completed':
      return '已完成';
    case 'error':
      return '异常';
    default:
      return state;
  }
}

function runStatusLabel(status: string): string {
  switch (status) {
    case 'claimed':
      return '已认领';
    case 'running':
      return '运行中';
    case 'completed':
      return '成功';
    case 'failed':
      return '失败';
    case 'interrupted':
      return '已中断';
    case 'cancelled':
      return '已取消';
    case 'missed':
      return '已错过';
    case 'unknown':
      return '未知';
    default:
      return status;
  }
}

function deliveryLabel(outcome?: string | null): string {
  if (!outcome) return '—';
  switch (outcome) {
    case 'delivered':
      return '已投递';
    case 'skipped':
      return '已跳过';
    case 'failed':
      return '投递失败';
    case 'cancelled':
      return '已取消';
    case 'local':
      return '本地';
    default:
      return outcome;
  }
}

function deliveryTargetLabel(deliver: string): string {
  switch (deliver) {
    case 'webui':
      return 'WebUI 收件箱';
    case 'telegram':
      return 'Telegram';
    case 'local':
      return '本地';
    default:
      return deliver || '—';
  }
}

function runSourceLabel(source: string): string {
  switch (source) {
    case 'tick':
      return '定时触发';
    case 'webui':
      return '手动运行';
    case 'tool':
      return '工具触发';
    case 'manual':
      return '手动运行';
    default:
      return source || '—';
  }
}

function MotionActionLabel({ text }: { text: string }) {
  return (
    <AnimatePresence mode="wait" initial={false}>
      <motion.span
        key={text}
        initial={{ opacity: 0, y: 2 }}
        animate={{ opacity: 1, y: 0 }}
        exit={{ opacity: 0, y: -2 }}
        transition={{ duration: 0.12, ease: EASE_OUT }}
        style={{ display: 'inline-block' }}
      >
        {text}
      </motion.span>
    </AnimatePresence>
  );
}

function JobDetailCard({ job }: { job: CronJobInfo }) {
  const items = [
    { key: 'schedule', label: '调度', children: job.schedule || '—' },
    {
      key: 'next',
      label: '下次运行',
      children: job.nextRunAt ? formatTime(job.nextRunAt) : '—',
    },
    { key: 'deliver', label: '投递目标', children: deliveryTargetLabel(job.deliver) },
    ...(job.skills && job.skills.length > 0
      ? [{ key: 'skills', label: '技能', children: job.skills.join(' / ') }]
      : []),
    ...(job.noAgent
      ? [{ key: 'mode', label: '执行方式', children: '脚本任务' }]
      : []),
  ];
  return (
    <Card
      size="small"
      className="cron-job-detail"
      title={
        <Space size={8} wrap>
          <Typography.Text strong>任务请求</Typography.Text>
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
            <Tag color={jobStatusColor(job.state)} variant="filled" style={{ margin: 0 }}>
              {jobStateLabel(job.state)}
            </Tag>
          )}
        </Space>
      }
      styles={{ body: { padding: 16 } }}
    >
      <Flex vertical gap={12}>
        <Descriptions size="small" column={{ xs: 1, sm: 2 }} colon={false} items={items} />
        <Flex vertical gap={6}>
          <Typography.Text type="secondary" style={{ fontSize: 12, fontWeight: 600 }}>
            完整请求
          </Typography.Text>
          {job.prompt ? (
            <Typography.Paragraph
              style={{
                margin: 0,
                whiteSpace: 'pre-wrap',
                overflowWrap: 'anywhere',
              }}
            >
              {job.prompt}
            </Typography.Paragraph>
          ) : !job.script && !job.noAgent ? (
            <Typography.Text type="secondary">（无提示词）</Typography.Text>
          ) : null}
          {job.script && (
            <Flex vertical gap={6}>
              <Typography.Text type="secondary" style={{ fontSize: 12, fontWeight: 600 }}>
                脚本
              </Typography.Text>
              <pre className="cron-job-script">{job.script}</pre>
            </Flex>
          )}
        </Flex>
      </Flex>
    </Card>
  );
}

function formatTime(iso?: string | null): string {
  if (!iso) return '—';
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  return date.toLocaleString('zh-CN', { hour12: false });
}

function runDuration(run: CronRunInfo): string {
  const start = run.startedAt ?? run.claimedAt;
  const end = run.finishedAt;
  if (!start || !end) return '';
  const ms = new Date(end).getTime() - new Date(start).getTime();
  if (!Number.isFinite(ms) || ms < 0) return '';
  if (ms < 1000) return `${ms} ms`;
  return `${(ms / 1000).toFixed(1)} 秒`;
}

async function noopClarifyAnswer(): Promise<void> {
  // Cron transcripts are read-only; any historical clarify card is settled.
}

function PaneHeader({
  icon,
  title,
  subtitle,
  action,
}: {
  icon: ReactNode;
  title: string;
  subtitle?: string;
  action?: ReactNode;
}) {
  const { token } = theme.useToken();
  return (
    <Flex
      align="center"
      justify="space-between"
      gap={12}
      style={{ padding: '14px 16px 10px', flex: 'none' }}
    >
      <Flex align="center" gap={10} style={{ minWidth: 0 }}>
        <Avatar
          shape="square"
          size={36}
          icon={icon}
          style={{
            flex: 'none',
            background: token.colorPrimaryBg,
            color: token.colorPrimary,
            borderRadius: token.borderRadiusLG,
            fontSize: 17,
          }}
        />
        <Flex vertical gap={2} style={{ minWidth: 0 }}>
          <Typography.Text strong ellipsis style={{ fontSize: 15 }}>
            {title}
          </Typography.Text>
          {subtitle && (
            <Typography.Text type="secondary" ellipsis style={{ fontSize: 12 }}>
              {subtitle}
            </Typography.Text>
          )}
        </Flex>
      </Flex>
      {action}
    </Flex>
  );
}

function PaneState({ children }: { children: ReactNode }) {
  return (
    <Flex
      flex={1}
      align="center"
      justify="center"
      style={{ minHeight: 0, overflowY: 'auto', padding: '8px 16px 16px' }}
    >
      {children}
    </Flex>
  );
}

function Transcript({ messages }: { messages: ChatMessage[] }) {
  const { token } = theme.useToken();
  return (
    <Flex vertical gap={12} className="cron-transcript">
      {messages.map((message) => {
        if (message.role === 'user') {
          return (
            <Card key={message.id} size="small" styles={{ body: { padding: 12 } }}>
              <Flex vertical gap={8}>
                <Space size={6}>
                  <Avatar
                    shape="square"
                    size={20}
                    icon={<UserOutlined />}
                    style={{ background: token.colorFillTertiary, color: token.colorTextSecondary }}
                  />
                  <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                    用户
                  </Typography.Text>
                </Space>
                <Typography.Paragraph style={{ margin: 0, whiteSpace: 'pre-wrap' }}>
                  {message.text}
                </Typography.Paragraph>
                <AttachmentGrid attachments={message.attachments} compact />
              </Flex>
            </Card>
          );
        }
        if (message.role === 'system') {
          return (
            <Card key={message.id} size="small" styles={{ body: { padding: 12 } }}>
              <Flex vertical gap={8}>
                <Space size={6}>
                  <Avatar
                    shape="square"
                    size={20}
                    icon={<UnorderedListOutlined />}
                    style={{ background: token.colorFillTertiary, color: token.colorTextSecondary }}
                  />
                  <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                    系统
                  </Typography.Text>
                </Space>
                <Markdown text={message.text} />
              </Flex>
            </Card>
          );
        }
        return (
          <Card key={message.id} size="small" styles={{ body: { padding: 12 } }}>
            <Flex vertical gap={8}>
              <Space size={6}>
                <Avatar
                  shape="square"
                  size={20}
                  icon={<MessageOutlined />}
                  style={{ background: token.colorPrimaryBg, color: token.colorPrimary }}
                />
                <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                  助手
                </Typography.Text>
              </Space>
              <AssistantTurn message={message} onClarifyAnswer={noopClarifyAnswer} />
            </Flex>
          </Card>
        );
      })}
    </Flex>
  );
}

export function CronView({
  backend,
  openRunId,
  onOpenRunConsumed,
  onJobRemoved,
  onRunUnavailable,
  onOpenChat,
  onError,
}: CronViewProps) {
  const { token } = theme.useToken();
  const { modal, message } = AntdApp.useApp();
  const [jobs, setJobs] = useState<CronJobInfo[]>([]);
  const [jobsLoading, setJobsLoading] = useState(true);
  const [jobsError, setJobsError] = useState<string | null>(null);
  const [selectedJobId, setSelectedJobId] = useState<string | null>(null);
  const [runs, setRuns] = useState<CronRunInfo[]>([]);
  const [runsJobId, setRunsJobId] = useState<string | null>(null);
  const [runsRefreshing, setRunsRefreshing] = useState(false);
  const [runsError, setRunsError] = useState<{ jobId: string; message: string } | null>(null);
  const [runDetail, setRunDetail] = useState<CronRunDetailResult | null>(null);
  const [runLoading, setRunLoading] = useState(false);
  const [runUnavailable, setRunUnavailable] = useState<string | null>(null);
  const [runDetailError, setRunDetailError] = useState<string | null>(null);
  const [runDetailTargetId, setRunDetailTargetId] = useState<string | null>(null);
  const [runHistoryLoading, setRunHistoryLoading] = useState(false);
  const loadOlderButtonRef = useRef<HTMLButtonElement | null>(null);
  const pendingOlderScrollRef = useRef(false);
  const [sessionViewOpen, setSessionViewOpen] = useState(false);
  const [actionBusy, setActionBusy] = useState<string | null>(null);
  const runRequestRef = useRef(0);
  const runsRequestRef = useRef(0);
  const onErrorRef = useRef(onError);
  const consumedRef = useRef(onOpenRunConsumed);
  const unavailableRef = useRef(onRunUnavailable);
  const selectedJobRef = useRef<string | null>(null);
  useEffect(() => {
    selectedJobRef.current = selectedJobId;
  }, [selectedJobId]);

  useEffect(() => {
    onErrorRef.current = onError;
    consumedRef.current = onOpenRunConsumed;
    unavailableRef.current = onRunUnavailable;
  }, [onError, onOpenRunConsumed, onRunUnavailable]);

  const fetchJobs = async () => {
    const hadJobs = jobs.length > 0;
    setJobsError(null);
    try {
      const loaded = await backend.listCron();
      setJobs(loaded);
      setJobsError(null);
      setSelectedJobId((current) => {
        if (current && loaded.some((job) => job.id === current)) return current;
        return loaded[0]?.id ?? null;
      });
    } catch (error) {
      const detail = errorText(error);
      setJobsError(detail);
      if (hadJobs) onErrorRef.current(detail);
    } finally {
      setJobsLoading(false);
    }
  };

  const refreshJobs = async () => {
    setJobsLoading(true);
    await fetchJobs();
  };

  useEffect(() => {
    void (async () => {
      await fetchJobs();
    })();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [backend]);

  useEffect(() => {
    if (!selectedJobId) return;
    let disposed = false;
    const requestId = ++runsRequestRef.current;
    void backend
      .listCronRuns(selectedJobId, 50)
      .then((loaded) => {
        if (!disposed && requestId === runsRequestRef.current) {
          setRuns(loaded);
          setRunsJobId(selectedJobId);
          setRunsError(null);
        }
      })
      .catch((error: unknown) => {
        if (!disposed && requestId === runsRequestRef.current) {
          setRuns([]);
          setRunsJobId(selectedJobId);
          setRunsError({ jobId: selectedJobId, message: errorText(error) });
        }
      });
    return () => {
      disposed = true;
    };
  }, [backend, selectedJobId]);

  useEffect(() => {
    if (!openRunId) return;
    let disposed = false;
    const requestId = ++runRequestRef.current;
    void backend
      .getCronRun(openRunId)
      .then((detail) => {
        if (disposed || requestId !== runRequestRef.current) return;
        setSessionViewOpen(false);
        setRunUnavailable(null);
        setRunDetailError(null);
        setRunDetailTargetId(null);
        setRunDetail(detail);
        setSelectedJobId(detail.run.jobId);
      })
      .catch((error: unknown) => {
        if (disposed || requestId !== runRequestRef.current) return;
        setRunUnavailable(null);
        if (isNotFoundError(error)) {
          setRunDetail(null);
          setRunDetailTargetId(null);
          setRunDetailError(null);
          setRunUnavailable('该计划任务或运行记录已删除，无法查看本次运行。');
          unavailableRef.current?.();
        } else {
          setRunDetail(null);
          setRunDetailTargetId(openRunId);
          setRunDetailError(errorText(error));
        }
      })
      .finally(() => {
        if (!disposed && requestId === runRequestRef.current) {
          setRunLoading(false);
          consumedRef.current?.();
        }
      });
    return () => {
      disposed = true;
    };
  }, [backend, openRunId]);

  const loadRunDetail = async (id: string) => {
    const requestId = ++runRequestRef.current;
    setRunLoading(true);
    try {
      setSessionViewOpen(false);
      setRunUnavailable(null);
      setRunDetailError(null);
      setRunDetailTargetId(id);
      const detail = await backend.getCronRun(id);
      if (requestId !== runRequestRef.current) return;
      setRunDetail(detail);
      setRunDetailTargetId(null);
    } catch (error) {
      if (requestId !== runRequestRef.current) return;
      if (isNotFoundError(error)) {
        setRunDetail(null);
        setRunUnavailable('该计划任务或运行记录已删除，无法查看本次运行。');
        unavailableRef.current?.();
      } else {
        setRunDetail(null);
        setRunDetailError(errorText(error));
      }
    } finally {
      if (requestId === runRequestRef.current) setRunLoading(false);
    }
  };

  const loadOlderRunMessages = async () => {
    if (
      !runDetail ||
      !runDetail.hasMore ||
      runDetail.nextBeforeSeq == null ||
      runHistoryLoading
    ) {
      return;
    }
    const runId = runDetail.run.id;
    const beforeSeq = runDetail.nextBeforeSeq;
    setRunHistoryLoading(true);
    try {
      const page = await backend.getCronRun(runId, beforeSeq, 50);
      setRunDetail((prev) => {
        if (!prev || prev.run.id !== runId) return prev;
        const existing = new Set(prev.messages.map((item) => item.id));
        const older = page.messages.filter((item) => !existing.has(item.id));
        return {
          ...prev,
          messages: [...older, ...prev.messages],
          hasMore: page.hasMore,
          nextBeforeSeq: page.nextBeforeSeq,
        };
      });
      if (page.messages.length > 0) pendingOlderScrollRef.current = true;
    } catch (error) {
      onErrorRef.current(errorText(error));
    } finally {
      setRunHistoryLoading(false);
    }
  };

  useLayoutEffect(() => {
    if (!pendingOlderScrollRef.current) return;
    pendingOlderScrollRef.current = false;
    const button = loadOlderButtonRef.current;
    const container = button?.closest<HTMLElement>('.cron-scroll');
    if (!button || !container) return;
    const delta =
      button.getBoundingClientRect().top - container.getBoundingClientRect().top;
    container.scrollTop = Math.max(0, container.scrollTop + delta - 12);
  }, [runDetail?.messages.length]);

  const refreshRuns = async () => {
    if (!selectedJobId) return;
    const requestId = ++runsRequestRef.current;
    const jobId = selectedJobId;
    const hadRuns = runsJobId === selectedJobId && runs.length > 0;
    setRunsError(null);
    setRunsRefreshing(true);
    try {
      const loaded = await backend.listCronRuns(jobId, 50);
      if (requestId === runsRequestRef.current) {
        setRuns(loaded);
        setRunsJobId(jobId);
        setRunsError(null);
      }
    } catch (error) {
      if (requestId === runsRequestRef.current) {
        const detail = errorText(error);
        setRunsError({ jobId, message: detail });
        if (hadRuns) onErrorRef.current(detail);
      }
    } finally {
      setRunsRefreshing(false);
    }
  };

  const refreshJobsQuietly = async (): Promise<CronJobInfo[] | null> => {
    try {
      const loaded = await backend.listCron();
      setJobs(loaded);
      setJobsError(null);
      return loaded;
    } catch {
      return null;
    }
  };

  const refreshRunsQuietly = async (jobId: string) => {
    const requestId = ++runsRequestRef.current;
    try {
      const loaded = await backend.listCronRuns(jobId, 50);
      if (requestId === runsRequestRef.current && selectedJobRef.current === jobId) {
        setRuns(loaded);
        setRunsJobId(jobId);
        setRunsError(null);
      }
    } catch {
      // Quiet polling keeps the last good list visible.
    }
  };

  const waitForJobState = async (
    jobId: string,
    predicate: (job: CronJobInfo | undefined) => boolean,
    tries = 12,
  ): Promise<boolean> => {
    for (let attempt = 0; attempt < tries; attempt += 1) {
      await new Promise<void>((resolve) => {
        window.setTimeout(resolve, attempt === 0 ? 120 : 250);
      });
      const loaded = await refreshJobsQuietly();
      if (loaded && predicate(loaded.find((job) => job.id === jobId))) {
        await refreshRunsQuietly(jobId);
        return true;
      }
    }
    await refreshRunsQuietly(jobId);
    return false;
  };

  const handleAction = async (
    action: 'pause' | 'resume' | 'remove' | 'run' | 'cancel',
    job: CronJobInfo,
  ) => {
    setActionBusy(`${action}:${job.id}`);
    try {
      if (action === 'pause') await backend.cronPause(job.id);
      else if (action === 'resume') await backend.cronResume(job.id);
      else if (action === 'remove') await backend.cronRemove(job.id);
      else if (action === 'run') {
        const previousLastRunAt = job.lastRunAt ?? null;
        await backend.cronRun(job.id);
        message.success('已触发运行');
        await waitForJobState(
          job.id,
          (current) =>
            Boolean(current?.running) ||
            (current?.lastRunAt ?? null) !== previousLastRunAt,
        );
      } else {
        await backend.cronCancel(job.id);
        message.success('已取消本次运行');
        await waitForJobState(job.id, (current) => !current?.running, 8);
      }
      if (action === 'remove' && selectedJobId === job.id) {
        runRequestRef.current += 1;
        setSessionViewOpen(false);
        setRunDetail(null);
        setRunUnavailable(null);
        setRunDetailError(null);
        setRunDetailTargetId(null);
        setRunsError(null);
        setRuns([]);
      }
      await refreshJobs();
      if (runDetail && runDetail.run.jobId === job.id && (action === 'cancel' || action === 'run')) {
        try {
          const fresh = await backend.getCronRun(runDetail.run.id);
          setRunDetail((prev) => {
            if (!prev || prev.run.id !== fresh.run.id) return fresh;
            const freshIds = new Set(fresh.messages.map((item) => item.id));
            return {
              ...fresh,
              messages: [
                ...prev.messages.filter((item) => !freshIds.has(item.id)),
                ...fresh.messages,
              ],
              hasMore: prev.hasMore,
              nextBeforeSeq: prev.nextBeforeSeq,
            };
          });
        } catch {
          // Refreshing the open run detail is best-effort.
        }
      }
      if (action === 'remove') onJobRemoved?.();
    } catch (error) {
      onErrorRef.current(errorText(error));
    } finally {
      setActionBusy(null);
    }
  };

  const confirmCancelRun = (job: CronJobInfo) => {
    modal.confirm({
      title: '取消本次运行？',
      content: `将立即中断「${job.name}」当前正在执行的运行。`,
      okText: '取消运行',
      cancelText: '继续运行',
      okButtonProps: { danger: true },
      centered: true,
      onOk: () => handleAction('cancel', job),
    });
  };

  const confirmRemoveJob = (job: CronJobInfo) => {
    modal.confirm({
      title: '删除计划任务',
      content: '将同时删除该任务的运行记录、通知与 Cron 会话消息，且不可恢复。',
      okText: '删除',
      cancelText: '取消',
      okButtonProps: { danger: true },
      centered: true,
      onOk: () => handleAction('remove', job),
    });
  };

  const runningJobIdsKey = jobs
    .filter((job) => job.running)
    .map((job) => job.id)
    .join(',');
  useEffect(() => {
    if (!runningJobIdsKey) return;
    const timer = window.setInterval(() => {
      void refreshJobsQuietly();
      const currentJobId = selectedJobRef.current;
      if (currentJobId) void refreshRunsQuietly(currentJobId);
    }, 2500);
    return () => window.clearInterval(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [runningJobIdsKey]);

  const selectedJob = jobs.find((job) => job.id === selectedJobId) ?? null;
  const runsLoading =
    (selectedJobId !== null && runsJobId !== selectedJobId) || runsRefreshing;
  const visibleRuns = selectedJobId !== null && runsJobId === selectedJobId ? runs : [];
  const openRunPending = Boolean(openRunId) && runDetail?.run.id !== openRunId;
  const paneLoading = runLoading || openRunPending;

  return (
    <div className="cron-view">
      <Card
        className="cron-pane cron-jobs-pane"
        style={{ height: '100%', minHeight: 0, display: 'flex', flexDirection: 'column', overflow: 'hidden' }}
        styles={{ body: { flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column', padding: 0 } }}
      >
        <PaneHeader
          icon={<ClockCircleOutlined />}
          title="计划任务"
          action={
            <Tooltip title="刷新计划任务">
              <Button
                type="text"
                shape="circle"
                icon={<ReloadOutlined spin={jobsLoading} />}
                loading={jobsLoading}
                aria-label="刷新计划任务"
                onClick={() => void refreshJobs()}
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
                  onClick={() => void refreshJobs()}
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
                      style={{ fontSize: 12, textTransform: 'uppercase', letterSpacing: '0.04em' }}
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
                  <Button
                    icon={<ReloadOutlined />}
                    loading={jobsLoading}
                    onClick={() => void refreshJobs()}
                  >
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
              const selectJob = () => {
                runRequestRef.current += 1;
                setSessionViewOpen(false);
                setSelectedJobId(job.id);
                setRunDetail(null);
                setRunUnavailable(null);
              };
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
                          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                            {job.schedule}
                          </Typography.Text>
                        </Space>
                        <Space size={4}>
                          <CalendarOutlined style={{ color: token.colorTextTertiary }} />
                          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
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
                          style={{ margin: 0, fontSize: 12 }}
                        >
                          {job.promptPreview}
                        </Typography.Paragraph>
                      )}
                      {job.lastError && (
                        <Flex align="flex-start" gap={4}>
                          <WarningOutlined style={{ color: token.colorError, marginTop: 3 }} />
                          <Typography.Text type="danger" style={{ fontSize: 12, whiteSpace: 'pre-wrap' }}>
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
                            onClick={() => confirmCancelRun(job)}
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
                            onClick={() => void handleAction('run', job)}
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
                              onClick={() => void handleAction('pause', job)}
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
                              onClick={() => void handleAction('resume', job)}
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
                              if (key === 'delete') confirmRemoveJob(job);
                            },
                          }}
                        >
                          <Button
                            size="small"
                            type="text"
                            className="cron-icon-btn"
                            icon={<MoreOutlined />}
                            aria-label="更多任务操作"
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
                      onClick={() => setSessionViewOpen(false)}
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
                  icon={<LockOutlined />}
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
                      onClick={() => void loadOlderRunMessages()}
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
                      onClick={() => {
                        setSessionViewOpen(false);
                        setRunDetail(null);
                      }}
                    />
                  </Tooltip>
                  <span className="header-divider" aria-hidden="true" />
                  <Flex vertical gap={0} style={{ minWidth: 0 }}>
                    <Typography.Text strong ellipsis style={{ fontSize: 14 }}>
                      运行详情
                    </Typography.Text>
                    <Typography.Text type="secondary" ellipsis style={{ fontSize: 12 }}>
                      {runDetail.run.jobName}
                    </Typography.Text>
                  </Flex>
                </Flex>
                {runDetail.run.sessionId && (
                  <Button
                    type="primary"
                    icon={<MessageOutlined />}
                    onClick={() => setSessionViewOpen(true)}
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
                    column={{ xs: 1, sm: 2 }}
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
                        children: formatTime(
                          runDetail.run.startedAt ?? runDetail.run.claimedAt,
                        ),
                      },
                      {
                        key: 'end',
                        label: '结束',
                        children: formatTime(runDetail.run.finishedAt),
                      },
                      {
                        key: 'duration',
                        label: '耗时',
                        children: runDuration(runDetail.run) || '—',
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
                    <Alert
                      type="info"
                      showIcon
                      title="运行详情"
                      description={runDetail.run.detail}
                    />
                  )}
                  {runDetail.run.attachments && runDetail.run.attachments.length > 0 && (
                    <Flex vertical gap={8}>
                      <Typography.Text
                        type="secondary"
                        style={{
                          fontSize: 12,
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
              {!runDetail.run.sessionId ? (
                <UiEmptyState
                  compact
                  icon={<FileSearchOutlined />}
                  title="运行会话已被清理"
                  description="仅保留本次运行的结果元数据，历史对话不可再查看。"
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
                      onClick={() => void loadOlderRunMessages()}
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
              title={selectedJob?.name ?? '运行记录'}
              subtitle={selectedJob ? undefined : '选择左侧任务查看运行记录'}
              action={
                <Space size={4} wrap>
                  {selectedJob?.running && (
                    <Button
                      size="small"
                      danger
                      icon={<StopOutlined />}
                      loading={actionBusy === `cancel:${selectedJob.id}`}
                      onClick={() => confirmCancelRun(selectedJob)}
                    >
                      <MotionActionLabel
                        text={
                          actionBusy === `cancel:${selectedJob.id}`
                            ? '正在取消'
                            : '取消运行'
                        }
                      />
                    </Button>
                  )}
                  {selectedJob?.running === false &&
                    selectedJob.state !== 'completed' && (
                      <Button
                        size="small"
                        type="primary"
                        ghost
                        icon={<ThunderboltOutlined />}
                        loading={actionBusy === `run:${selectedJob.id}`}
                        onClick={() => void handleAction('run', selectedJob)}
                      >
                        <MotionActionLabel
                          text={
                            actionBusy === `run:${selectedJob.id}`
                              ? '正在启动'
                              : '立即运行'
                          }
                        />
                      </Button>
                    )}
                  <Tooltip title="刷新运行记录">
                    <Button
                      type="text"
                      shape="circle"
                      icon={<ReloadOutlined spin={runsLoading} />}
                      loading={runsLoading}
                      disabled={!selectedJobId}
                      aria-label="刷新运行记录"
                      onClick={() => void refreshRuns()}
                    />
                  </Tooltip>
                </Space>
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
                      onClick={() => setRunUnavailable(null)}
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
                  description={runDetailError}
                  actions={
                    <>
                      <Button
                        type="primary"
                        icon={<ReloadOutlined />}
                        loading={runLoading}
                        onClick={() => {
                          if (runDetailTargetId) void loadRunDetail(runDetailTargetId);
                        }}
                      >
                        重试
                      </Button>
                      <Button
                        onClick={() => {
                          setRunDetailError(null);
                          setRunDetailTargetId(null);
                        }}
                      >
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
                {selectedJob && <JobDetailCard job={selectedJob} />}
                <Flex align="center" justify="space-between" gap={8}>
                  <Typography.Text strong>运行记录</Typography.Text>
                  {visibleRuns.length > 0 && (
                    <Typography.Text type="secondary" style={{ fontSize: 12 }}>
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
                        onClick={() => void refreshRuns()}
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
                        onClick={() => void refreshRuns()}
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
                        <motion.div
                          style={{ width: '100%' }}
                          initial={{ opacity: 0, y: -4 }}
                          animate={{ opacity: 1, y: 0 }}
                          transition={{ duration: 0.18, ease: EASE_OUT }}
                        >
                          <Card
                            size="small"
                            hoverable
                            role="button"
                            tabIndex={0}
                            aria-label={`查看运行详情：${runStatusLabel(run.status)}，${formatTime(run.startedAt ?? run.claimedAt)}`}
                            style={{ width: '100%' }}
                            styles={{ body: { padding: 12 } }}
                            onClick={() => void loadRunDetail(run.id)}
                            onKeyDown={(event) => {
                              if (event.key === 'Enter' || event.key === ' ') {
                                event.preventDefault();
                                void loadRunDetail(run.id);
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
                                <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                                  {formatRelativeTime(run.claimedAt)}
                                </Typography.Text>
                              </Flex>
                              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                                {runSourceLabel(run.source)} ·{' '}
                                {formatTime(run.startedAt ?? run.claimedAt)}
                                {runDuration(run) ? ` · ${runDuration(run)}` : ''}
                              </Typography.Text>
                              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                              交付：{deliveryLabel(run.deliveryOutcome)}
                              {run.error && run.status !== 'cancelled' ? ` · ${run.error}` : ''}
                              </Typography.Text>
                            </Flex>
                          </Card>
                        </motion.div>
                      </List.Item>
                    )}
                  />
                )}
              </MotionFlex>
            )}
          </>
        )}
      </Card>
    </div>
  );
}
