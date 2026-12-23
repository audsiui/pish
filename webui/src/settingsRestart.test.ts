import { describe, expect, it } from 'vitest';
import {
  hasWebuiRestartKeys,
  isWebuiRestartKey,
  nextPendingWebuiRestart,
  reconnectProgressSpec,
  reconnectResult,
  restartBannerSpec,
  restartBusySpec,
  restartConfirmSpec,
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
    expect(isWebuiRestartKey('webui.port')).toBe(true);
    expect(isWebuiRestartKey('model')).toBe(false);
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

describe('restart coordination specs', () => {
  it('marks WebUI listener changes as manual and non-auto-reconnecting', () => {
    const withWebui = restartConfirmSpec({ unsavedCount: 2, webuiRestartPending: true });
    expect(withWebui).toEqual({
      unsavedCount: 2,
      dropsUnsaved: true,
      autoReconnect: false,
      manualAddressChange: true,
      busyCheck: true,
    });
    const clean = restartConfirmSpec({ unsavedCount: 0, webuiRestartPending: false });
    expect(clean).toEqual({
      unsavedCount: 0,
      dropsUnsaved: false,
      autoReconnect: true,
      manualAddressChange: false,
      busyCheck: true,
    });
  });

  it('selects banner and progress behavior from the action + WebUI flag', () => {
    expect(restartBannerSpec('manual', true)).toEqual({
      mode: 'manual',
      autoReconnect: false,
      manualAddressChange: true,
      busyProtected: true,
    });
    expect(restartBannerSpec('reconnect', true)).toMatchObject({
      mode: 'reconnect',
      autoReconnect: false,
      manualAddressChange: true,
    });
    expect(restartBannerSpec('reconnect', false)).toMatchObject({
      mode: 'reconnect',
      autoReconnect: true,
      manualAddressChange: false,
    });
    expect(restartBannerSpec(null, true)).toMatchObject({
      mode: 'idle',
      autoReconnect: false,
      manualAddressChange: true,
    });
    expect(restartBannerSpec(null, false)).toMatchObject({
      mode: 'idle',
      autoReconnect: true,
      manualAddressChange: false,
    });
    expect(reconnectProgressSpec(true)).toEqual({
      autoReconnect: false,
      manualAddressChange: true,
      timeoutManualRefresh: true,
    });
    expect(reconnectProgressSpec(false)).toEqual({
      autoReconnect: true,
      manualAddressChange: false,
      timeoutManualRefresh: true,
    });
  });

  it('returns structured busy guidance and reconnect results', () => {
    const busy = restartBusySpec('  running turn  ');
    expect(busy.hasDetail).toBe(true);
    expect(busy.detail).toBe('running turn');
    expect(busy.forceHint).toBe(true);
    expect(busy.message).toContain('running turn');
    const generic = restartBusySpec('');
    expect(generic.hasDetail).toBe(false);
    expect(generic.detail).toBeNull();
    expect(generic.forceHint).toBe(true);
    expect(generic.message.length).toBeGreaterThan(0);

    const applied = reconnectResult(snapshot(false));
    expect(applied.kind).toBe('applied');
    expect(applied.requiresAnotherRestart).toBe(false);
    expect(applied.autoReload).toBe(true);
    const pending = reconnectResult(snapshot(true));
    expect(pending.kind).toBe('pending');
    expect(pending.requiresAnotherRestart).toBe(true);
    expect(pending.autoReload).toBe(true);
  });
});
