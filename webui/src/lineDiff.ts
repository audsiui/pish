export interface LineDiffRow {
  type: 'context' | 'removed' | 'added' | 'fold';
  text: string;
  count?: number;
  id: string;
}

type RawDiffRow = Omit<LineDiffRow, 'id'>;

const MAX_LCS_CELLS = 200_000;

function splitLines(text: string): string[] {
  return text === '' ? [] : text.replace(/\r\n/g, '\n').replace(/\n$/, '').split('\n');
}

function lcsMiddle(oldLines: string[], newLines: string[]): RawDiffRow[] {
  const n = oldLines.length;
  const m = newLines.length;
  const rows = n + 1;
  const cols = m + 1;
  const dp = new Uint32Array(rows * cols);
  for (let i = n - 1; i >= 0; i -= 1) {
    for (let j = m - 1; j >= 0; j -= 1) {
      dp[i * cols + j] =
        oldLines[i] === newLines[j]
          ? dp[(i + 1) * cols + (j + 1)] + 1
          : Math.max(dp[(i + 1) * cols + j], dp[i * cols + (j + 1)]);
    }
  }
  const out: RawDiffRow[] = [];
  let i = 0;
  let j = 0;
  while (i < n || j < m) {
    if (i < n && j < m && oldLines[i] === newLines[j]) {
      out.push({ type: 'context', text: oldLines[i] });
      i += 1;
      j += 1;
    } else if (i < n && (j === m || dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)])) {
      out.push({ type: 'removed', text: oldLines[i] });
      i += 1;
    } else {
      out.push({ type: 'added', text: newLines[j] });
      j += 1;
    }
  }
  return out;
}

/** Compute a line-level unified-style diff with surrounding context folded. */
export function computeLineDiff(
  oldText: string,
  newText: string,
  contextLines = 2,
): LineDiffRow[] {
  const oldLines = splitLines(oldText);
  const newLines = splitLines(newText);

  let prefix = 0;
  while (prefix < oldLines.length && prefix < newLines.length && oldLines[prefix] === newLines[prefix]) {
    prefix += 1;
  }
  let suffix = 0;
  while (
    suffix < oldLines.length - prefix &&
    suffix < newLines.length - prefix &&
    oldLines[oldLines.length - 1 - suffix] === newLines[newLines.length - 1 - suffix]
  ) {
    suffix += 1;
  }

  const oldMid = oldLines.slice(prefix, oldLines.length - suffix);
  const newMid = newLines.slice(prefix, newLines.length - suffix);
  const middle: RawDiffRow[] =
    oldMid.length * newMid.length <= MAX_LCS_CELLS
      ? lcsMiddle(oldMid, newMid)
      : [
          ...oldMid.map((text): RawDiffRow => ({ type: 'removed', text })),
          ...newMid.map((text): RawDiffRow => ({ type: 'added', text })),
        ];

  const raw: RawDiffRow[] = [
    ...oldLines.slice(0, prefix).map((text): RawDiffRow => ({ type: 'context', text })),
    ...middle,
    ...oldLines.slice(oldLines.length - suffix).map((text): RawDiffRow => ({ type: 'context', text })),
  ];

  if (!raw.some((row) => row.type !== 'context')) {
    return raw.map((row, index) => ({ ...row, id: `diff-${index}` }));
  }

  const keep = new Uint8Array(raw.length);
  const radius = Math.max(0, contextLines);
  raw.forEach((row, index) => {
    if (row.type === 'context') return;
    const start = Math.max(0, index - radius);
    const end = Math.min(raw.length - 1, index + radius);
    for (let j = start; j <= end; j += 1) keep[j] = 1;
  });

  const folded: RawDiffRow[] = [];
  for (let i = 0; i < raw.length;) {
    if (keep[i]) {
      folded.push(raw[i]);
      i += 1;
      continue;
    }
    let end = i;
    while (end < raw.length && !keep[end]) end += 1;
    folded.push({ type: 'fold', text: '', count: end - i });
    i = end;
  }

  return folded.map((row, index) => ({ ...row, id: `diff-${index}` }));
}
