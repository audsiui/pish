import { LOCALE } from './messages';

const numberFormatter = new Intl.NumberFormat(LOCALE);

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export function formatTokens(value: number): string {
  return numberFormatter.format(value);
}

export function formatCost(usd: number): string {
  if (!Number.isFinite(usd) || usd === 0) return '$0.00';
  if (Math.abs(usd) < 1) return `$${usd.toFixed(4)}`;
  return `$${usd.toFixed(2)}`;
}

export function cacheHitRate(cachedTokens: number, promptTokens: number): number {
  if (
    !Number.isFinite(cachedTokens) ||
    !Number.isFinite(promptTokens) ||
    promptTokens <= 0
  ) {
    return 0;
  }
  return Math.min(100, Math.max(0, (Math.min(cachedTokens, promptTokens) / promptTokens) * 100));
}

export function formatCacheHitRate(cachedTokens: number, promptTokens: number): string {
  const rate = cacheHitRate(cachedTokens, promptTokens);
  if (rate === 0) return '0%';
  if (rate === 100) return '100%';
  return `${rate.toFixed(1)}%`;
}

export function formatDurationMs(ms: number): string {
  return `${Math.max(0.1, ms / 1000).toFixed(1)} 秒`;
}

export function formatCompactTokens(value: number): string {
  if (!Number.isFinite(value) || value <= 0) return '0';
  if (value >= 1_000_000) {
    const scaled = value / 1_000_000;
    return `${Number(scaled.toFixed(scaled >= 10 ? 1 : 2))}M`;
  }
  if (value >= 1_000) {
    const scaled = value / 1_000;
    return `${scaled >= 100 ? Math.round(scaled) : Number(scaled.toFixed(1))}K`;
  }
  return String(Math.round(value));
}

export function formatRelativeTime(iso: string): string {
  const date = new Date(iso);
  const now = new Date();
  const diff = now.getTime() - date.getTime();
  if (Number.isNaN(diff)) return '';
  if (diff < 60_000) return '刚刚';
  if (diff < 3_600_000) return `${Math.floor(diff / 60_000)} 分钟前`;
  const sameDay =
    date.getFullYear() === now.getFullYear() &&
    date.getMonth() === now.getMonth() &&
    date.getDate() === now.getDate();
  if (sameDay) {
    return date.toLocaleTimeString(LOCALE, { hour: '2-digit', minute: '2-digit' });
  }
  if (diff < 48 * 3_600_000) return '昨天';
  return date.toLocaleDateString(LOCALE, { month: 'numeric', day: 'numeric' });
}

export function formatDateTime(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  return date.toLocaleString(LOCALE, {
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
    hour12: false,
  });
}
