import type { ReactNode } from 'react';
import {
  CheckCircleOutlined,
  ClockCircleOutlined,
  CloseCircleOutlined,
  PauseCircleOutlined,
} from '@ant-design/icons';
import { LOCALE } from './messages';
import { formatSubagentDuration } from './subagentFormat';
import type { CronRunInfo } from './types';

export function jobStatusColor(state: string): string {
  switch (state) {
    case 'scheduled':
      return 'default';
    case 'paused':
      return 'warning';
    case 'completed':
      return 'success';
    case 'error':
      return 'error';
    default:
      return 'default';
  }
}

export function runStatusColor(status: string): string {
  switch (status) {
    case 'completed':
      return 'success';
    case 'running':
    case 'claimed':
      return 'processing';
    case 'failed':
    case 'interrupted':
      return 'error';
    case 'unknown':
    case 'cancelled':
    case 'missed':
      return 'warning';
    default:
      return 'default';
  }
}

export function deliveryColor(outcome?: string | null): string {
  switch (outcome) {
    case 'delivered':
      return 'success';
    case 'failed':
      return 'error';
    case 'skipped':
      return 'warning';
    default:
      return 'default';
  }
}

export function runStatusIcon(status: string): ReactNode {
  switch (status) {
    case 'completed':
      return <CheckCircleOutlined />;
    case 'running':
    case 'claimed':
      return <ClockCircleOutlined />;
    case 'failed':
    case 'interrupted':
    case 'unknown':
      return <CloseCircleOutlined />;
    case 'cancelled':
    case 'missed':
      return <PauseCircleOutlined />;
    default:
      return <ClockCircleOutlined />;
  }
}

export function jobStateLabel(state: string): string {
  switch (state) {
    case 'scheduled':
      return '定时中';
    case 'paused':
      return '已暂停';
    case 'completed':
      return '已完成';
    case 'error':
      return '异常';
    default:
      return '未知状态';
  }
}

export function runStatusLabel(status: string): string {
  switch (status) {
    case 'claimed':
      return '已认领';
    case 'running':
      return '运行中';
    case 'completed':
      return '成功';
    case 'failed':
      return '失败';
    case 'interrupted':
      return '已中断';
    case 'cancelled':
      return '已取消';
    case 'missed':
      return '已错过';
    case 'unknown':
      return '未知';
    default:
      return '未知';
  }
}

export function deliveryLabel(outcome?: string | null): string {
  if (!outcome) return '—';
  switch (outcome) {
    case 'delivered':
      return '已投递';
    case 'skipped':
      return '已跳过';
    case 'failed':
      return '投递失败';
    case 'cancelled':
      return '已取消';
    case 'local':
      return '本地';
    default:
      return '未知';
  }
}

export function deliveryTargetLabel(deliver: string): string {
  switch (deliver) {
    case 'webui':
      return 'WebUI 收件箱';
    case 'telegram':
      return 'Telegram';
    case 'local':
      return '本地';
    default:
      return '其他渠道';
  }
}

export function runSourceLabel(source: string): string {
  switch (source) {
    case 'tick':
      return '定时触发';
    case 'webui':
      return '手动运行';
    case 'tool':
      return '工具触发';
    case 'manual':
      return '手动运行';
    default:
      return '其他来源';
  }
}

export function formatTime(iso?: string | null): string {
  if (!iso) return '—';
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  return date.toLocaleString(LOCALE, { hour12: false });
}

export function formatShortTime(iso?: string | null): string {
  if (!iso) return '—';
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  const now = new Date();
  const hhmm = `${String(date.getHours()).padStart(2, '0')}:${String(date.getMinutes()).padStart(2, '0')}`;
  const startOfDay = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
  const dayDiff = Math.floor((new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime() - startOfDay) / 86_400_000);
  if (dayDiff === 0) return `今天 ${hhmm}`;
  if (dayDiff === 1) return `明天 ${hhmm}`;
  if (date.getFullYear() === now.getFullYear()) return `${date.getMonth() + 1}/${date.getDate()} ${hhmm}`;
  return `${date.getFullYear()}/${date.getMonth() + 1}/${date.getDate()}`;
}

export function runDuration(run: CronRunInfo, nowMs = Date.now()): string {
  const start = run.startedAt ?? run.claimedAt;
  if (!start) return '';
  const live = (run.status === 'running' || run.status === 'claimed') && !run.finishedAt;
  const startMs = new Date(start).getTime();
  const endMs = run.finishedAt ? new Date(run.finishedAt).getTime() : live ? nowMs : NaN;
  if (!Number.isFinite(startMs) || !Number.isFinite(endMs)) return '';
  const ms = endMs - startMs;
  if (ms < 0) return '';
  if (!live && ms < 1000) return `${ms} ms`;
  return formatSubagentDuration(ms / 1000);
}
