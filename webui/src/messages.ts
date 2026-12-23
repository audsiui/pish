/**
 * Shared UI copy and locale helpers. Keep user-facing terminology centralized
 * here so components do not drift back to raw English tokens or mixed wording.
 */
export const LOCALE = 'zh-CN';

export const UI_TEXT = {
  retry: '重试',
  refresh: '刷新',
  reload: '重新加载',
  cancel: '取消',
  loading: '正在加载…',
  empty: '暂无内容',
} as const;

export const TERMS = {
  cron: '计划任务',
  backgroundTerminal: '后台终端',
} as const;

const ROLE_LABELS: Record<string, string> = {
  user: '用户',
  assistant: '助手',
  system: '系统',
  tool: '工具',
};

export function roleLabel(role: string): string {
  const key = role.trim().toLowerCase();
  return ROLE_LABELS[key] ?? (role.trim() || '未知');
}

const RETRY_REASON_LABELS: Record<string, string> = {
  rate_limited: '触发限流',
  server_error: '服务端错误',
  timeout: '响应超时',
  transport: '网络异常',
  stream_error: '流中断',
  stream_failed_after_output: '输出中断',
  api_error: '请求失败',
  empty_response: '空回复',
  truncated: '回复被截断',
  context_overflow: '上下文溢出',
  content_filter: '内容被过滤',
  invalid_tool_calls: '工具调用无效',
};

export function retryReasonLabel(reason: string): string {
  return RETRY_REASON_LABELS[reason] ?? '未知原因';
}

const EXIT_REASON_LABELS: Record<string, string> = {
  completed: '正常完成',
  interrupted: '被中断',
  failed: '执行失败',
  error: '执行出错',
  max_iterations: '达到最大轮数',
  empty_response: '空回复',
  truncated: '回复被截断',
  content_filter: '内容被过滤',
  context_overflow: '上下文溢出',
  invalid_tool_calls: '工具调用无效',
  lease_lost: '会话租约丢失',
  lease_busy: '会话正忙',
  inactivity_timeout: '长时间无响应',
  timeout: '执行超时',
  cancelled: '已取消',
  steered: '被新消息接管',
  unknown: '未知原因',
};

export function subagentExitReasonLabel(reason: string): string {
  return EXIT_REASON_LABELS[reason] ?? '未知原因';
}

const SETTINGS_OPTION_LABELS: Record<string, string> = {
  auto: '跟随默认',
  none: '关闭',
  minimal: '极低',
  low: '低',
  medium: '中',
  high: '高',
  xhigh: '很高',
  max: '最大',
};

/** Map config enum tokens to Chinese labels; unknown values stay verbatim. */
export function settingsOptionLabel(option: string): string {
  return SETTINGS_OPTION_LABELS[option] ?? option;
}

const NOTIFICATION_KIND_LABELS: Record<string, string> = {
  cron_failure: '计划任务失败',
  cron_result: '计划任务结果',
  cron_success: '计划任务结果',
};

export function notificationKindLabel(kind: string): string {
  if (kind === 'cron_failure' || kind.startsWith('cron_failure')) {
    return NOTIFICATION_KIND_LABELS.cron_failure!;
  }
  if (kind.startsWith('cron_')) {
    return NOTIFICATION_KIND_LABELS.cron_result!;
  }
  return NOTIFICATION_KIND_LABELS[kind] ?? '系统通知';
}
