import { describe, expect, it } from 'vitest';
import { computeClarifyScrollTarget } from './clarifyScroll';

describe('computeClarifyScrollTarget', () => {
  it('scrolls down to reveal an element below the viewport in normal flow', () => {
    // Element is below the target: desired top is smaller than current top.
    const target = computeClarifyScrollTarget({
      scrollTop: 100,
      delta: -150,
      reverse: false,
      scrollHeight: 1000,
      clientHeight: 200,
    });
    expect(target).toBe(250);
  });

  it('scrolls up to reveal an element above the viewport in normal flow', () => {
    const target = computeClarifyScrollTarget({
      scrollTop: 300,
      delta: 120,
      reverse: false,
      scrollHeight: 1000,
      clientHeight: 200,
    });
    expect(target).toBe(180);
  });

  it('uses a negative scroll range for column-reverse and handles both directions', () => {
    // Older element above the folded viewport: positive delta moves it down.
    const up = computeClarifyScrollTarget({
      scrollTop: -40,
      delta: 90,
      reverse: true,
      scrollHeight: 1000,
      clientHeight: 200,
    });
    expect(up).toBe(-130);

    // Newer element below the folded viewport: negative delta scrolls back toward 0.
    const down = computeClarifyScrollTarget({
      scrollTop: -400,
      delta: -120,
      reverse: true,
      scrollHeight: 1000,
      clientHeight: 200,
    });
    expect(down).toBe(-280);
  });

  it('clamps to each direction range', () => {
    expect(
      computeClarifyScrollTarget({
        scrollTop: 0,
        delta: 500,
        reverse: false,
        scrollHeight: 1000,
        clientHeight: 200,
      }),
    ).toBe(0);
    expect(
      computeClarifyScrollTarget({
        scrollTop: 700,
        delta: -500,
        reverse: false,
        scrollHeight: 1000,
        clientHeight: 200,
      }),
    ).toBe(800);
    expect(
      computeClarifyScrollTarget({
        scrollTop: -100,
        delta: 500,
        reverse: true,
        scrollHeight: 1000,
        clientHeight: 200,
      }),
    ).toBe(-600);
    expect(
      computeClarifyScrollTarget({
        scrollTop: -100,
        delta: -500,
        reverse: true,
        scrollHeight: 1000,
        clientHeight: 200,
      }),
    ).toBe(0);
  });
});
