import { useLayoutEffect, useRef, useState } from 'react';
import { CronJobsPane } from './CronJobsPane';
import { CronRunPane } from './CronRunPane';
import { useCronData, type CronBackend } from './hooks/useCronData';
import { focusWhenReady } from './utils/focus';

export type { CronBackend };

interface CronViewProps {
  backend: CronBackend;
  openRunId?: string | null;
  onOpenRunConsumed?: () => void;
  onJobRemoved?: () => void;
  onRunUnavailable?: () => void;
  onOpenChat?: () => void;
  onError: (message: string) => void;
}

type MobileLevel = 'jobs' | 'runs' | 'run';

const NARROW_CONTAINER_WIDTH = 760;

function estimateViewportNarrow(): boolean {
  if (typeof window === 'undefined') return false;
  const viewport = window.innerWidth || 0;
  const sidebarWidth = viewport >= 900 ? 304 : 0;
  return viewport - sidebarWidth < NARROW_CONTAINER_WIDTH;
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
  const cron = useCronData({
    backend,
    openRunId,
    onOpenRunConsumed,
    onJobRemoved,
    onRunUnavailable,
    onError,
  });
  const rootRef = useRef<HTMLDivElement | null>(null);
  const [narrow, setNarrow] = useState(estimateViewportNarrow);
  const [mobileLevel, setMobileLevel] = useState<MobileLevel>(() => (openRunId ? 'run' : 'jobs'));
  const wasNarrowRef = useRef(narrow);

  useLayoutEffect(() => {
    const element = rootRef.current;
    if (!element) return;
    const measure = () => {
      const width = element.getBoundingClientRect().width;
      const nextNarrow = width > 0 ? width < NARROW_CONTAINER_WIDTH : estimateViewportNarrow();
      if (wasNarrowRef.current && !nextNarrow) setMobileLevel('runs');
      wasNarrowRef.current = nextNarrow;
      setNarrow(nextNarrow);
    };
    measure();
    const observer =
      typeof ResizeObserver !== 'undefined' ? new ResizeObserver(measure) : null;
    observer?.observe(element);
    window.addEventListener('resize', measure);
    return () => {
      observer?.disconnect();
      window.removeEventListener('resize', measure);
    };
  }, []);

  const effectiveLevel: MobileLevel =
    mobileLevel === 'jobs' &&
    (cron.runDetail || cron.runDetailError !== null || cron.runUnavailable !== null)
      ? 'run'
      : mobileLevel;
  const showJobs = !narrow || effectiveLevel === 'jobs';
  const showRunPane = !narrow || effectiveLevel !== 'jobs';
  const SELECTED_JOB_TITLE = '.cron-jobs-list .card-title-action[aria-current="true"]';
  const focusSelectedJob = () =>
    focusWhenReady(`${SELECTED_JOB_TITLE}, .cron-jobs-list .card-title-action`);

  return (
    <div ref={rootRef} className={`cron-view${narrow ? ' is-narrow' : ''}`}>
      {showJobs && (
        <CronJobsPane
          jobs={cron.jobs}
          jobsLoading={cron.jobsLoading}
          jobsError={cron.jobsError}
          selectedJobId={narrow && mobileLevel === 'jobs' ? null : cron.selectedJobId}
          actionBusy={cron.actionBusy}
          onRefresh={() => void cron.refreshJobs()}
          onSelectJob={(jobId) => {
            cron.selectJob(jobId);
            if (narrow) {
              setMobileLevel('runs');
              focusWhenReady('.cron-runs-pane button[aria-label="返回计划任务列表"]');
            }
          }}
          onRun={(job) => void cron.handleAction('run', job)}
          onCancel={cron.confirmCancelRun}
          onPause={(job) => void cron.handleAction('pause', job)}
          onResume={(job) => void cron.handleAction('resume', job)}
          onDelete={cron.confirmRemoveJob}
          onOpenChat={onOpenChat}
        />
      )}
      {showRunPane && (
        <CronRunPane
          jobs={cron.jobs}
          jobsError={cron.jobsError}
          selectedJob={cron.selectedJob}
          selectedJobId={cron.selectedJobId}
          runDetail={cron.runDetail}
          runLoading={cron.runLoading}
          runUnavailable={cron.runUnavailable}
          runDetailError={cron.runDetailError}
          runHistoryLoading={cron.runHistoryLoading}
          loadOlderButtonRef={cron.loadOlderButtonRef}
          sessionViewOpen={cron.sessionViewOpen}
          onSessionViewOpenChange={cron.setSessionViewOpen}
          visibleRuns={cron.visibleRuns}
          runsLoading={cron.runsLoading}
          runsRefreshing={cron.runsRefreshing}
          runsError={cron.runsError}
          actionBusy={cron.actionBusy}
          paneLoading={cron.paneLoading}
          compactLayout={narrow}
          onRetryRunDetail={(runId) => {
            void cron.loadRunDetail(runId);
            setMobileLevel('run');
            // On success this lands on the run detail's back button; if the
            // retry fails again, the error state's "返回运行列表" button shares
            // the same aria-label so focus is recovered instead of falling to
            // <body>.
            focusWhenReady('.cron-runs-pane button[aria-label="返回运行列表"]');
          }}
          onLoadRunDetail={(runId) => {
            void cron.loadRunDetail(runId);
            if (narrow) setMobileLevel('run');
            focusWhenReady('.cron-runs-pane button[aria-label="返回运行列表"]');
          }}
          onRefreshRuns={() => void cron.refreshRuns()}
          onLoadOlderRunMessages={() => void cron.loadOlderRunMessages()}
          onCancelJob={cron.confirmCancelRun}
          onRunJob={(job) => void cron.handleAction('run', job)}
          onCloseRunDetail={() => {
            cron.closeRunDetail();
            if (narrow) {
              setMobileLevel('runs');
              focusWhenReady('.cron-runs-pane button[aria-label="返回计划任务列表"]');
            }
          }}
          onBackToJobs={
            narrow
              ? () => {
                  cron.closeRunDetail();
                  setMobileLevel('jobs');
                  focusSelectedJob();
                }
              : undefined
          }
          onClearRunUnavailable={() => {
            cron.closeRunDetail();
            if (narrow) {
              setMobileLevel('runs');
              focusWhenReady('.cron-runs-pane button[aria-label="返回计划任务列表"]');
            }
          }}
          onClearRunDetailError={() => {
            cron.closeRunDetail();
            if (narrow) {
              setMobileLevel('runs');
              focusWhenReady('.cron-runs-pane button[aria-label="返回计划任务列表"]');
            }
          }}
        />
      )}
    </div>
  );
}
