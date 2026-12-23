import type { ReasoningLevel } from './types';

export const REASONING_OPTIONS: { value: ReasoningLevel; label: string }[] = [
  { value: 'low', label: '低' },
  { value: 'medium', label: '中' },
  { value: 'high', label: '高' },
  { value: 'xhigh', label: '很高' },
  { value: 'max', label: '最大' },
];

export const REASONING_FALLBACK_LABELS: Record<string, string> = {
  auto: '跟随模型默认',
  none: '关闭',
  minimal: '极低',
};

/** Window event used to reveal a search-hit message that is behind the bubble window. */
export const REVEAL_MESSAGE_EVENT = 'pish:reveal-message';

/** Shared list pagination sizes across conversations, history and cron. */
export const PAGE_SIZE = {
  conversations: 30,
  history: 20,
  search: 20,
  subagents: 50,
  notifications: 50,
  cronRuns: 50,
  cronRunHistory: 50,
} as const;
