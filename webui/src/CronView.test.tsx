import { App as AntdApp } from 'antd';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { CronView } from './CronView';
import type { CronBackend } from './hooks/useCronData';
import type { CronJobInfo, CronRunInfo } from './types';

const job: CronJobInfo = {
  id: 'job-1',
  name: '每日总结',
  schedule: '0 9 * * *',
  deliver: 'webui',
  originChannel: 'webui',
  prompt: '总结昨天的工作',
  promptPreview: '总结昨天的工作',
  running: false,
  state: 'scheduled',
  nextRunAt: '2026-12-26T01:00:00Z',
};

const run: CronRunInfo = {
  id: 'run-1',
  jobId: 'job-1',
  jobName: '每日总结',
  claimedAt: '2026-12-25T01:00:00Z',
  startedAt: '2026-12-25T01:00:01Z',
  finishedAt: '2026-12-25T01:02:01Z',
  status: 'completed',
  source: 'tick',
  deliveryOutcome: 'delivered',
};

function mockBackend(): CronBackend {
  return {
    listCron: vi.fn(async () => [job]),
    listCronRuns: vi.fn(async () => [run]),
    getCronRun: vi.fn(async () => ({
      run,
      messages: [],
      hasMore: false,
      nextBeforeSeq: null,
    })),
    cronPause: vi.fn(async () => undefined),
    cronResume: vi.fn(async () => undefined),
    cronRemove: vi.fn(async () => undefined),
    cronRun: vi.fn(async () => undefined),
    cronCancel: vi.fn(async () => undefined),
  };
}

describe('CronView narrow container drill-down', () => {
  it('navigates jobs -> runs -> run detail -> runs -> jobs with matching back labels', async () => {
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
      this: HTMLElement,
    ) {
      const width = this.classList.contains('cron-view') ? 500 : 1024;
      return new DOMRect(0, 0, width, 700);
    });

    const backend = mockBackend();
    const { container } = render(
      <AntdApp>
        <CronView backend={backend} onError={vi.fn()} />
      </AntdApp>,
    );

    const jobButton = await screen.findByRole('button', { name: '每日总结' });
    await waitFor(() => expect(container.querySelector('.cron-view')?.classList.contains('is-narrow')).toBe(true));
    expect(container.querySelector('.cron-runs-pane')).toBeNull();
    expect(jobButton.getAttribute('aria-current')).toBeNull();

    fireEvent.click(jobButton);
    await screen.findByRole('button', { name: '返回计划任务列表' });
    expect(container.querySelector('.cron-jobs-pane')).toBeNull();

    const runButton = await screen.findByRole('button', { name: /查看运行详情/ });
    fireEvent.click(runButton);

    const backToRuns = await screen.findByRole('button', { name: '返回运行列表' });
    expect(backend.getCronRun).toHaveBeenCalledWith('run-1');
    fireEvent.click(backToRuns);

    // Back from run detail must land on the job's run list, not the job list.
    await screen.findByText('任务请求');
    expect(container.querySelector('.cron-jobs-pane')).toBeNull();
    expect(screen.queryByRole('button', { name: '返回运行列表' })).toBeNull();
    expect(await screen.findByRole('button', { name: /查看运行详情/ })).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: '返回计划任务列表' }));
    await waitFor(() => expect(container.querySelector('.cron-jobs-pane')).toBeTruthy());
    expect(container.querySelector('.cron-runs-pane')).toBeNull();
  });
});
