import type { ReasoningLevel } from './types';

export const AVAILABLE_MODELS = [
  'deepseek-chat',
  'deepseek-reasoner',
  'claude-sonnet-4',
  'gpt-5',
];

export const REASONING_OPTIONS: { value: ReasoningLevel; label: string }[] = [
  { value: 'low', label: '低 · low' },
  { value: 'medium', label: '中 · medium' },
  { value: 'high', label: '高 · high' },
  { value: 'xhigh', label: '很高 · xhigh' },
  { value: 'max', label: '最大 · max' },
];

export const REASONING_FALLBACK_LABELS: Record<string, string> = {
  auto: '跟随模型默认 · auto',
  none: '关闭 · none',
  minimal: '极低 · minimal',
};
