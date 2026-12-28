import { afterEach, describe, expect, it } from 'vitest';
import { hasVisibleDialog } from './dom';

function setRects(element: Element, visible: boolean): void {
  Object.defineProperty(element, 'getClientRects', {
    configurable: true,
    value: () => ({ length: visible ? 1 : 0 }) as DOMRectList,
  });
}

afterEach(() => {
  document.body.innerHTML = '';
});

describe('hasVisibleDialog', () => {
  it('ignores mounted dialogs that have no layout', () => {
    document.body.innerHTML = '<div role="dialog" aria-modal="true"></div>';
    const dialog = document.querySelector('[role="dialog"]')!;
    setRects(dialog, false);
    expect(hasVisibleDialog()).toBe(false);
  });

  it('detects a visible aria-modal dialog', () => {
    document.body.innerHTML = [
      '<div role="dialog" aria-modal="true" data-state="closed"></div>',
      '<div role="dialog" aria-modal="true" data-state="open"></div>',
    ].join('');
    const [closed, open] = Array.from(document.querySelectorAll('[role="dialog"]'));
    setRects(closed!, false);
    setRects(open!, true);
    expect(hasVisibleDialog()).toBe(true);
  });

  it('ignores dialogs without aria-modal', () => {
    document.body.innerHTML = '<div role="dialog"></div>';
    const dialog = document.querySelector('[role="dialog"]')!;
    setRects(dialog, true);
    expect(hasVisibleDialog()).toBe(false);
  });
});
