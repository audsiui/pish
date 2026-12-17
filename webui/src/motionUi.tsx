import { Flex } from 'antd';
import { motion, type Transition } from 'motion/react';

/** Shared Motion presets so every view, panel, and skeleton uses one rhythm. */
export const EASE_OUT: [number, number, number, number] = [0.22, 1, 0.36, 1];
export const EASE_IN: [number, number, number, number] = [0.4, 0, 1, 1];

export const FADE_IN_TRANSITION: Transition = {
  duration: 0.18,
  ease: EASE_OUT,
};

export const FADE_OUT_TRANSITION: Transition = {
  duration: 0.12,
  ease: EASE_IN,
};

export const PANE_TRANSITION: Transition = {
  duration: 0.2,
  ease: EASE_OUT,
};

export const SKELETON_PULSE = {
  initial: { opacity: 0 },
  animate: { opacity: [0.55, 1, 0.55] },
  transition: {
    duration: 1.6,
    ease: 'easeInOut' as const,
    repeat: Infinity,
    delay: 0.14,
  },
};

export const MotionFlex = motion.create(Flex);
