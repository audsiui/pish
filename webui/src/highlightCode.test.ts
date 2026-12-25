import { describe, expect, it } from 'vitest';
import { highlightCodeToHtml } from './highlightCode';

describe('highlightCodeToHtml', () => {
  it('highlights registered languages and aliases with escaped HTML', () => {
    const ts = highlightCodeToHtml('const x: number = 1;', 'ts');
    expect(ts).toContain('hljs-keyword');
    const html = highlightCodeToHtml('<b>hi</b>', 'html');
    expect(html).not.toContain('<b>');
    expect(html).toContain('&lt;');
  });

  it('returns null for unknown or empty languages and oversized code', () => {
    expect(highlightCodeToHtml('plain words only', '')).toBeNull();
    expect(highlightCodeToHtml('abc def', 'unknownlang')).toBeNull();
    expect(highlightCodeToHtml(`const x = "${'a'.repeat(20_010)}";`, 'js')).toBeNull();
  });
});
