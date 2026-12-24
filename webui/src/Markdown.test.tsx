import { App as AntdApp } from 'antd';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { Markdown } from './Markdown';

describe('Markdown image preview', () => {
  it(
    'renders allowed images with no-referrer and opens an antd preview that keeps no-referrer',
    async () => {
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
        { timeout: 10000 },
      );
      expect(image.getAttribute('src')).toBe('https://example.com/a.png');
      expect(image.getAttribute('alt')).toBe('示例图');
      expect(image.getAttribute('referrerpolicy')).toBe('no-referrer');
      const root = document.querySelector<HTMLElement>('.md-image-root');
      expect(root).toBeTruthy();

      fireEvent.click(root!);
      await waitFor(() => expect(document.querySelector('.ant-image-preview')).toBeTruthy(), {
        timeout: 10000,
      });
      const previewImage = document.querySelector('.ant-image-preview-img');
      expect(previewImage?.getAttribute('src')).toBe('https://example.com/a.png');
      expect(previewImage?.getAttribute('referrerpolicy')).toBe('no-referrer');
      expect(document.querySelector('button[aria-label="zoomIn"]')).toBeTruthy();
      expect(document.querySelector('button[aria-label="rotateRight"]')).toBeTruthy();
    },
    20000,
  );

  it(
    'allows /api/ attachment images and rejects relative URLs while keeping unsafe URLs blocked',
    async () => {
      render(
        <AntdApp>
          <Markdown text={'![本地附件](/api/attachments/a.png)\n\n![相对路径](./local.png)\n\n![不安全](javascript:alert(1))'} />
        </AntdApp>,
      );

      await waitFor(
        () => {
          const node = document.querySelector<HTMLImageElement>('img.md-image');
          if (!node) throw new Error('markdown image not rendered yet');
          return node;
        },
        { timeout: 10000 },
      );
      const images = Array.from(document.querySelectorAll<HTMLImageElement>('img.md-image'));
      expect(images).toHaveLength(1);
      expect(images[0].getAttribute('src')).toBe('/api/attachments/a.png');
      expect(document.querySelectorAll('.md-image-root')).toHaveLength(1);
      await waitFor(() => expect(screen.getByText('相对路径')).toBeTruthy(), {
        timeout: 10000,
      });
      await waitFor(() => expect(screen.getByText('不安全')).toBeTruthy(), {
        timeout: 10000,
      });
    },
    20000,
  );
});
