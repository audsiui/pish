import type { ReasoningLevel } from './types';

export const AVAILABLE_MODELS = [
  'deepseek-chat',
  'deepseek-reasoner',
  'claude-sonnet-4',
  'gpt-5',
];

export const REASONING_OPTIONS: { value: ReasoningLevel; label: string }[] = [
  { value: 'auto', label: '自动（跟随模型默认）' },
  { value: 'none', label: '关闭' },
  { value: 'minimal', label: '极低' },
  { value: 'low', label: '低' },
  { value: 'medium', label: '中' },
  { value: 'high', label: '高' },
  { value: 'xhigh', label: '很高' },
  { value: 'max', label: '最高' },
];
