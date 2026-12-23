import { afterEach, describe, expect, it } from 'vitest';
import {
  getRestartState,
  isRestartInProgress,
  resetRestartState,
  setWebuiPending,
  subscribeRestartState,
  trySetRestartAction,
} from './restartStore';

afterEach(() => {
  resetRestartState();
  setWebuiPending(false);
});

describe('shared restart coordination', () => {
  it('lets only the acquiring owner clear an in-flight action', () => {
    expect(trySetRestartAction('restart', 'config')).toBe(true);
    expect(getRestartState()).toMatchObject({ action: 'restart', owner: 'config' });
    // Runtime cannot start a parallel operation or release Config's lock.
    expect(trySetRestartAction('restart', 'runtime')).toBe(false);
    expect(trySetRestartAction(null, 'runtime')).toBe(false);
    expect(getRestartState().action).toBe('restart');
    // The initiator can transition its own state and clear it.
    expect(trySetRestartAction('reconnect', 'config')).toBe(true);
    expect(getRestartState()).toMatchObject({ action: 'reconnect', owner: 'config' });
    expect(trySetRestartAction(null, 'config')).toBe(true);
    expect(getRestartState()).toMatchObject({ action: null, owner: null });
  });

  it('does not treat the terminal manual notice as an in-flight lock', () => {
    expect(trySetRestartAction('manual', 'runtime')).toBe(true);
    expect(isRestartInProgress(getRestartState().action)).toBe(false);
    expect(isRestartInProgress('restart')).toBe(true);
    expect(isRestartInProgress('reconnect')).toBe(true);
    expect(isRestartInProgress(null)).toBe(false);
    // Another view may start a fresh attempt from the manual notice.
    expect(trySetRestartAction('restart', 'config')).toBe(true);
    expect(getRestartState()).toMatchObject({ action: 'restart', owner: 'config' });
    expect(trySetRestartAction(null, 'runtime')).toBe(false);
  });

  it('notifies subscribers only on real changes and resets cleanly', () => {
    let notifications = 0;
    const unsubscribe = subscribeRestartState(() => {
      notifications += 1;
    });
    trySetRestartAction('restart', 'runtime');
    trySetRestartAction('restart', 'runtime');
    setWebuiPending(true);
    expect(notifications).toBe(2);
    expect(getRestartState()).toMatchObject({ action: 'restart', webuiPending: true });
    resetRestartState();
    expect(getRestartState()).toEqual({ action: null, owner: null, webuiPending: false });
    expect(notifications).toBe(3);
    resetRestartState();
    expect(notifications).toBe(3);
    unsubscribe();
  });
});
