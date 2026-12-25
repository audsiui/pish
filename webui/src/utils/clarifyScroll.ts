export interface ClarifyScrollTargetInput {
  scrollTop: number;
  /** desired viewport top minus current element top */
  delta: number;
  reverse: boolean;
  scrollHeight: number;
  clientHeight: number;
}

/**
 * Convert a viewport-space delta into the scrollTop needed to move a clarify
 * card to its target. Increasing scrollTop moves content up (`rect.top`
 * decreases), so the scroll offset changes by `-delta`. Column-reverse bubble
 * lists use [-maxScroll, 0] while normal flow uses [0, maxScroll].
 */
export function computeClarifyScrollTarget({
  scrollTop,
  delta,
  reverse,
  scrollHeight,
  clientHeight,
}: ClarifyScrollTargetInput): number {
  const maxScroll = Math.max(0, scrollHeight - clientHeight);
  const rawTarget = scrollTop - delta;
  return reverse
    ? Math.min(Math.max(rawTarget, -maxScroll), 0)
    : Math.min(Math.max(rawTarget, 0), maxScroll);
}
