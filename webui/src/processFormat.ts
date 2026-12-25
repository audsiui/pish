import { LOCALE } from './messages';
import { formatSubagentDuration } from './subagentFormat';

export function isProcessRunning(status: string): boolean {
  return status === 'running';
}

export function processStatusLabel(status: string): string {
  // Keep the known backend ProcessStatus values exhaustive with a Chinese fallback.
  switch (status) {
    case 'running':
      return '运行中';
    case 'exited':
      return '已退出';
    case 'killed':
      return '已终止';
    default:
      return '未知状态';
  }
}

export function processStatusColor(
  status: string,
  exitCode?: number | null,
): 'processing' | 'success' | 'error' | 'warning' | 'default' {
  if (status === 'running') return 'processing';
  if (status === 'killed') return 'warning';
  if (status === 'exited') {
    if (exitCode == null) return 'default';
    return exitCode === 0 ? 'success' : 'error';
  }
  return 'default';
}

export function processElapsedSeconds(startedAt: string, nowMs: number = Date.now()): number {
  const start = Date.parse(startedAt);
  if (!Number.isFinite(start)) return 0;
  return Math.max(0, (nowMs - start) / 1000);
}

export function formatProcessRunningTime(startedAt: string, nowMs?: number): string {
  return formatSubagentDuration(processElapsedSeconds(startedAt, nowMs));
}

export function formatProcessStartedAt(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return '';
  return date.toLocaleTimeString(LOCALE, {
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
  });
}
