import type { SettingsSnapshot } from './types';

const WEBUI_RESTART_KEYS = [
  'webui.enabled',
  'webui.host',
  'webui.port',
  'webui.token',
] as const;

export type RestartAction = 'restart' | 'reconnect' | 'manual' | null;

export function isWebuiRestartKey(key: string): boolean {
  return (WEBUI_RESTART_KEYS as readonly string[]).includes(key);
}

export function hasWebuiRestartKeys(changes: Record<string, unknown>): boolean {
  return Object.keys(changes).some(isWebuiRestartKey);
}

/** Track whether the restart-required configuration still includes WebUI's
 * own listener/login settings. Later saves without WebUI keys must not clear
 * an earlier pending WebUI change; reverting everything clears it via the
 * snapshot's `restartRequired === false`. */
export function nextPendingWebuiRestart(
  previous: boolean,
  restartRequired: boolean,
  changes: Record<string, unknown>,
): boolean {
  if (!restartRequired) return false;
  return previous || hasWebuiRestartKeys(changes);
}

function webuiFieldSignature(snapshot: SettingsSnapshot): string {
  return WEBUI_RESTART_KEYS.map((key) => {
    const field = snapshot.fields.find((entry) => entry.key === key);
    if (!field) return '';
    return `${field.value}:${field.configured ? '1' : '0'}`;
  }).join('|');
}

/** Detect WebUI config changes made outside the settings form (for example
 * another tab or a manual config.json edit) by diffing snapshots. */
export function snapshotChangedWebuiRestartKeys(
  previous: SettingsSnapshot | null,
  next: SettingsSnapshot,
): boolean {
  if (!previous) return false;
  return webuiFieldSignature(previous) !== webuiFieldSignature(next);
}

export function restartConfirmContent(options: {
  unsavedCount: number;
  webuiRestartPending: boolean;
}): string {
  const prefix =
    options.unsavedCount > 0
      ? `当前还有 ${options.unsavedCount} 项修改未保存；重启后页面会重新读取已保存的配置，未保存的修改将丢弃。`
      : '';
  const reconnect = options.webuiRestartPending
    ? 'WebUI 配置变更：重启后需手动打开新地址/使用新 token 重新登录，页面不会自动重连。'
    : '重启会短暂断开 WebUI，页面会自动等待重连，登录状态保持不变。';
  return `${prefix}${reconnect}仅在空闲时可重启；如果有运行中的回合，会提示你稍后再试，不会强制打断。`;
}

export function restartBannerDescription(
  action: RestartAction,
  webuiRestartPending: boolean,
): string {
  if (action === 'manual') {
    return 'WebUI 配置变更将在 daemon 重启后生效：请手动打开新地址/使用新 token 重新登录，页面不会自动重连。';
  }
  if (action === 'reconnect') {
    return webuiRestartPending
      ? '正在重启 daemon；WebUI 配置变更后页面不会自动重连，请按新地址/新 token 手动访问或重新登录。'
      : '正在重启 daemon，页面会自动等待重连，登录状态保持不变。';
  }
  return webuiRestartPending
    ? 'WebUI 配置变更：重启后需手动打开新地址/使用新 token 重新登录，页面不会自动重连；有运行中的回合时不会强制重启。'
    : '重启会短暂断开 WebUI；未改动 WebUI 地址/端口/Token 时页面会自动等待重连，登录状态保持不变；有运行中的回合时不会强制重启。';
}

export function reconnectProgressDescription(webuiRestartPending: boolean): string {
  return webuiRestartPending
    ? 'WebUI 配置变更将在重启后生效：请按新配置的地址/端口访问，并使用新 token 重新登录；当前页面不会自动重连。'
    : '连接恢复后会自动刷新设置并解除重启提示，超时未恢复时请手动刷新页面。';
}

export const WEBUI_RESTART_MANUAL_MESSAGE =
  'WebUI 配置变更将在 daemon 重启后生效：请按新配置的地址/端口打开页面，并使用新 token 重新登录；当前页面不会自动重连。若关闭了 WebUI，请通过 CLI 或重新编辑配置再开启。';

export const RESTART_TIMEOUT_MESSAGE =
  '等待 daemon 重启超时，请稍后手动刷新页面；若修改了 WebUI 地址、端口或 Token，请按新配置访问并重新登录。';

export function restartBusyMessage(backendMessage?: string): string {
  const suffix = '如需强制重启，请前往“运行与维护”勾选强制。';
  const detail = backendMessage?.trim();
  return detail ? `${detail} ${suffix}` : `当前无法重启 daemon，请稍后再试；${suffix}`;
}

export function reconnectResult(snapshot: SettingsSnapshot): {
  kind: 'applied' | 'pending';
  message: string;
} {
  return snapshot.restartRequired
    ? {
        kind: 'pending',
        message: 'daemon 已重新连接，但还有新的待生效配置；请重启 daemon 后再试',
      }
    : { kind: 'applied', message: 'daemon 已重新连接，配置已生效' };
}
