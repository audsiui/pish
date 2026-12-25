import { theme as antdTheme } from 'antd';
import type { ThemeConfig } from 'antd';

export type ThemeMode = 'light' | 'dark' | 'system';

export const THEME_STORAGE_KEY = 'pish-theme';

const FONT_FAMILY =
  '-apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", "Hiragino Sans GB", "Microsoft YaHei", sans-serif';

interface ThemePalette {
  appBg: string;
  chatBg: string;
  sidebarBg: string;
  surface: string;
  surface2: string;
  surface3: string;
  surfaceSoft: string;
  text: string;
  textSecondary: string;
  textTertiary: string;
  border: string;
  borderStrong: string;
  accent: string;
  accentText: string;
  accentSolid: string;
  focusRing: string;
  accentSoft: string;
  accentSofter: string;
  bubbleUserBg: string;
  bubbleUserText: string;
  bubbleShadow: string;
  codeBg: string;
  codeText: string;
  codeHead: string;
  codeMuted: string;
  success: string;
  successSoft: string;
  warning: string;
  warningSoft: string;
  danger: string;
  dangerSoft: string;
  tagSuccessText: string;
  tagSuccessBg: string;
  tagWarningText: string;
  tagWarningBg: string;
  tagErrorText: string;
  tagErrorBg: string;
  shadowSm: string;
  shadowMd: string;
  shadowLg: string;
  shadowPop: string;
  shadowDropdown: string;
  scrollbarThumb: string;
  scrollbarThumbHover: string;
  skeletonBase: string;
}

/**
 * Single source for runtime design tokens. `applyTheme` writes these onto the
 * document as CSS custom properties, and `buildThemeConfig` feeds the same
 * values to Ant Design so CSS and component tokens cannot drift.
 * `index.css` mirrors these values as pre-hydration defaults.
 */
const LIGHT_PALETTE: ThemePalette = {
  appBg: '#f3f5f9',
  chatBg: '#ffffff',
  sidebarBg: '#f7f8fb',
  surface: '#ffffff',
  surface2: '#f3f5f9',
  surface3: '#eef1f6',
  surfaceSoft: '#f8f9fc',
  text: '#111827',
  textSecondary: '#525b6b',
  textTertiary: '#5f6878',
  border: '#e4e7ed',
  borderStrong: '#d5d9e2',
  accent: '#2563eb',
  accentText: '#1d4ed8',
  accentSolid: '#2563eb',
  focusRing: '#1d4ed8',
  accentSoft: 'rgba(37, 99, 235, 0.1)',
  accentSofter: 'rgba(37, 99, 235, 0.06)',
  bubbleUserBg: '#2563eb',
  bubbleUserText: '#ffffff',
  bubbleShadow: '0 2px 8px rgba(37, 99, 235, 0.22)',
  codeBg: '#0f172a',
  codeText: '#e2e8f0',
  codeHead: '#1e293b',
  codeMuted: '#94a3b8',
  success: '#15803d',
  successSoft: 'rgba(21, 128, 61, 0.1)',
  warning: '#b45309',
  warningSoft: 'rgba(180, 83, 9, 0.1)',
  danger: '#dc2626',
  dangerSoft: 'rgba(220, 38, 38, 0.08)',
  tagSuccessText: '#166534',
  tagSuccessBg: '#e6f4ea',
  tagWarningText: '#92400e',
  tagWarningBg: '#fef3e2',
  tagErrorText: '#b91c1c',
  tagErrorBg: '#fef2f2',
  shadowSm: '0 1px 2px rgba(15, 23, 42, 0.05)',
  shadowMd: '0 8px 22px rgba(15, 23, 42, 0.12)',
  shadowLg: '0 10px 28px rgba(15, 23, 42, 0.14)',
  shadowPop: '0 4px 14px rgba(15, 23, 42, 0.16)',
  shadowDropdown: '0 6px 18px -14px rgba(15, 23, 42, 0.35)',
  scrollbarThumb: 'rgba(100, 116, 139, 0.32)',
  scrollbarThumbHover: 'rgba(71, 85, 105, 0.5)',
  skeletonBase: '#eef1f6',
};

const DARK_PALETTE: ThemePalette = {
  appBg: '#0b0e13',
  chatBg: '#0f1218',
  sidebarBg: '#0d1016',
  surface: '#151a22',
  surface2: '#1a202a',
  surface3: '#202734',
  surfaceSoft: '#12161e',
  text: '#e6e9ef',
  textSecondary: '#a6b1c2',
  textTertiary: '#8e99ac',
  border: '#242c38',
  borderStrong: '#303a49',
  accent: '#6d9bff',
  accentText: '#8fb4ff',
  accentSolid: '#2563eb',
  focusRing: '#93c5fd',
  accentSoft: 'rgba(109, 155, 255, 0.16)',
  accentSofter: 'rgba(109, 155, 255, 0.09)',
  bubbleUserBg: '#2f62d8',
  bubbleUserText: '#ffffff',
  bubbleShadow: '0 2px 8px rgba(0, 0, 0, 0.35)',
  codeBg: '#080b10',
  codeText: '#dbe3ef',
  codeHead: '#111823',
  codeMuted: '#94a3b8',
  success: '#4ade80',
  successSoft: 'rgba(74, 222, 128, 0.12)',
  warning: '#fbbf24',
  warningSoft: 'rgba(251, 191, 36, 0.12)',
  danger: '#f87171',
  dangerSoft: 'rgba(248, 113, 113, 0.12)',
  tagSuccessText: '#86efac',
  tagSuccessBg: 'rgba(74, 222, 128, 0.14)',
  tagWarningText: '#fcd34d',
  tagWarningBg: 'rgba(251, 191, 36, 0.14)',
  tagErrorText: '#fca5a5',
  tagErrorBg: 'rgba(248, 113, 113, 0.14)',
  shadowSm: '0 1px 2px rgba(0, 0, 0, 0.3)',
  shadowMd: '0 8px 22px rgba(0, 0, 0, 0.42)',
  shadowLg: '0 12px 28px rgba(0, 0, 0, 0.45)',
  shadowPop: '0 4px 14px rgba(0, 0, 0, 0.38)',
  shadowDropdown: '0 6px 18px -14px rgba(0, 0, 0, 0.55)',
  scrollbarThumb: 'rgba(148, 163, 184, 0.26)',
  scrollbarThumbHover: 'rgba(148, 163, 184, 0.46)',
  skeletonBase: '#1c232e',
};

const CSS_VAR_NAMES: Record<keyof ThemePalette, string> = {
  appBg: '--app-bg',
  chatBg: '--chat-bg',
  sidebarBg: '--sidebar-bg',
  surface: '--surface',
  surface2: '--surface-2',
  surface3: '--surface-3',
  surfaceSoft: '--surface-soft',
  text: '--text',
  textSecondary: '--text-secondary',
  textTertiary: '--text-tertiary',
  border: '--border',
  borderStrong: '--border-strong',
  accent: '--accent',
  accentText: '--accent-text',
  accentSolid: '--accent-solid',
  focusRing: '--focus-ring',
  accentSoft: '--accent-soft',
  accentSofter: '--accent-softer',
  bubbleUserBg: '--bubble-user-bg',
  bubbleUserText: '--bubble-user-text',
  bubbleShadow: '--bubble-shadow',
  codeBg: '--code-bg',
  codeText: '--code-text',
  codeHead: '--code-head',
  codeMuted: '--code-muted',
  success: '--success',
  successSoft: '--success-soft',
  warning: '--warning',
  warningSoft: '--warning-soft',
  danger: '--danger',
  dangerSoft: '--danger-soft',
  tagSuccessText: '--tag-success-text',
  tagSuccessBg: '--tag-success-bg',
  tagWarningText: '--tag-warning-text',
  tagWarningBg: '--tag-warning-bg',
  tagErrorText: '--tag-error-text',
  tagErrorBg: '--tag-error-bg',
  shadowSm: '--shadow-sm',
  shadowMd: '--shadow-md',
  shadowLg: '--shadow-lg',
  shadowPop: '--shadow-pop',
  shadowDropdown: '--shadow-dropdown',
  scrollbarThumb: '--scrollbar-thumb',
  scrollbarThumbHover: '--scrollbar-thumb-hover',
  skeletonBase: '--skeleton-base',
};

export function paletteFor(dark: boolean): ThemePalette {
  return dark ? DARK_PALETTE : LIGHT_PALETTE;
}

export function readThemeMode(): ThemeMode {
  try {
    const saved = window.localStorage.getItem(THEME_STORAGE_KEY);
    if (saved === 'light' || saved === 'dark' || saved === 'system') return saved;
    // Legacy builds only stored 'light'/'dark'; an absent value follows system.
    if (saved === null) return 'system';
  } catch {
    // localStorage can be unavailable in privacy modes; follow the system.
  }
  return 'system';
}

export function saveThemeMode(mode: ThemeMode): void {
  try {
    window.localStorage.setItem(THEME_STORAGE_KEY, mode);
  } catch {
    // ignore storage failures
  }
}

export function systemPrefersDark(): boolean {
  return typeof window !== 'undefined' && Boolean(window.matchMedia?.('(prefers-color-scheme: dark)').matches);
}

export function resolveDark(mode: ThemeMode, prefersDark: boolean): boolean {
  if (mode === 'system') return prefersDark;
  return mode === 'dark';
}

export function applyTheme(dark: boolean): void {
  if (typeof document === 'undefined') return;
  const root = document.documentElement;
  const palette = paletteFor(dark);
  root.dataset.theme = dark ? 'dark' : 'light';
  root.style.colorScheme = dark ? 'dark' : 'light';
  for (const key of Object.keys(CSS_VAR_NAMES) as Array<keyof ThemePalette>) {
    root.style.setProperty(CSS_VAR_NAMES[key], palette[key]);
  }
  document.querySelector('meta[name="theme-color"]')?.setAttribute('content', palette.appBg);
}

export function buildThemeConfig(dark: boolean, reduceMotion = false): ThemeConfig {
  const palette = paletteFor(dark);
  return {
    algorithm: dark ? antdTheme.darkAlgorithm : antdTheme.defaultAlgorithm,
    token: {
      // `--accent` is the foreground accent; solid controls use `--accent-solid`
      // so white button text stays above 4.5:1 in both themes.
      colorPrimary: palette.accentSolid,
      colorPrimaryBorder: palette.focusRing,
      colorPrimaryBorderHover: palette.focusRing,
      colorInfo: palette.accent,
      colorLink: palette.accentText,
      colorSuccess: palette.success,
      colorWarning: palette.warning,
      colorError: palette.danger,
      colorText: palette.text,
      colorTextSecondary: palette.textSecondary,
      colorTextDescription: palette.textSecondary,
      colorTextTertiary: palette.textTertiary,
      colorTextPlaceholder: palette.textTertiary,
      colorBgLayout: palette.appBg,
      colorBgContainer: palette.surface,
      colorBgElevated: palette.surface,
      colorBorder: palette.border,
      colorBorderSecondary: palette.border,
      motion: !reduceMotion,
      borderRadius: 10,
      borderRadiusLG: 14,
      borderRadiusSM: 6,
      borderRadiusXS: 4,
      fontFamily: FONT_FAMILY,
      fontSize: 15,
    },
    components: {
      Button: { controlHeight: 40 },
    },
  };
}
