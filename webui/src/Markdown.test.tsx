import { App as AntdApp } from 'antd';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { Markdown } from './Markdown';

describe('Markdown image preview', () => {
  it('renders allowed images with no-referrer and opens an antd preview that keeps no-referrer', async () => {
    render(
      <AntdApp>
        <Markdown text="![示例图](https://example.com/a.png)" />
      </AntdApp>,
    );

    const image = await waitFor(
      () => {
        const node = document.querySelector<HTMLImageElement>('img.md-image');
        if (!node) throw new Error('markdown image not rendered yet');
        return node;
      },
      { timeout: 8000 },
    );
    expect(image.getAttribute('src')).toBe('https://example.com/a.png');
    expect(image.getAttribute('alt')).toBe('示例图');
    expect(image.getAttribute('referrerpolicy')).toBe('no-referrer');
    const root = document.querySelector<HTMLElement>('.md-image-root');
    expect(root).toBeTruthy();

    fireEvent.click(root!);
    await waitFor(() => expect(document.querySelector('.ant-image-preview')).toBeTruthy());
    const previewImage = document.querySelector('.ant-image-preview-img');
    expect(previewImage?.getAttribute('src')).toBe('https://example.com/a.png');
    expect(previewImage?.getAttribute('referrerpolicy')).toBe('no-referrer');
    expect(document.querySelector('button[aria-label="zoomIn"]')).toBeTruthy();
    expect(document.querySelector('button[aria-label="rotateRight"]')).toBeTruthy();
  });

  it('keeps rejecting unsafe image URLs', async () => {
    render(
      <AntdApp>
        <Markdown text="![不安全](javascript:alert(1))" />
      </AntdApp>,
    );

    await waitFor(() => expect(screen.queryByText('不安全')).toBeTruthy(), { timeout: 8000 });
    expect(document.querySelector('img.md-image')).toBeNull();
    expect(document.querySelector('.md-image-root')).toBeNull();
  });
});
