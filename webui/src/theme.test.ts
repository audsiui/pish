import { describe, expect, it } from 'vitest';
import { buildThemeConfig } from './theme';

describe('buildThemeConfig', () => {
  it('controls motion through the reduceMotion flag and orders radii sanely', () => {
    expect(buildThemeConfig(false).token?.motion).toBe(true);
    expect(buildThemeConfig(false, true).token?.motion).toBe(false);
    expect(buildThemeConfig(true, true).token?.motion).toBe(false);
    expect(buildThemeConfig(false).token?.borderRadiusLG).toBeGreaterThan(
      buildThemeConfig(false).token?.borderRadius ?? 0,
    );
  });
});
