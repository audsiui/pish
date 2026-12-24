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
  const [active, setActive] = useState(images[0]);
  return (
    <AttachmentPreviewModal
      attachment={active}
      gallery={images}
      onGalleryChange={setActive}
      onClose={() => undefined}
    />
  );
}

describe('Attachment image preview', () => {
  it('uses antd Image preview with zoom, rotate, download and metadata in the shared modal', async () => {
    const attachment = imageAttachment('img-1', 'photo.png');
    render(
      <AntdApp>
        <AttachmentPreviewModal
          attachment={attachment}
          onClose={vi.fn()}
          onGalleryChange={vi.fn()}
        />
      </AntdApp>,
    );

    await waitFor(() => expect(document.querySelector('.ant-image-preview')).toBeTruthy());
    const preview = document.querySelector('.ant-image-preview')!;
    expect(preview.getAttribute('role')).toBe('dialog');
    expect(preview.getAttribute('aria-label')).toBe('photo.png');
    expect(preview.classList.contains('attachment-image-preview-overlay')).toBe(true);
    expect(preview.querySelector('.ant-image-preview-img')?.getAttribute('src')).toBe(
      '/api/attachments/img-1',
    );
    expect(preview.querySelector('button[aria-label="zoomIn"]')).toBeTruthy();
    expect(preview.querySelector('button[aria-label="zoomOut"]')).toBeTruthy();
    expect(preview.querySelector('button[aria-label="rotateLeft"]')).toBeTruthy();
    expect(preview.querySelector('button[aria-label="rotateRight"]')).toBeTruthy();

    const previewDownload = preview.querySelector('.attachment-preview-download-action');
    expect(previewDownload?.getAttribute('href')).toBe('/api/attachments/img-1');
    expect(previewDownload?.getAttribute('download')).toBe('photo.png');
    expect(previewDownload?.getAttribute('aria-label')).toBe('下载 photo.png');

    expect(screen.getByText('image/png · 2.0 KB')).toBeTruthy();
    const modalDownload = document.querySelector('.attachment-preview-modal a[download="photo.png"]');
    expect(modalDownload?.textContent).toContain('下载');
    expect(document.querySelector('img.attachment-image-full')).toBeTruthy();
  });

  it('switches between sibling images when a gallery is provided', async () => {
    const images = [imageAttachment('img-1', 'first.png'), imageAttachment('img-2', 'second.png')];
    render(
      <AntdApp>
        <GalleryHarness images={images} />
      </AntdApp>,
    );

    await waitFor(() => expect(document.querySelector('.ant-image-preview')).toBeTruthy());
    const nextButton = document.querySelector<HTMLButtonElement>(
      '.ant-image-preview-switch-next',
    );
    expect(nextButton).toBeTruthy();
    fireEvent.click(nextButton!);

    await waitFor(() => {
      expect(document.querySelector('.ant-image-preview')?.getAttribute('aria-label')).toBe(
        'second.png',
      );
    });
    expect(document.querySelector('.ant-image-preview-img')?.getAttribute('src')).toBe(
      '/api/attachments/img-2',
    );
    expect(
      document.querySelector('.attachment-preview-download-action')?.getAttribute('download'),
    ).toBe('second.png');
    expect(screen.getAllByText('second.png').length).toBeGreaterThan(0);
  });

  it('opens the shared antd preview from AttachmentGrid and allows switching images', async () => {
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

    expect(screen.getByRole('button', { name: '预览图片：first.png' })).toBeTruthy();
    expect(screen.getByRole('link', { name: '打开 doc.pdf' })).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: '预览图片：first.png' }));
    await waitFor(
      () => {
        expect(document.querySelector('.ant-image-preview')).toBeTruthy();
      },
      { timeout: 5000 },
    );
    expect(document.querySelector('.ant-image-preview')?.getAttribute('aria-label')).toBe(
      'first.png',
    );

    const nextButton = document.querySelector<HTMLButtonElement>(
      '.ant-image-preview-switch-next',
    );
    fireEvent.click(nextButton!);
    await waitFor(() => {
      expect(document.querySelector('.ant-image-preview')?.getAttribute('aria-label')).toBe(
        'second.png',
      );
    });
  });
});
