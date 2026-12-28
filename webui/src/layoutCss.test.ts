/// <reference types="node" />
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

const css = readFileSync('src/index.css', 'utf8');

describe('responsive and Markdown CSS invariants', () => {
  it('uses a continuous two-column settings control width with a single 680px stack breakpoint', () => {
    expect(css).toContain('--settings-field-control-width: clamp(260px, 34cqi, 320px);');
    expect(css).not.toContain('--settings-field-control-width: 280px');
    expect(css).not.toContain('--settings-field-control-width: 250px');
    expect(css).not.toContain('@container settings-main (max-width: 880px)');

    const fieldHeadIndex = css.indexOf('.settings-field-head {');
    const stackIndex = css.indexOf('@container settings-main (max-width: 680px)');
    expect(fieldHeadIndex).toBeGreaterThan(0);
    expect(stackIndex).toBeGreaterThan(fieldHeadIndex);
    expect(css.slice(fieldHeadIndex, fieldHeadIndex + 220)).toContain('column-gap: 24px;');
    expect(css).not.toContain('@container settings-main (max-width: 640px) {\n  .settings-sections');

    const stackBlock = css.slice(stackIndex, stackIndex + 500);
    expect(stackBlock).toContain('grid-template-columns: minmax(0, 1fr);');
    expect(stackBlock).toContain('width: 100%;');
  });

  it('styles local links as true inline spans and keeps wrap-toggle at 24px on touch', () => {
    const linkStart = css.indexOf('.md-link-local {');
    const linkRule = css.slice(linkStart, css.indexOf('}', linkStart));
    expect(linkRule).toContain('display: inline;');
    expect(linkRule).toContain('line-height: inherit;');

    const hintStart = css.indexOf('.md-link-href {');
    const hintRule = css.slice(hintStart, css.indexOf('}', hintStart));
    expect(hintRule).toContain('margin-inline-start: 6px;');
    expect(hintRule).toContain('white-space: normal;');
    expect(hintRule).not.toContain('text-overflow: ellipsis');

    const genericIconTouch = css.indexOf('.ant-btn.ant-btn-sm.ant-btn-icon-only {');
    const wrapTouch = css.indexOf('.tool-output-copy.ant-btn.ant-btn-icon-only {');
    expect(genericIconTouch).toBeGreaterThan(0);
    expect(wrapTouch).toBeGreaterThan(genericIconTouch);
    expect(css.slice(wrapTouch, css.indexOf('}', wrapTouch))).toContain('min-height: 24px;');
  });

  it('lets the antd 6 collapse title shrink so long tool summaries ellipsize on narrow viewports', () => {
    const titleStart = css.indexOf('.tool-card .ant-collapse-title {');
    expect(titleStart).toBeGreaterThan(0);
    expect(css.slice(titleStart, css.indexOf('}', titleStart))).toContain('min-width: 0;');
    expect(css).not.toContain('.tool-card .ant-collapse-header-text');
  });

  it('uses antd 6 DOM classes for component overrides', () => {
    for (const legacy of [
      '.ant-collapse-content',
      '.ant-modal-content',
      '.ant-select-selector',
      '.ant-select-selection-search',
      '.ant-select-selection-placeholder',
      '.ant-tabs-content-holder',
      '.ant-tabs-tabpane',
      '.ant-prompts-item-content',
      '.ant-prompts-item-label',
      '.ant-prompts-item-desc',
    ]) {
      expect(css).not.toContain(legacy);
    }

    expect(css).toContain('.ant-modal-container {');
    expect(css).toContain(
      '.tool-card.ant-collapse-ghost > .ant-collapse-item > .ant-collapse-panel {',
    );
    expect(css).toContain('.ant-collapse-body {');
    expect(css).toContain('.ant-select-focused {');
    expect(css).toContain('.ant-select-placeholder {');
    expect(css).toContain('.attachment-sheet-preview .ant-tabs-body-holder {');
    expect(css).toContain('.attachment-sheet-preview .ant-tabs-body,');
    expect(css).toContain('.empty-prompts.ant-prompts .ant-prompts-item .ant-prompts-content {');
    expect(css).toContain('.empty-prompts.ant-prompts .ant-prompts-item .ant-prompts-label {');
    expect(css).toContain(
      '.empty-prompts.ant-prompts .ant-prompts-item .ant-prompts-label + .ant-prompts-desc {',
    );
  });
});
