import { describe, expect, it } from 'vitest';
import { formatCompactTokens, formatCost } from './format';

describe('formatCost', () => {
  it('formats zero, non-finite, sub-dollar and dollar-plus values with appropriate precision', () => {
    expect(formatCost(0)).toBe('$0.00');
    expect(formatCost(Number.NaN)).toBe('$0.00');
    expect(formatCost(Number.POSITIVE_INFINITY)).toBe('$0.00');
    expect(formatCost(0.0421)).toBe('$0.0421');
    expect(formatCost(0.00004)).toBe('$0.0000');
    expect(formatCost(38.42)).toBe('$38.42');
    expect(formatCost(1.2)).toBe('$1.20');
  });
});

describe('formatCompactTokens', () => {
  it('keeps one decimal for >=10M and up to two trimmed decimals below 10M', () => {
    expect(formatCompactTokens(13_260_000)).toBe('13.3M');
    expect(formatCompactTokens(1_234_000)).toBe('1.23M');
    expect(formatCompactTokens(2_500_000)).toBe('2.5M');
    expect(formatCompactTokens(3_000_000)).toBe('3M');
    expect(formatCompactTokens(12_500)).toBe('12.5K');
    expect(formatCompactTokens(0)).toBe('0');
  });
});
