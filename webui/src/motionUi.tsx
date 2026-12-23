/**
 * Motion timing presets shared by the lazily loaded views. Kept free of any
 * runtime `motion` import so the initial chat shell does not preload the
 * animation library; components that render JS-driven motion import from
 * `motionPrimitives` or `motion/react` directly.
 */
export const EASE_OUT: [number, number, number, number] = [0.22, 1, 0.36, 1];
export const EASE_IN: [number, number, number, number] = [0.4, 0, 1, 1];

export const FADE_IN_TRANSITION = {
  duration: 0.18,
  ease: EASE_OUT,
};

export const FADE_OUT_TRANSITION = {
  duration: 0.12,
  ease: EASE_IN,
};

export const PANE_TRANSITION = {
  duration: 0.2,
  ease: EASE_OUT,
};
