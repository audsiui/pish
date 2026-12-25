import { describe, expect, it } from 'vitest';
import { formatSubagentDuration } from './subagentFormat';

describe('formatSubagentDuration', () => {
  it('never rounds seconds up to 60', () => {
    expect(formatSubagentDuration(59.9)).toBe('59.9 秒');
    expect(formatSubagentDuration(119.6)).toBe('1 分 59 秒');
    expect(formatSubagentDuration(3599.6)).toBe('59 分 59 秒');
    expect(formatSubagentDuration(3600.4)).toBe('1 小时 0 分');
  });
});
