import { useState } from 'react';
import { App as AntdApp } from 'antd';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { AttachmentGrid } from './AttachmentGrid';
import { AttachmentPreviewModal } from './AttachmentPreviewModal';
import type { AttachmentInfo } from './types';

function imageAttachment(id: string, name: string): AttachmentInfo {
  return {
    id,
    name,
    mime: 'image/png',
    size: 2048,
    kind: 'image',
    previewKind: 'image',
    url: `/api/attachments/${id}`,
  };
}

function GalleryHarness({ images }: { images: AttachmentInfo[] }) {
  const [active, setActive] = useState<AttachmentInfo | null>(images[0]);
  if (!active) {
    return (
      <button type="button" onClick={() => setActive(images[0])}>
        重新打开预览
      </button>
    );
  }
  return (
    <AttachmentPreviewModal
      attachment={active}
      gallery={images}
      onGalleryChange={setActive}
      onClose={() => setActive(null)}
    />
  );
}

describe('Attachment image preview', () => {
  it(
    'opens a single-layer antd Image preview with metadata, download and transform actions',
    async () => {
      const attachment = imageAttachment('img-1', 'photo.png');
      const onClose = vi.fn();
      render(
        <AntdApp>
          <AttachmentPreviewModal attachment={attachment} onClose={onClose} />
        </AntdApp>,
      );

      await waitFor(
        () => expect(document.querySelector('.ant-image-preview')).toBeTruthy(),
        { timeout: 8000 },
      );
      expect(document.querySelector('.ant-modal')).toBeNull();
      const preview = document.querySelector('.ant-image-preview')!;
      expect(preview.getAttribute('role')).toBe('dialog');
      expect(preview.getAttribute('aria-label')).toBe('photo.png');
      expect(preview.classList.contains('attachment-image-preview-overlay')).toBe(true);
      expect(preview.querySelector('.ant-image-preview-img')?.getAttribute('src')).toBe(
        '/api/attachments/img-1',
      );
      expect(preview.querySelector('button[aria-label="放大"]')).toBeTruthy();
      expect(preview.querySelector('button[aria-label="缩小"]')).toBeTruthy();
      expect(preview.querySelector('button[aria-label="向左旋转"]')).toBeTruthy();
      expect(preview.querySelector('button[aria-label="向右旋转"]')).toBeTruthy();
      expect(preview.querySelector('.ant-image-preview-close')?.getAttribute('aria-label')).toBe(
        '关闭图片预览',
      );

      const meta = preview.querySelector('.attachment-image-preview-meta');
      expect(meta?.textContent).toContain('photo.png');
      expect(meta?.textContent).toContain('image/png · 2.0 KB');

      const previewDownload = preview.querySelector('.attachment-preview-download-action');
      expect(previewDownload?.getAttribute('href')).toBe('/api/attachments/img-1');
      expect(previewDownload?.getAttribute('download')).toBe('photo.png');
      expect(previewDownload?.getAttribute('aria-label')).toBe('下载 photo.png');

      fireEvent.click(preview.querySelector('.ant-image-preview-close')!);
      expect(onClose).toHaveBeenCalledTimes(1);
    },
    20000,
  );

  it(
    'switches sibling images, closes in one action and can be reopened',
    async () => {
      const images = [imageAttachment('img-1', 'first.png'), imageAttachment('img-2', 'second.png')];
      render(
        <AntdApp>
          <GalleryHarness images={images} />
        </AntdApp>,
      );

      await waitFor(
        () => expect(document.querySelector('.ant-image-preview')).toBeTruthy(),
        { timeout: 8000 },
      );
      expect(document.querySelector('.ant-image-preview')?.getAttribute('aria-label')).toBe(
        'first.png',
      );
      const nextButton = document.querySelector<HTMLButtonElement>(
        '.ant-image-preview-switch-next',
      );
      expect(nextButton).toBeTruthy();
      expect(nextButton?.getAttribute('aria-label')).toBe('下一张');
      fireEvent.click(nextButton!);

      await waitFor(
        () => {
          expect(document.querySelector('.ant-image-preview')?.getAttribute('aria-label')).toBe(
            'second.png',
          );
        },
        { timeout: 8000 },
      );
      expect(document.querySelector('.ant-image-preview-img')?.getAttribute('src')).toBe(
        '/api/attachments/img-2',
      );
      expect(
        document.querySelector('.attachment-preview-download-action')?.getAttribute('download'),
      ).toBe('second.png');
      expect(document.querySelector('.attachment-image-preview-meta')?.textContent).toContain(
        'second.png',
      );

      fireEvent.click(document.querySelector('.ant-image-preview-close')!);
      await waitFor(() => expect(document.querySelector('.ant-image-preview')).toBeNull(), {
        timeout: 8000,
      });
      fireEvent.click(screen.getByRole('button', { name: '重新打开预览' }));
      await waitFor(
        () => expect(document.querySelector('.ant-image-preview')).toBeTruthy(),
        { timeout: 8000 },
      );
      expect(document.querySelector('.ant-image-preview')?.getAttribute('aria-label')).toBe(
        'first.png',
      );
    },
    20000,
  );

  it(
    'supports gallery navigation without a parent onGalleryChange callback',
    async () => {
      const images = [imageAttachment('img-1', 'first.png'), imageAttachment('img-2', 'second.png')];
      render(
        <AntdApp>
          <AttachmentPreviewModal
            attachment={images[0]}
            gallery={images}
            onClose={vi.fn()}
          />
        </AntdApp>,
      );

      await waitFor(
        () => expect(document.querySelector('.ant-image-preview')).toBeTruthy(),
        { timeout: 8000 },
      );
      fireEvent.click(document.querySelector('.ant-image-preview-switch-next')!);
      await waitFor(
        () => {
          expect(document.querySelector('.ant-image-preview')?.getAttribute('aria-label')).toBe(
            'second.png',
          );
        },
        { timeout: 8000 },
      );
      expect(document.querySelector('.ant-image-preview-img')?.getAttribute('src')).toBe(
        '/api/attachments/img-2',
      );
      expect(document.querySelector('.attachment-image-preview-meta')?.textContent).toContain(
        'second.png',
      );
      expect(
        document.querySelector('.attachment-preview-download-action')?.getAttribute('href'),
      ).toBe('/api/attachments/img-2');
    },
    20000,
  );

  it(
    'opens the single-layer preview from AttachmentGrid, switches images and reopens after closing',
    async () => {
      const pdf: AttachmentInfo = {
        id: 'file-1',
        name: 'doc.pdf',
        mime: 'application/pdf',
        size: 1024,
        kind: 'file',
        previewKind: 'pdf',
        url: '/api/attachments/file-1',
      };
      const images = [imageAttachment('img-1', 'first.png'), imageAttachment('img-2', 'second.png')];
      render(
        <AntdApp>
          <AttachmentGrid attachments={[...images, pdf]} />
        </AntdApp>,
      );

      const firstTrigger = screen.getByRole('button', { name: '预览图片：first.png' });
      expect(firstTrigger).toBeTruthy();
      expect(screen.getByRole('link', { name: '打开 doc.pdf' })).toBeTruthy();

      fireEvent.click(firstTrigger);
      await waitFor(
        () => {
          expect(document.querySelector('.ant-image-preview')).toBeTruthy();
        },
        { timeout: 8000 },
      );
      expect(document.querySelector('.ant-modal')).toBeNull();
      expect(document.querySelector('.ant-image-preview')?.getAttribute('aria-label')).toBe(
        'first.png',
      );

      fireEvent.click(document.querySelector('.ant-image-preview-switch-next')!);
      await waitFor(
        () => {
          expect(document.querySelector('.ant-image-preview')?.getAttribute('aria-label')).toBe(
            'second.png',
          );
        },
        { timeout: 8000 },
      );

      fireEvent.click(document.querySelector('.ant-image-preview-close')!);
      await waitFor(() => expect(document.querySelector('.ant-image-preview')).toBeNull(), {
        timeout: 8000,
      });

      fireEvent.click(screen.getByRole('button', { name: '预览图片：first.png' }));
      await waitFor(
        () => {
          expect(document.querySelector('.ant-image-preview')).toBeTruthy();
        },
        { timeout: 8000 },
      );
      expect(document.querySelector('.ant-image-preview')?.getAttribute('aria-label')).toBe(
        'first.png',
      );
    },
    20000,
  );
});

describe('Attachment non-image preview stage', () => {
  it('keeps loading, content and error states inside a fixed stage with a close button in footer', async () => {
    const fetchMock = vi.fn(async () => ({
      ok: true,
      status: 200,
      text: async () => 'hello preview text line',
    }));
    vi.stubGlobal('fetch', fetchMock);
    const rangeProto = Range.prototype as Range & {
      getClientRects?: () => DOMRectList;
    };
    if (!rangeProto.getClientRects) {
      rangeProto.getClientRects = () =>
        ({ length: 0, item: () => null, [Symbol.iterator]: [][Symbol.iterator] }) as unknown as DOMRectList;
    }
    const onClose = vi.fn();
    try {
      const textFile: AttachmentInfo = {
        id: 'txt-1',
        name: 'notes.txt',
        mime: 'text/plain',
        size: 128,
        kind: 'file',
        previewKind: 'text',
        url: '/api/attachments/txt-1',
      };
      const { unmount } = render(
        <AntdApp>
          <AttachmentPreviewModal attachment={textFile} onClose={onClose} />
        </AntdApp>,
      );

      const stage = document.querySelector('.attachment-preview-stage');
      expect(stage).not.toBeNull();
      expect(stage?.querySelector('.attachment-preview-loading')).not.toBeNull();
      await waitFor(() => expect(stage?.querySelector('.attachment-text-viewer')).not.toBeNull());
      expect(stage?.textContent).toContain('hello preview text line');

      // Footer close button triggers onClose without touching download/open-in-tab links.
      fireEvent.click(screen.getByRole('button', { name: /关\s*闭/ }));
      expect(onClose).toHaveBeenCalledTimes(1);
      unmount();

      // Error state also stays inside the fixed stage.
      vi.stubGlobal(
        'fetch',
        vi.fn(async () => ({ ok: false, status: 404, text: async () => 'not found' })),
      );
      render(
        <AntdApp>
          <AttachmentPreviewModal attachment={textFile} onClose={vi.fn()} />
        </AntdApp>,
      );
      await waitFor(() => expect(screen.getByText('无法预览此文件')).toBeTruthy());
      const stageAfter = document.querySelector('.attachment-preview-stage');
      expect(stageAfter?.querySelector('.attachment-preview-error')).not.toBeNull();
      expect(screen.queryByText('hello preview text line')).toBeNull();
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
