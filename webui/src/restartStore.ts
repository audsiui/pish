import { useSyncExternalStore } from 'react';
import type { RestartAction } from './settingsRestart';

export type RestartOwner = 'config' | 'runtime';

/**
 * Shared daemon restart state so Config and Runtime views stay in sync about
 * in-flight restarts and pending WebUI listener changes. `owner` records which
 * view acquired the in-flight action so only that initiator can clear it; a
 * second view must not release another view's lock or start a parallel restart.
 */
export interface SharedRestartState {
  action: RestartAction;
  owner: RestartOwner | null;
  webuiPending: boolean;
}

const INITIAL: SharedRestartState = { action: null, owner: null, webuiPending: false };
let state: SharedRestartState = INITIAL;
const listeners = new Set<() => void>();

function emit(): void {
  for (const listener of [...listeners]) listener();
}

export function getRestartState(): SharedRestartState {
  return state;
}

export function subscribeRestartState(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** True while an actual restart/update/reconnect is still in flight. */
export function isRestartInProgress(action: RestartAction): boolean {
  return action === 'restart' || action === 'reconnect';
}

/**
 * Acquire or update the shared action for `owner`; returns false when another
 * owner holds an in-flight lock. `manual` is a terminal notice (WebUI config
 * changed) and may be replaced by a new attempt from either view, while a
 * `null` clear only succeeds for the owner that currently holds the action.
 */
export function trySetRestartAction(next: RestartAction, owner: RestartOwner): boolean {
  if (next === null) {
    if (state.action === null) return true;
    if (state.owner !== owner) return false;
    state = { ...state, action: null, owner: null };
    emit();
    return true;
  }
  if (state.action !== null && state.action !== 'manual' && state.owner !== owner) {
    return false;
  }
  if (state.action === next && state.owner === owner) return true;
  state = { ...state, action: next, owner };
  emit();
  return true;
}

export function setWebuiPending(pending: boolean): void {
  if (state.webuiPending === pending) return;
  state = { ...state, webuiPending: pending };
  emit();
}

export function resetRestartState(): void {
  if (state.action === null && !state.webuiPending) return;
  state = INITIAL;
  emit();
}

export function useRestartState(): SharedRestartState {
  return useSyncExternalStore(subscribeRestartState, getRestartState, getRestartState);
}
