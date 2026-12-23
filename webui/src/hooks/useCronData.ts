import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { App as AntdApp } from 'antd';
import { PAGE_SIZE } from '../constants';
import { usePolling } from '../usePolling';
import { sleep } from '../utils/async';
import { describeError as errorText, isNotFoundError } from '../utils/errors';
import { mergeOlderMessages } from '../utils/messages';
import type {
  CronJobInfo,
  CronRunDetailResult,
  CronRunInfo,
} from '../types';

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

interface UseCronDataOptions {
  backend: CronBackend;
  openRunId?: string | null;
  onOpenRunConsumed?: () => void;
  onJobRemoved?: () => void;
  onRunUnavailable?: () => void;
  onError: (message: string) => void;
}

export function useCronData({
  backend,
  openRunId,
  onOpenRunConsumed,
  onJobRemoved,
  onRunUnavailable,
  onError,
}: UseCronDataOptions) {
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
  const [runDetailError, setRunDetailError] = useState<{
    runId: string;
    message: string;
  } | null>(null);
  const [runHistoryLoading, setRunHistoryLoading] = useState(false);
  const loadOlderButtonRef = useRef<HTMLButtonElement | null>(null);
  const pendingOlderScrollRef = useRef(false);
  const [sessionViewOpen, setSessionViewOpen] = useState(false);
  const [actionBusy, setActionBusy] = useState<string | null>(null);
  const actionBusyRef = useRef<string | null>(null);
  const runRequestRef = useRef(0);
  const runsRequestRef = useRef(0);
  const onErrorRef = useRef(onError);
  const consumedRef = useRef(onOpenRunConsumed);
  const unavailableRef = useRef(onRunUnavailable);
  const jobRemovedRef = useRef(onJobRemoved);
  const selectedJobRef = useRef<string | null>(null);

  useEffect(() => {
    selectedJobRef.current = selectedJobId;
  }, [selectedJobId]);

  useEffect(() => {
    onErrorRef.current = onError;
    consumedRef.current = onOpenRunConsumed;
    unavailableRef.current = onRunUnavailable;
    jobRemovedRef.current = onJobRemoved;
  }, [onError, onOpenRunConsumed, onRunUnavailable, onJobRemoved]);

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
    // Initial load only depends on the backend instance.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [backend]);

  useEffect(() => {
    if (!selectedJobId) return;
    let disposed = false;
    const requestId = ++runsRequestRef.current;
    void backend
      .listCronRuns(selectedJobId, PAGE_SIZE.cronRuns)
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
        setRunDetail(detail);
        setSelectedJobId(detail.run.jobId);
      })
      .catch((error: unknown) => {
        if (disposed || requestId !== runRequestRef.current) return;
        setRunUnavailable(null);
        if (isNotFoundError(error)) {
          setRunDetail(null);
          setRunDetailError(null);
          setRunUnavailable('该计划任务或运行记录已删除，无法查看本次运行。');
          unavailableRef.current?.();
        } else {
          setRunDetail(null);
          setRunDetailError({ runId: openRunId, message: errorText(error) });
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
      const detail = await backend.getCronRun(id);
      if (requestId !== runRequestRef.current) return;
      setRunDetail(detail);
    } catch (error) {
      if (requestId !== runRequestRef.current) return;
      if (isNotFoundError(error)) {
        setRunDetail(null);
        setRunUnavailable('该计划任务或运行记录已删除，无法查看本次运行。');
        unavailableRef.current?.();
      } else {
        setRunDetail(null);
        setRunDetailError({ runId: id, message: errorText(error) });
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
      const page = await backend.getCronRun(runId, beforeSeq, PAGE_SIZE.cronRunHistory);
      setRunDetail((prev) => {
        if (!prev || prev.run.id !== runId) return prev;
        return {
          ...prev,
          messages: mergeOlderMessages(prev.messages, page.messages),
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
      const loaded = await backend.listCronRuns(jobId, PAGE_SIZE.cronRuns);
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
      const loaded = await backend.listCronRuns(jobId, PAGE_SIZE.cronRuns);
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
      await sleep(attempt === 0 ? 120 : 250);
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
    if (actionBusyRef.current !== null) return;
    const busyKey = `${action}:${job.id}`;
    actionBusyRef.current = busyKey;
    setActionBusy(busyKey);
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
      if (action === 'remove') jobRemovedRef.current?.();
    } catch (error) {
      onErrorRef.current(errorText(error));
    } finally {
      if (actionBusyRef.current === busyKey) {
        actionBusyRef.current = null;
        setActionBusy(null);
      }
    }
  };

  const confirmCancelRun = (job: CronJobInfo) => {
    if (actionBusyRef.current !== null) return;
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
    if (actionBusyRef.current !== null) return;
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
  usePolling(
    async (signal) => {
      if (signal.aborted) return 2500;
      void refreshJobsQuietly();
      const currentJobId = selectedJobRef.current;
      if (currentJobId) void refreshRunsQuietly(currentJobId);
      return 2500;
    },
    runningJobIdsKey !== '',
    runningJobIdsKey,
  );

  const selectJob = (jobId: string) => {
    runRequestRef.current += 1;
    setSessionViewOpen(false);
    setSelectedJobId(jobId);
    setRunDetail(null);
    setRunLoading(false);
    setRunUnavailable(null);
    setRunDetailError(null);
  };

  const closeRunDetail = () => {
    runRequestRef.current += 1;
    setSessionViewOpen(false);
    setRunDetail(null);
    setRunLoading(false);
    setRunUnavailable(null);
    setRunDetailError(null);
  };

  const selectedJob = jobs.find((job) => job.id === selectedJobId) ?? null;
  const runsLoading =
    (selectedJobId !== null && runsJobId !== selectedJobId) || runsRefreshing;
  const visibleRuns = selectedJobId !== null && runsJobId === selectedJobId ? runs : [];
  const openRunPending = Boolean(openRunId) && runDetail?.run.id !== openRunId;
  const paneLoading = runLoading || openRunPending;

  return {
    jobs,
    jobsLoading,
    jobsError,
    selectedJobId,
    selectedJob,
    selectJob,
    closeRunDetail,
    runs,
    runsLoading,
    runsRefreshing,
    runsError,
    visibleRuns,
    runDetail,
    runLoading,
    runUnavailable,
    setRunUnavailable,
    runDetailError,
    setRunDetailError,
    runHistoryLoading,
    loadOlderButtonRef,
    sessionViewOpen,
    setSessionViewOpen,
    actionBusy,
    paneLoading,
    refreshJobs,
    refreshRuns,
    loadRunDetail,
    loadOlderRunMessages,
    handleAction,
    confirmCancelRun,
    confirmRemoveJob,
  };
}
