/**
 * Move keyboard focus to an element that may only mount after a view switch
 * (list <-> detail, run list <-> run detail). Retries for a few frames instead
 * of leaving focus on a removed button (which drops it back to <body>).
 */
export function focusWhenReady(selector: string, maxFrames = 24): void {
  let frames = 0;
  const attempt = () => {
    const target = document.querySelector<HTMLElement>(selector);
    if (target) {
      target.focus({ preventScroll: true });
      return;
    }
    frames += 1;
    if (frames < maxFrames) window.requestAnimationFrame(attempt);
  };
  window.requestAnimationFrame(() => window.requestAnimationFrame(attempt));
}
