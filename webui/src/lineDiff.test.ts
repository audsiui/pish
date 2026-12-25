import { describe, expect, it } from 'vitest';
import { computeLineDiff } from './lineDiff';

describe('computeLineDiff', () => {
  it('handles pure additions and pure deletions including empty strings', () => {
    expect(computeLineDiff('', 'one\ntwo')).toEqual([
      { type: 'added', text: 'one', id: 'diff-0' },
      { type: 'added', text: 'two', id: 'diff-1' },
    ]);
    expect(computeLineDiff('one\ntwo', '')).toEqual([
      { type: 'removed', text: 'one', id: 'diff-0' },
      { type: 'removed', text: 'two', id: 'diff-1' },
    ]);
    expect(computeLineDiff('', '')).toEqual([]);
  });

  it('computes modified lines and normalizes CRLF and trailing newlines', () => {
    const rows = computeLineDiff('a\r\nold\r\nc\r\n', 'a\nnew\nc\n');
    expect(rows).toEqual([
      { type: 'context', text: 'a', id: 'diff-0' },
      { type: 'removed', text: 'old', id: 'diff-1' },
      { type: 'added', text: 'new', id: 'diff-2' },
      { type: 'context', text: 'c', id: 'diff-3' },
    ]);
    expect(rows.some((row) => row.type === 'fold')).toBe(false);
  });

  it('keeps contextLines around edits and folds omitted context with a count', () => {
    const oldLines = Array.from({ length: 12 }, (_, i) => `line${i + 1}`);
    const newLines = [...oldLines];
    newLines[5] = 'line6-changed';
    const folded = computeLineDiff(oldLines.join('\n'), newLines.join('\n'), 2);
    expect(folded[0]).toMatchObject({ type: 'fold', count: 3 });
    expect(folded[folded.length - 1]).toMatchObject({ type: 'fold', count: 4 });
    expect(folded.filter((row) => row.type === 'context').map((row) => row.text)).toEqual([
      'line4',
      'line5',
      'line7',
      'line8',
    ]);
    expect(folded.filter((row) => row.type !== 'fold' && row.type !== 'context')).toEqual([
      expect.objectContaining({ type: 'removed', text: 'line6' }),
      expect.objectContaining({ type: 'added', text: 'line6-changed' }),
    ]);
  });

  it('falls back to coarse diff without hanging on very large inputs', () => {
    const oldLines = Array.from({ length: 600 }, (_, i) => `old-${i}`);
    const newLines = Array.from({ length: 600 }, (_, i) => `new-${i}`);
    const start = Date.now();
    const rows = computeLineDiff(oldLines.join('\n'), newLines.join('\n'));
    expect(Date.now() - start).toBeLessThan(1500);
    expect(rows.some((row) => row.type === 'removed')).toBe(true);
    expect(rows.some((row) => row.type === 'added')).toBe(true);
  });
});
