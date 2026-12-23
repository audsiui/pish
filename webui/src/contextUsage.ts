import { LOCALE } from './messages';
import type { ContextUsageInfo } from './types';

export type ContextUsageLevel = 'normal' | 'warning' | 'danger';

export interface ContextUsageView {
  used: number;
  limit: number;
  /** Rounded percentage for labels and ARIA. */
  percent: number;
  /** Unrounded 0-100 value used for bar widths. */
  fillPercent: number;
  threshold: number;
  thresholdPercent: number;
  reserved: number;
  usable: number;
  remaining: number;
  remainingToThreshold: number;
  approximate: boolean;
  sourceLabel: string;
  level: ContextUsageLevel;
}

export function contextUsageView(
  info: ContextUsageInfo | null | undefined,
): ContextUsageView | null {
  if (!info || !Number.isFinite(info.contextWindow) || info.contextWindow <= 0) {
    return null;
  }
  const limit = info.contextWindow;
  const rawUsed = Number.isFinite(info.usedTokens) ? Math.max(0, info.usedTokens) : 0;
  const used = Math.min(rawUsed, limit);
  const rawThreshold = Number.isFinite(info.compressionThreshold)
    ? Math.max(0, info.compressionThreshold)
    : 0;
  const threshold = Math.min(rawThreshold, limit);
  const reserved = Number.isFinite(info.reservedOutputTokens)
    ? Math.max(0, info.reservedOutputTokens)
    : 0;
  const usable = Math.max(1, limit - reserved);
  const rawPercent = Math.min(100, Math.max(0, (rawUsed / limit) * 100));
  const percent = Math.min(100, Math.round(rawPercent));
  const thresholdPercent =
    threshold > 0 ? Math.min(100, Math.max(0, (threshold / limit) * 100)) : 0;
  // Keep the color band aligned with the real compaction trigger: crossing the
  // threshold means the next model round will compact; crossing the usable
  // window (window minus output reserve) is the hard limit.
  const level: ContextUsageLevel =
    rawUsed >= usable ? 'danger' : threshold > 0 && rawUsed >= threshold ? 'warning' : 'normal';
  const approximate = info.source !== 'provider';
  const sourceLabel =
    info.source === 'provider'
      ? '基于上次模型响应的精确用量'
      : info.source === 'provider_delta'
        ? '上次模型响应 + 之后新增内容的估算'
        : '本地估算，等待模型响应后校准';
  return {
    used,
    limit,
    percent,
    fillPercent: rawPercent,
    threshold,
    thresholdPercent,
    reserved,
    usable,
    remaining: Math.max(0, limit - rawUsed),
    remainingToThreshold: Math.max(0, threshold - rawUsed),
    approximate,
    sourceLabel,
    level,
  };
}

export function contextUsageAriaLabel(view: ContextUsageView): string {
  const approx = view.approximate ? '约 ' : '';
  return `上下文占用 ${approx}${view.percent}%，已用 ${view.used.toLocaleString(LOCALE)} / ${view.limit.toLocaleString(LOCALE)} tokens`;
}
