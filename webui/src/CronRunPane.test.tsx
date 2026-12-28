import { createRef } from 'react';
import { App as AntdApp } from 'antd';
import { render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { CronRunPane } from './CronRunPane';
import type { CronJobInfo, CronRunDetailResult, CronRunInfo } from './types';

const job: CronJobInfo = {
  id: 'job-1',
  name: '每日签到',
  schedule: '0 9 * * *',
  deliver: 'webui',
  originChannel: 'webui',
  prompt: '每天签到',
  promptPreview: '每天签到',
  running: false,
  state: 'scheduled',
  nextRunAt: '2026-12-29T01:00:00Z',
};

const run: CronRunInfo = {
  id: 'run-1',
  jobId: job.id,
  jobName: job.name,
  claimedAt: '2026-12-28T01:00:00Z',
  startedAt: '2026-12-28T01:00:01Z',
  finishedAt: '2026-12-28T01:00:05Z',
  status: 'completed',
  source: 'tick',
  deliveryOutcome: 'delivered',
};

function renderPane({
  runDetail = null,
  visibleRuns = [],
}: {
  runDetail?: CronRunDetailResult | null;
  visibleRuns?: CronRunInfo[];
}) {
  return render(
    <AntdApp>
      <CronRunPane
        jobs={[job]}
        jobsError={null}
        selectedJob={job}
        selectedJobId={job.id}
        runDetail={runDetail}
        runLoading={false}
        runUnavailable={null}
        runDetailError={null}
        runHistoryLoading={false}
        loadOlderButtonRef={createRef<HTMLButtonElement>()}
        sessionViewOpen={false}
        onSessionViewOpenChange={vi.fn()}
        visibleRuns={visibleRuns}
        runsLoading={false}
        runsRefreshing={false}
        runsError={null}
        actionBusy={null}
        paneLoading={false}
        onRetryRunDetail={vi.fn()}
        onLoadRunDetail={vi.fn()}
        onRefreshRuns={vi.fn()}
        onLoadOlderRunMessages={vi.fn()}
        onCancelJob={vi.fn()}
        onRunJob={vi.fn()}
        onCloseRunDetail={vi.fn()}
        onClearRunUnavailable={vi.fn()}
        onClearRunDetailError={vi.fn()}
      />
    </AntdApp>,
  );
}

describe('CronRunPane returned content', () => {
  it('keeps the returned content visible after the run session is cleaned up', async () => {
    renderPane({
      runDetail: {
        run: { ...run, sessionCleared: true, detail: 'agent run (tick)' },
        messages: [],
        hasMore: false,
        nextBeforeSeq: null,
        resultText: '签到成功，已获得 5 积分',
      },
    });

    expect(screen.getByText('返回内容')).toBeTruthy();
    expect(
      await screen.findByText('签到成功，已获得 5 积分', {}, { timeout: 10000 }),
    ).toBeTruthy();
    expect(screen.getByText('运行会话已被清理')).toBeTruthy();
    expect(
      screen.getByText('完整会话历史不可再查看，本次运行的返回内容已保留在上方。'),
    ).toBeTruthy();
  });

  it('does not claim a script run without a session was cleaned up', async () => {
    renderPane({
      runDetail: {
        run: { ...run, sessionCleared: false, detail: 'no_agent (source: tick)' },
        messages: [],
        hasMore: false,
        nextBeforeSeq: null,
        resultText: 'watchdog-ok',
      },
    });

    expect(await screen.findByText('watchdog-ok', {}, { timeout: 10000 })).toBeTruthy();
    expect(screen.getByText('本次运行未创建会话')).toBeTruthy();
    expect(screen.queryByText('运行会话已被清理')).toBeNull();
    expect(
      screen.getByText('本次运行没有创建会话记录，返回内容已保留在上方。'),
    ).toBeTruthy();
  });

  it('shows a returned-content preview on each run list card', () => {
    renderPane({
      visibleRuns: [{ ...run, resultPreview: '签到成功，已获得 5 积分' }],
    });

    expect(screen.getByText('签到成功，已获得 5 积分')).toBeTruthy();
  });
});
