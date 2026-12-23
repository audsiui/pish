import { CronJobsPane } from './CronJobsPane';
import { CronRunPane } from './CronRunPane';
import { useCronData, type CronBackend } from './hooks/useCronData';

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

  return (
    <div className="cron-view">
      <CronJobsPane
        jobs={cron.jobs}
        jobsLoading={cron.jobsLoading}
        jobsError={cron.jobsError}
        selectedJobId={cron.selectedJobId}
        actionBusy={cron.actionBusy}
        onRefresh={() => void cron.refreshJobs()}
        onSelectJob={cron.selectJob}
        onRun={(job) => void cron.handleAction('run', job)}
        onCancel={cron.confirmCancelRun}
        onPause={(job) => void cron.handleAction('pause', job)}
        onResume={(job) => void cron.handleAction('resume', job)}
        onDelete={cron.confirmRemoveJob}
        onOpenChat={onOpenChat}
      />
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
        onRetryRunDetail={(runId) => void cron.loadRunDetail(runId)}
        onLoadRunDetail={(runId) => void cron.loadRunDetail(runId)}
        onRefreshRuns={() => void cron.refreshRuns()}
        onLoadOlderRunMessages={() => void cron.loadOlderRunMessages()}
        onCancelJob={cron.confirmCancelRun}
        onRunJob={(job) => void cron.handleAction('run', job)}
        onCloseRunDetail={cron.closeRunDetail}
        onClearRunUnavailable={() => cron.setRunUnavailable(null)}
        onClearRunDetailError={() => cron.setRunDetailError(null)}
      />
    </div>
  );
}
