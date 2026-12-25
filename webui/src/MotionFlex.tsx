import { forwardRef, type ComponentProps } from 'react';
import { Flex } from 'antd';
import { MotionConfig, motion } from 'motion/react';

const MotionFlexBase = motion.create(Flex);

/**
 * Root wrapper for lazily loaded views. Bundling MotionConfig here turns on
 * `reducedMotion="user"` for every motion component inside the view (entries,
 * tab switches, log fades) without importing `motion` into the entry chunk.
 */
export const MotionFlex = forwardRef<
  HTMLDivElement,
  ComponentProps<typeof MotionFlexBase>
>(function MotionFlex(props, ref) {
  return (
    <MotionConfig reducedMotion="user">
      <MotionFlexBase {...props} ref={ref} />
    </MotionConfig>
  );
});
