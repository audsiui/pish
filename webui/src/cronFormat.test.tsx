import { describe, expect, it } from 'vitest';
import { jobStateLabel, jobStatusColor, runDuration, runStatusColor } from './cronFormat';

describe('cron status formatting', () => {
  it('keeps scheduled jobs neutral and treats unknown runs as warnings', () => {
    expect(jobStateLabel('scheduled')).toBe('定时中');
    expect(jobStatusColor('scheduled')).toBe('default');
    expect(runStatusColor('running')).toBe('processing');
    expect(runStatusColor('unknown')).toBe('warning');
  });
});

describe('runDuration', () => {
  it('formats minute-level durations and shows elapsed time for running runs', () => {
    const base = {
      id: 'r1',
      jobId: 'j1',
      jobName: 'job',
      claimedAt: '2026-12-25T00:00:00Z',
      source: 'tick',
      status: 'completed',
    };
    expect(
      runDuration({
        ...base,
        startedAt: '2026-12-25T00:00:00Z',
        finishedAt: '2026-12-25T00:02:00Z',
      }),
    ).toBe('2 分 0 秒');
    const running = runDuration({
      ...base,
      status: 'running',
      startedAt: new Date(Date.now() - 65_000).toISOString(),
    });
    expect(running).toMatch(/^\d+ 分 \d+ 秒$/);
  });

  it('uses the supplied nowMs clock baseline for live runs without wall-clock drift', () => {
    const run = {
      id: 'r2',
      jobId: 'j1',
      jobName: 'job',
      claimedAt: '2026-12-25T00:00:00Z',
      startedAt: '2026-12-25T00:00:10.000Z',
      source: 'tick',
      status: 'running',
    };
    const fixedNow = Date.parse('2026-12-25T00:01:15.000Z');
    expect(runDuration(run, fixedNow)).toBe('1 分 5 秒');
    expect(runDuration(run, fixedNow + 1000)).toBe('1 分 6 秒');
  });
});
