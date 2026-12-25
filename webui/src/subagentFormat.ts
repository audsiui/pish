import { subagentExitReasonLabel } from './messages';
import type { SubagentInfo } from './types';

export function isSubagentActive(status: string): boolean {
  return status === 'running' || status === 'stopping';
}

export function subagentStatusLabel(status: string): string {
  switch (status) {
    case 'running':
      return '运行中';
    case 'stopping':
      return '停止中';
    case 'completed':
      return '已完成';
    case 'failed':
      return '失败';
    case 'interrupted':
      return '已中断';
    case 'timeout':
      return '超时';
    case 'unknown':
      return '未知';
    default:
      return '未知';
  }
}

export function subagentStatusColor(
  status: string,
): 'processing' | 'success' | 'error' | 'warning' | 'default' {
  if (status === 'running') return 'processing';
  if (status === 'completed') return 'success';
  if (status === 'failed') return 'error';
  if (status === 'stopping' || status === 'interrupted' || status === 'timeout') return 'warning';
  return 'default';
}

export function formatSubagentDuration(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return '0.0 秒';
  if (seconds < 60) return `${seconds.toFixed(1)} 秒`;
  const total = Math.floor(seconds);
  const minutes = Math.floor(total / 60);
  const remainder = total % 60;
  if (minutes >= 60) {
    const hours = Math.floor(minutes / 60);
    return `${hours} 小时 ${minutes % 60} 分`;
  }
  return `${minutes} 分 ${remainder} 秒`;
}

export function oneLineText(text: string, max = 180): string {
  const cleaned = text.replace(/\s+/g, ' ').trim();
  if (cleaned.length <= max) return cleaned;
  return `${cleaned.slice(0, max)}…`;
}

export function subagentActivity(subagent: SubagentInfo): string {
  const live = subagent.live;
  if (live) {
    if (live.lastTool) {
      return live.lastToolPreview
        ? `${live.lastTool} · ${live.lastToolPreview}`
        : live.lastTool;
    }
    if (live.lastText.trim()) return oneLineText(live.lastText);
    if (live.iteration > 0) {
      return live.maxIterations > 0
        ? `第 ${live.iteration}/${live.maxIterations} 轮`
        : `第 ${live.iteration} 轮`;
    }
    return subagentStatusLabel(subagent.status);
  }
  const result = subagent.result;
  if (result) {
    if (result.error?.trim()) return oneLineText(result.error);
    if (result.summary?.trim()) return oneLineText(result.summary);
    return `退出原因：${subagentExitReasonLabel(result.exitReason)}`;
  }
  if (subagent.status === 'running') return '正在启动…';
  if (subagent.status === 'stopping') return '正在停止…';
  return subagentStatusLabel(subagent.status);
}
