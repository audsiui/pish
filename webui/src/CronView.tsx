import { useState } from 'react';
import { CronJobsPane } from './CronJobsPane';
import { CronRunPane } from './CronRunPane';
import { useCronData, type CronBackend } from './hooks/useCronData';
import { useMediaQuery } from './hooks/useMediaQuery';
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
  const narrow = useMediaQuery('(max-width: 899px)');
  const [mobileDetailOpen, setMobileDetailOpen] = useState(false);
  // On phones the desktop two-pane layout becomes a single-column drill-down:
  // job list -> job detail/runs -> run detail. A deep-linked run opens directly.
  const deepLinkedDetail =
    narrow &&
    cron.selectedJobId !== null &&
    (cron.runDetail !== null ||
      cron.runDetailError !== null ||
      cron.runUnavailable !== null);
  const showMobileDetail = mobileDetailOpen || deepLinkedDetail;
  const showJobs = !narrow || !showMobileDetail;
  const showRunPane = !narrow || showMobileDetail;
  const SELECTED_JOB_TITLE = '.cron-jobs-list .card-title-action[aria-current="true"]';
  const focusSelectedJob = () =>
    focusWhenReady(`${SELECTED_JOB_TITLE}, .cron-jobs-list .card-title-action`);

  return (
    <div className={`cron-view${narrow ? ' is-narrow' : ''}`}>
      {showJobs && (
        <CronJobsPane
          jobs={cron.jobs}
          jobsLoading={cron.jobsLoading}
          jobsError={cron.jobsError}
          selectedJobId={cron.selectedJobId}
          actionBusy={cron.actionBusy}
          onRefresh={() => void cron.refreshJobs()}
          onSelectJob={(jobId) => {
            cron.selectJob(jobId);
            if (narrow) {
              setMobileDetailOpen(true);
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
          onRetryRunDetail={(runId) => {
            void cron.loadRunDetail(runId);
            focusWhenReady('.cron-runs-pane button[aria-label="返回运行列表"]');
          }}
          onLoadRunDetail={(runId) => {
            void cron.loadRunDetail(runId);
            focusWhenReady('.cron-runs-pane button[aria-label="返回运行列表"]');
          }}
          onRefreshRuns={() => void cron.refreshRuns()}
          onLoadOlderRunMessages={() => void cron.loadOlderRunMessages()}
          onCancelJob={cron.confirmCancelRun}
          onRunJob={(job) => void cron.handleAction('run', job)}
          onCloseRunDetail={() => {
            cron.closeRunDetail();
            if (narrow) {
              setMobileDetailOpen(false);
              focusSelectedJob();
            }
          }}
          onBackToJobs={
            narrow
              ? () => {
                  setMobileDetailOpen(false);
                  focusSelectedJob();
                }
              : undefined
          }
          onClearRunUnavailable={() => cron.setRunUnavailable(null)}
          onClearRunDetailError={() => cron.setRunDetailError(null)}
        />
      )}
    </div>
  );
}
