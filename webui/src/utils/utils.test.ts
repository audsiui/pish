import { afterEach, describe, expect, it, vi } from 'vitest';
import { clientId, sleep } from './async';
import { deepEqual } from './compare';
import { describeError, isNotFoundError, prefixedError } from './errors';
import { mergeNewerItems, mergeOlderMessages } from './messages';

afterEach(() => {
  vi.useRealTimers();
});

describe('deepEqual', () => {
  it('compares primitives, arrays, objects and undefined keys', () => {
    expect(deepEqual(1, 1)).toBe(true);
    expect(deepEqual(NaN, NaN)).toBe(true);
    expect(deepEqual(null, null)).toBe(true);
    expect(deepEqual(null, {})).toBe(false);
    expect(deepEqual('1', 1)).toBe(false);
    expect(deepEqual([1, [2, { a: 3 }]], [1, [2, { a: 3 }]])).toBe(true);
    expect(deepEqual([1, 2], [1, 2, 3])).toBe(false);
    expect(deepEqual({ a: 1, b: 2 }, { a: 1, b: 2 })).toBe(true);
    expect(deepEqual({ a: 1, b: undefined }, { a: 1 })).toBe(true);
    expect(deepEqual({ a: 1, b: 2 }, { a: 1, b: 3 })).toBe(false);
    expect(deepEqual({ a: 1 }, { a: 1, b: 2 })).toBe(false);
    expect(deepEqual({ a: { b: [1] } }, { a: { b: [1] } })).toBe(true);
  });
});

describe('error helpers', () => {
  it('describes errors and recognizes not_found codes', () => {
    expect(describeError(new Error('boom'))).toBe('boom');
    expect(describeError('text')).toBe('text');
    expect(describeError('')).toBe('');
    expect(describeError({ code: 'x' }, 'fallback')).toBe('fallback');
    expect(describeError(null, 'fallback')).toBe('fallback');
    expect(isNotFoundError({ code: 'not_found' })).toBe(true);
    expect(isNotFoundError(new Error('nope'))).toBe(false);
    expect(isNotFoundError(null)).toBe(false);
    expect(isNotFoundError('not_found')).toBe(false);
    expect(prefixedError('保存失败', new Error('disk'))).toBe('保存失败：disk');
    expect(prefixedError('保存失败', undefined, '未知错误')).toBe('保存失败：未知错误');
  });
});

describe('message merge helpers', () => {
  it('prepends older messages without duplicating ids', () => {
    const existing = [{ id: 'm2' }, { id: 'm3' }];
    const older = [{ id: 'm1' }, { id: 'm2' }];
    expect(mergeOlderMessages(existing, older).map((item) => item.id)).toEqual([
      'm1',
      'm2',
      'm3',
    ]);
  });

  it('appends newer items while skipping duplicate ids', () => {
    const existing = [{ id: 'm1' }, { id: 'm2' }];
    const incoming = [{ id: 'm2' }, { id: 'm3' }];
    expect(mergeNewerItems(existing, incoming).map((item) => item.id)).toEqual([
      'm1',
      'm2',
      'm3',
    ]);
  });
});

describe('async helpers', () => {
  it('sleeps using standard Promise semantics with fake timers', async () => {
    vi.useFakeTimers();
    let resolved = false;
    const pending = sleep(250).then(() => {
      resolved = true;
    });
    await vi.advanceTimersByTimeAsync(249);
    expect(resolved).toBe(false);
    await vi.advanceTimersByTimeAsync(1);
    await pending;
    expect(resolved).toBe(true);
  });

  it('generates non-empty client ids', () => {
    const first = clientId();
    const second = clientId();
    expect(typeof first).toBe('string');
    expect(first.length).toBeGreaterThan(0);
    expect(second).not.toBe(first);
  });
});
