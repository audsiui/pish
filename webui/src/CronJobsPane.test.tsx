import { App as AntdApp } from 'antd';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { CronJobsPane } from './CronJobsPane';

afterEach(() => {
  vi.restoreAllMocks();
});

describe('CronJobsPane empty example', () => {
  it('copies the example prompt from the empty state', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, 'clipboard', {
      value: { writeText },
      configurable: true,
    });
    render(
      <AntdApp>
        <CronJobsPane
          jobs={[]}
          jobsLoading={false}
          jobsError={null}
          selectedJobId={null}
          actionBusy={null}
          onRefresh={vi.fn()}
          onSelectJob={vi.fn()}
          onRun={vi.fn()}
          onCancel={vi.fn()}
          onPause={vi.fn()}
          onResume={vi.fn()}
          onDelete={vi.fn()}
        />
      </AntdApp>,
    );
    fireEvent.click(screen.getByRole('button', { name: '复制示例指令' }));
    expect(writeText).toHaveBeenCalledWith('创建每天 9 点总结待办的计划任务');
    await waitFor(() =>
      expect(screen.getByText('已复制示例指令，到会话中粘贴发送即可')).toBeTruthy(),
    );
  });
});
