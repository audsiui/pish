import { formatSubagentDuration } from './subagentFormat';

export function isProcessRunning(status: string): boolean {
  return status === 'running';
}

export function processStatusLabel(status: string): string {
  switch (status) {
    case 'running':
      return '运行中';
    case 'exited':
      return '已退出';
    case 'killed':
      return '已终止';
    default:
      return status || '未知';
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

export function processElapsedSeconds(startedAt: string): number {
  const start = Date.parse(startedAt);
  if (!Number.isFinite(start)) return 0;
  return Math.max(0, (Date.now() - start) / 1000);
}

export function formatProcessRunningTime(startedAt: string): string {
  return formatSubagentDuration(processElapsedSeconds(startedAt));
}

export function formatProcessStartedAt(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return '';
  return date.toLocaleTimeString('zh-CN', {
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
  });
}
