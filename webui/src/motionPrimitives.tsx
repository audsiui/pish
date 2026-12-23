import { Flex } from 'antd';
import { motion, useReducedMotion, type Transition } from 'motion/react';

/**
 * Runtime motion helpers for lazily loaded views. The initial chat shell uses
 * CSS keyframes instead (see index.css) so `motion` stays out of the entry
 * preload graph.
 */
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

export interface SkeletonPulseProps {
  initial: false | { opacity: number };
  animate: { opacity: number | number[] };
  transition?: Transition;
}

const STATIC_SKELETON_PULSE: SkeletonPulseProps = {
  initial: false,
  animate: { opacity: 1 },
  transition: { duration: 0 },
};

/**
 * JS-driven infinite opacity pulse must stop when reduced motion is requested.
 * Reduced/motion-disabled states return an explicit static opacity so toggling
 * the preference at runtime never leaves the element frozen mid-fade.
 */
export function useSkeletonPulse(enabled = true): SkeletonPulseProps {
  const reduceMotion = useReducedMotion();
  if (reduceMotion || !enabled) {
    return STATIC_SKELETON_PULSE;
  }
  return SKELETON_PULSE;
}

export const MotionFlex = motion.create(Flex);
