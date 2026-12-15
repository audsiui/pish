import { useEffect, useRef, useState } from 'react';
import { Button, Spin } from 'antd';
import {
  ArrowLeftOutlined,
  DeleteOutlined,
  PauseCircleOutlined,
  PlayCircleOutlined,
  ReloadOutlined,
} from '@ant-design/icons';
import { AttachmentGrid } from './AttachmentGrid';
import { AssistantTurn } from './AssistantTurn';
import { Markdown } from './Markdown';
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
  getCronRun(id: string): Promise<CronRunDetailResult>;
  cronPause(id: string): Promise<void>;
  cronResume(id: string): Promise<void>;
  cronRemove(id: string): Promise<void>;
}

interface CronViewProps {
  backend: CronBackend;
  openRunId?: string | null;
  onOpenRunConsumed?: () => void;
  onOpenConversation?: (id: string) => void;
  onError: (message: string) => void;
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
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
    case 'local':
      return '本地';
    default:
      return outcome;
  }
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

function Transcript({ messages }: { messages: ChatMessage[] }) {
  return (
    <div className="cron-transcript">
      {messages.map((message) => {
        if (message.role === 'user') {
          return (
            <div className="cron-transcript-item cron-transcript-user" key={message.id}>
              <div className="cron-transcript-role">用户</div>
              <div className="cron-transcript-text">{message.text}</div>
              <AttachmentGrid attachments={message.attachments} compact />
            </div>
          );
        }
        if (message.role === 'system') {
          return (
            <div className="cron-transcript-item cron-transcript-system" key={message.id}>
              <Markdown text={message.text} />
            </div>
          );
        }
        return (
          <div className="cron-transcript-item cron-transcript-assistant" key={message.id}>
            <AssistantTurn message={message} onClarifyAnswer={noopClarifyAnswer} />
          </div>
        );
      })}
    </div>
  );
}

export function CronView({
  backend,
  openRunId,
  onOpenRunConsumed,
  onOpenConversation,
  onError,
}: CronViewProps) {
  const [jobs, setJobs] = useState<CronJobInfo[]>([]);
  const [jobsLoading, setJobsLoading] = useState(true);
  const [selectedJobId, setSelectedJobId] = useState<string | null>(null);
  const [runs, setRuns] = useState<CronRunInfo[]>([]);
  const [runsLoading, setRunsLoading] = useState(false);
  const [runDetail, setRunDetail] = useState<CronRunDetailResult | null>(null);
  const [runLoading, setRunLoading] = useState(false);
  const [actionBusy, setActionBusy] = useState<string | null>(null);
  const onErrorRef = useRef(onError);
  const consumedRef = useRef(onOpenRunConsumed);

  useEffect(() => {
    onErrorRef.current = onError;
    consumedRef.current = onOpenRunConsumed;
  }, [onError, onOpenRunConsumed]);

  const refreshJobs = async () => {
    setJobsLoading(true);
    try {
      const loaded = await backend.listCron();
      setJobs(loaded);
      setSelectedJobId((current) => {
        if (current && loaded.some((job) => job.id === current)) return current;
        return loaded[0]?.id ?? null;
      });
    } catch (error) {
      onErrorRef.current(errorText(error));
    } finally {
      setJobsLoading(false);
    }
  };

  useEffect(() => {
    void refreshJobs();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [backend]);

  useEffect(() => {
    if (!selectedJobId) {
      setRuns([]);
      return;
    }
    let disposed = false;
    setRunsLoading(true);
    void backend
      .listCronRuns(selectedJobId, 50)
      .then((loaded) => {
        if (!disposed) setRuns(loaded);
      })
      .catch((error: unknown) => {
        if (!disposed) {
          setRuns([]);
          onErrorRef.current(errorText(error));
        }
      })
      .finally(() => {
        if (!disposed) setRunsLoading(false);
      });
    return () => {
      disposed = true;
    };
  }, [backend, selectedJobId]);

  useEffect(() => {
    if (!openRunId) return;
    let disposed = false;
    setRunLoading(true);
    void backend
      .getCronRun(openRunId)
      .then((detail) => {
        if (disposed) return;
        setRunDetail(detail);
        setSelectedJobId(detail.run.jobId);
      })
      .catch((error: unknown) => {
        if (!disposed) onErrorRef.current(errorText(error));
      })
      .finally(() => {
        if (!disposed) setRunLoading(false);
        consumedRef.current?.();
      });
    return () => {
      disposed = true;
    };
  }, [backend, openRunId]);

  const loadRunDetail = async (id: string) => {
    setRunLoading(true);
    try {
      setRunDetail(await backend.getCronRun(id));
    } catch (error) {
      onErrorRef.current(errorText(error));
    } finally {
      setRunLoading(false);
    }
  };

  const refreshRuns = async () => {
    if (!selectedJobId) return;
    setRunsLoading(true);
    try {
      setRuns(await backend.listCronRuns(selectedJobId, 50));
    } catch (error) {
      onErrorRef.current(errorText(error));
    } finally {
      setRunsLoading(false);
    }
  };

  const handleAction = async (action: 'pause' | 'resume' | 'remove', job: CronJobInfo) => {
    setActionBusy(`${action}:${job.id}`);
    try {
      if (action === 'pause') await backend.cronPause(job.id);
      else if (action === 'resume') await backend.cronResume(job.id);
      else await backend.cronRemove(job.id);
      if (action === 'remove' && selectedJobId === job.id) {
        setRunDetail(null);
        setRuns([]);
      }
      await refreshJobs();
    } catch (error) {
      onErrorRef.current(errorText(error));
    } finally {
      setActionBusy(null);
    }
  };

  const selectedJob = jobs.find((job) => job.id === selectedJobId) ?? null;

  return (
    <div className="cron-view">
      <section className="cron-pane cron-jobs-pane">
        <div className="cron-pane-head">
          <div>
            <h2>计划任务</h2>
            <span>仅显示 WebUI 创建的任务</span>
          </div>
          <Button
            type="text"
            shape="circle"
            icon={<ReloadOutlined />}
            loading={jobsLoading}
            aria-label="刷新计划任务"
            onClick={() => void refreshJobs()}
          />
        </div>
        {jobsLoading && jobs.length === 0 ? (
          <div className="cron-empty">
            <Spin size="small" /> 正在加载计划任务…
          </div>
        ) : jobs.length === 0 ? (
          <div className="cron-empty">
            暂无 WebUI 计划任务。在 WebUI 会话里让 agent 用 <code>cronjob_manage</code>{' '}
            创建任务即可。
          </div>
        ) : (
          <div className="cron-job-list">
            {jobs.map((job) => (
              <div
                className={`cron-job-card ${selectedJobId === job.id ? 'is-selected' : ''}`}
                key={job.id}
              >
                <button
                  type="button"
                  className="cron-job-main"
                  onClick={() => {
                    setSelectedJobId(job.id);
                    setRunDetail(null);
                  }}
                >
                  <span className="cron-job-top">
                    <span className="cron-job-name">{job.name}</span>
                    <span className={`cron-state cron-state-${job.state}`}>
                      {jobStateLabel(job.state)}
                    </span>
                  </span>
                  <span className="cron-job-meta">{job.schedule} · 下次 {job.nextRunAt ? formatTime(job.nextRunAt) : '—'}</span>
                  <span className="cron-job-target">目标：WebUI 收件箱</span>
                  {job.promptPreview && (
                    <span className="cron-job-prompt">{job.promptPreview}</span>
                  )}
                  {job.lastError && <span className="cron-job-error">{job.lastError}</span>}
                </button>
                <div className="cron-job-actions">
                  {job.state === 'scheduled' ? (
                    <Button
                      size="small"
                      icon={<PauseCircleOutlined />}
                      loading={actionBusy === `pause:${job.id}`}
                      onClick={() => void handleAction('pause', job)}
                    >
                      暂停
                    </Button>
                  ) : (
                    <Button
                      size="small"
                      icon={<PlayCircleOutlined />}
                      loading={actionBusy === `resume:${job.id}`}
                      onClick={() => void handleAction('resume', job)}
                    >
                      恢复
                    </Button>
                  )}
                  <Button
                    size="small"
                    danger
                    icon={<DeleteOutlined />}
                    loading={actionBusy === `remove:${job.id}`}
                    onClick={() => void handleAction('remove', job)}
                  >
                    删除
                  </Button>
                </div>
              </div>
            ))}
          </div>
        )}
      </section>

      <section className="cron-pane cron-runs-pane">
        {runLoading && !runDetail && (
          <div className="cron-empty">
            <Spin size="small" /> 正在加载运行详情…
          </div>
        )}
        {runDetail ? (
          <div className="cron-run-detail">
            <div className="cron-run-detail-head">
              <Button
                type="text"
                icon={<ArrowLeftOutlined />}
                onClick={() => setRunDetail(null)}
              >
                返回运行列表
              </Button>
              {runDetail.run.sessionId && onOpenConversation && (
                <Button
                  size="small"
                  onClick={() => onOpenConversation(runDetail.run.sessionId as string)}
                >
                  打开运行会话
                </Button>
              )}
            </div>
            <div className="cron-run-meta-card">
              <div className="cron-run-title">
                <span>{runDetail.run.jobName}</span>
                <span className={`cron-run-status status-${runDetail.run.status}`}>
                  {runStatusLabel(runDetail.run.status)}
                </span>
              </div>
              <div className="cron-run-meta-grid">
                <span>运行 ID</span>
                <code>{runDetail.run.id}</code>
                <span>来源</span>
                <span>{runDetail.run.source}</span>
                <span>开始</span>
                <span>{formatTime(runDetail.run.startedAt ?? runDetail.run.claimedAt)}</span>
                <span>结束</span>
                <span>{formatTime(runDetail.run.finishedAt)}</span>
                <span>耗时</span>
                <span>{runDuration(runDetail.run) || '—'}</span>
                <span>交付</span>
                <span>{deliveryLabel(runDetail.run.deliveryOutcome)}</span>
                {runDetail.run.error && (
                  <>
                    <span>错误</span>
                    <span className="cron-run-error">{runDetail.run.error}</span>
                  </>
                )}
                {runDetail.run.detail && (
                  <>
                    <span>详情</span>
                    <span>{runDetail.run.detail}</span>
                  </>
                )}
              </div>
              {runDetail.run.attachments && runDetail.run.attachments.length > 0 && (
                <div className="cron-run-attachments">
                  <h3>产出文件</h3>
                  <AttachmentGrid attachments={runDetail.run.attachments} />
                </div>
              )}
            </div>
            {!runDetail.run.sessionId ? (
              <div className="cron-empty">运行会话已被清理，仅显示结果元数据</div>
            ) : runDetail.messages.length === 0 ? (
              <div className="cron-empty">运行会话暂无消息记录</div>
            ) : (
              <Transcript messages={runDetail.messages} />
            )}
          </div>
        ) : (
          <>
            <div className="cron-pane-head">
              <div>
                <h2>{selectedJob?.name ?? '运行记录'}</h2>
                <span>
                  {selectedJob ? '目标：WebUI 收件箱 · 只读运行轨迹' : '选择左侧任务查看运行记录'}
                </span>
              </div>
              <Button
                type="text"
                shape="circle"
                icon={<ReloadOutlined />}
                loading={runsLoading}
                disabled={!selectedJobId}
                aria-label="刷新运行记录"
                onClick={() => void refreshRuns()}
              />
            </div>
            {runsLoading && runs.length === 0 ? (
              <div className="cron-empty">
                <Spin size="small" /> 正在加载运行记录…
              </div>
            ) : !selectedJobId ? (
              <div className="cron-empty">请选择一个计划任务</div>
            ) : runs.length === 0 ? (
              <div className="cron-empty">该任务还没有运行记录</div>
            ) : (
              <div className="cron-run-list">
                {runs.map((run) => (
                  <button
                    type="button"
                    className="cron-run-item"
                    key={run.id}
                    onClick={() => void loadRunDetail(run.id)}
                  >
                    <span className="cron-run-item-top">
                      <span className={`cron-run-status status-${run.status}`}>
                        {runStatusLabel(run.status)}
                      </span>
                      <span className="cron-run-time">{formatRelativeTime(run.claimedAt)}</span>
                    </span>
                    <span className="cron-run-item-meta">
                      {run.source} · {formatTime(run.startedAt ?? run.claimedAt)}
                      {runDuration(run) ? ` · ${runDuration(run)}` : ''}
                    </span>
                    <span className="cron-run-item-meta">
                      交付：{deliveryLabel(run.deliveryOutcome)}
                      {run.error ? ` · ${run.error}` : ''}
                    </span>
                  </button>
                ))}
              </div>
            )}
          </>
        )}
      </section>
    </div>
  );
}
