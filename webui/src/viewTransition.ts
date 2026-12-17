import { flushSync } from 'react-dom';

export type PishNavKind = 'sibling' | 'forward' | 'back';

interface ViewTransition {
  finished: Promise<void>;
  updateCallbackDone?: Promise<void>;
}

interface ViewTransitionDocument {
  startViewTransition?: (update: () => void | Promise<void>) => ViewTransition;
}

let transitionToken = 0;

/**
 * Run a React view switch inside a browser View Transition when supported.
 * Only the main content well is cross-faded (see index.css); the header and
 * sidebar stay anchored. Falls back to an immediate update when the API is
 * unavailable or the user prefers reduced motion.
 */
export function startPishViewTransition(update: () => void, kind: PishNavKind = 'sibling') {
  if (typeof document === 'undefined') {
    update();
    return;
  }
  const doc = document as unknown as ViewTransitionDocument;
  const reduced =
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  if (typeof doc.startViewTransition !== 'function' || reduced) {
    update();
    return;
  }

  const root = document.documentElement;
  const token = ++transitionToken;
  root.dataset.pishNav = kind;
  const cleanup = () => {
    if (transitionToken === token && root.dataset.pishNav === kind) {
      delete root.dataset.pishNav;
    }
  };

  try {
    const transition = doc.startViewTransition(() => {
      flushSync(update);
    });
    transition.finished.then(cleanup, cleanup);
    transition.updateCallbackDone?.catch(() => {
      cleanup();
    });
  } catch {
    cleanup();
    update();
  }
}
