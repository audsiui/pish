import { describe, expect, it } from 'vitest';
import {
  RESTART_TIMEOUT_MESSAGE,
  WEBUI_RESTART_MANUAL_MESSAGE,
  hasWebuiRestartKeys,
  nextPendingWebuiRestart,
  reconnectProgressDescription,
  reconnectResult,
  restartBannerDescription,
  restartBusyMessage,
  restartConfirmContent,
  snapshotChangedWebuiRestartKeys,
} from './settingsRestart';
import type { SettingsField, SettingsSnapshot } from './types';

function field(key: string, value: string, configured = true): SettingsField {
  return {
    configured,
    description: '',
    envOverridden: false,
    group: 'webui',
    key,
    kind: 'text',
    label: key,
    nullable: false,
    restartRequired: true,
    secret: false,
    value,
  };
}

function snapshot(restartRequired: boolean, fields: SettingsField[] = []): SettingsSnapshot {
  return {
    configPath: 'C:/pish/config.json',
    fields,
    groups: [],
    restartRequired,
    unusedKeys: [],
  };
}

describe('webui restart pending tracking', () => {
  it('recognizes WebUI own configuration keys', () => {
    expect(hasWebuiRestartKeys({ 'webui.port': 9000 })).toBe(true);
    expect(hasWebuiRestartKeys({ 'webui.token': 'secret' })).toBe(true);
    expect(hasWebuiRestartKeys({ model: 'other', 'webui.enabled': true })).toBe(true);
    expect(hasWebuiRestartKeys({ model: 'other' })).toBe(false);
  });

  it('keeps a pending WebUI change across later non-WebUI saves', () => {
    expect(nextPendingWebuiRestart(false, true, { 'webui.port': 9000 })).toBe(true);
    expect(nextPendingWebuiRestart(true, true, { model: 'other' })).toBe(true);
    expect(nextPendingWebuiRestart(false, true, { model: 'other' })).toBe(false);
    expect(nextPendingWebuiRestart(true, false, { model: 'other' })).toBe(false);
  });

  it('detects external WebUI snapshot changes including secret configuration', () => {
    const base = snapshot(true, [
      field('webui.enabled', 'true'),
      field('webui.host', '127.0.0.1'),
      field('webui.port', '8787'),
      field('webui.token', '', false),
    ]);
    const portChanged = snapshot(true, [
      field('webui.enabled', 'true'),
      field('webui.host', '127.0.0.1'),
      field('webui.port', '9000'),
      field('webui.token', '', false),
    ]);
    const tokenConfigured = snapshot(true, [
      field('webui.enabled', 'true'),
      field('webui.host', '127.0.0.1'),
      field('webui.port', '8787'),
      field('webui.token', '', true),
    ]);
    expect(snapshotChangedWebuiRestartKeys(null, portChanged)).toBe(false);
    expect(snapshotChangedWebuiRestartKeys(base, base)).toBe(false);
    expect(snapshotChangedWebuiRestartKeys(base, portChanged)).toBe(true);
    expect(snapshotChangedWebuiRestartKeys(base, tokenConfigured)).toBe(true);
  });
});

describe('restart copy', () => {
  it('does not promise auto reconnect when WebUI config changed', () => {
    const withWebui = restartConfirmContent({ unsavedCount: 2, webuiRestartPending: true });
    expect(withWebui).toContain('当前还有 2 项修改未保存');
    expect(withWebui).toContain('WebUI 配置变更');
    expect(withWebui).toContain('页面不会自动重连');
    expect(withWebui).not.toContain('登录状态保持不变');

    const normal = restartConfirmContent({ unsavedCount: 0, webuiRestartPending: false });
    expect(normal).toContain('自动等待重连');
    expect(normal).toContain('登录状态保持不变');

    expect(restartBannerDescription('manual', true)).toContain('手动');
    expect(restartBannerDescription('manual', true)).toContain('不会自动重连');
    expect(restartBannerDescription('reconnect', true)).toContain('不会自动重连');
    expect(restartBannerDescription('reconnect', false)).toContain('自动等待重连');
    expect(restartBannerDescription(null, true)).toContain('不会自动重连');
    expect(restartBannerDescription(null, true)).not.toContain('登录状态保持不变');
    expect(reconnectProgressDescription(true)).toContain('重新登录');
  });

  it('explains WebUI changes in manual and timeout guidance', () => {
    expect(WEBUI_RESTART_MANUAL_MESSAGE).toContain('新 token');
    expect(WEBUI_RESTART_MANUAL_MESSAGE).toContain('不会自动重连');
    expect(RESTART_TIMEOUT_MESSAGE).toContain('WebUI 地址、端口或 Token');
  });

  it('gives actionable busy guidance for quick restart', () => {
    expect(restartBusyMessage('有 1 个会话正在运行')).toContain('运行与维护');
    expect(restartBusyMessage('有 1 个会话正在运行')).toContain('勾选强制');
    expect(restartBusyMessage()).toContain('勾选强制');
  });

  it('only reports success once restartRequired is cleared', () => {
    expect(reconnectResult(snapshot(false)).kind).toBe('applied');
    const pending = reconnectResult(snapshot(true));
    expect(pending.kind).toBe('pending');
    expect(pending.message).toContain('还有新的待生效配置');
  });
});
