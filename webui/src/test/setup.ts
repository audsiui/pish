import { afterEach } from 'vitest';
import { cleanup } from '@testing-library/react';

function installMatchMedia(): void {
  if (typeof window === 'undefined' || 'matchMedia' in window) return;
  Object.defineProperty(window, 'matchMedia', {
    configurable: true,
    writable: true,
    value: (query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
      addListener: () => undefined,
      removeListener: () => undefined,
      dispatchEvent: () => false,
    }),
  });
}

installMatchMedia();

if (typeof window !== 'undefined') {
  if (!('ResizeObserver' in window)) {
    class ResizeObserverStub {
      observe(): void {}
      unobserve(): void {}
      disconnect(): void {}
    }
    Object.defineProperty(window, 'ResizeObserver', {
      configurable: true,
      writable: true,
      value: ResizeObserverStub,
    });
  }
  if (!('IntersectionObserver' in window)) {
    class IntersectionObserverStub {
      readonly root = null;
      readonly rootMargin = '';
      readonly thresholds = [];
      observe(): void {}
      unobserve(): void {}
      disconnect(): void {}
      takeRecords(): [] {
        return [];
      }
    }
    Object.defineProperty(window, 'IntersectionObserver', {
      configurable: true,
      writable: true,
      value: IntersectionObserverStub,
    });
  }
  if (!window.HTMLElement.prototype.scrollIntoView) {
    window.HTMLElement.prototype.scrollIntoView = () => undefined;
  }
  if (!window.HTMLElement.prototype.scrollTo) {
    window.HTMLElement.prototype.scrollTo = () => undefined;
  }
  if (!('CSS' in window) || typeof window.CSS?.escape !== 'function') {
    const css = (window.CSS ?? {}) as typeof CSS & { escape?: (value: string) => string };
    css.escape = (value: string) =>
      value.replace(/([^\w-])/g, (character) => `\\${character}`);
    Object.defineProperty(window, 'CSS', {
      configurable: true,
      writable: true,
      value: css,
    });
  }
}

afterEach(() => {
  cleanup();
});
