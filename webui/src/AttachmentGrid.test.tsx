import { App as AntdApp } from 'antd';
import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { AttachmentGrid } from './AttachmentGrid';
import type { AttachmentInfo } from './types';

describe('AttachmentGrid presentation', () => {
  it('renders friendly type labels with size instead of long MIME strings', () => {
    const attachment: AttachmentInfo = {
      id: 'a1',
      kind: 'file',
      mime: 'application/vnd.openxmlformats-officedocument.wordprocessingml.document',
      name: '季度报告.docx',
      size: 2048,
      url: '/api/attachments/a1',
      previewKind: 'docx',
    };
    const { container } = render(
      <AntdApp>
        <AttachmentGrid attachments={[attachment]} />
      </AntdApp>,
    );
    expect(screen.getByText('Word · 2.0 KB')).toBeTruthy();
    expect(screen.queryByText(/openxmlformats/)).toBeNull();
    expect(container.querySelector('.ant-typography[title]')?.getAttribute('title')).toBe(attachment.mime);
  });

  it('uses a 4:3 thumbnail ratio for image cards', () => {
    const attachment: AttachmentInfo = {
      id: 'img1',
      kind: 'image',
      mime: 'image/png',
      name: 'wide.png',
      size: 1024,
      url: '/api/attachments/img1',
      previewKind: 'image',
    };
    render(
      <AntdApp>
        <AttachmentGrid attachments={[attachment]} />
      </AntdApp>,
    );
    const img = document.querySelector<HTMLImageElement>('img.attachment-image');
    expect(img).toBeTruthy();
    expect(img!.style.aspectRatio).toBe('4 / 3');
  });
});
