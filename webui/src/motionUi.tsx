/**
 * Motion timing presets shared by the lazily loaded views. Kept free of any
 * runtime `motion` import so the initial chat shell does not preload the
 * animation library; components that render JS-driven motion import from
 * `MotionFlex` or `motion/react` directly.
 */
export const EASE_OUT: [number, number, number, number] = [0.22, 1, 0.36, 1];

/** Honor the OS "reduce motion" preference for JS-driven scrolling. */
export function scrollBehavior(): ScrollBehavior {
  if (
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches
  ) {
    return 'auto';
  }
  return 'smooth';
}

export const FADE_IN_TRANSITION = {
  duration: 0.18,
  ease: EASE_OUT,
};
