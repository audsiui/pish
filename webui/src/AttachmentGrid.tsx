import { DownloadOutlined, FileOutlined, FileImageOutlined } from '@ant-design/icons';
import { Image } from 'antd';
import type { AttachmentInfo } from './types';

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export function AttachmentGrid({
  attachments,
  compact = false,
}: {
  attachments?: AttachmentInfo[];
  compact?: boolean;
}) {
  if (!attachments || attachments.length === 0) return null;
  return (
    <div className={`attachment-grid ${compact ? 'attachment-grid-compact' : ''}`}>
      {attachments.map((attachment) => {
        if (attachment.kind === 'image') {
          return (
            <div className="attachment-image-card" key={attachment.id}>
              <Image
                className="attachment-image"
                src={attachment.url}
                alt={attachment.name}
                width={compact ? 96 : 148}
                preview={{ mask: '查看' }}
              />
              <div className="attachment-caption">
                <span className="attachment-name">{attachment.name}</span>
                {attachment.size > 0 && (
                  <span className="attachment-size">{formatBytes(attachment.size)}</span>
                )}
              </div>
            </div>
          );
        }
        return (
          <a
            className="attachment-file-card"
            key={attachment.id}
            href={attachment.url}
            download={attachment.name}
            title={`下载 ${attachment.name}`}
          >
            <span className="attachment-file-icon">
              {attachment.mime.startsWith('image/') ? <FileImageOutlined /> : <FileOutlined />}
            </span>
            <span className="attachment-file-body">
              <span className="attachment-name">{attachment.name}</span>
              <span className="attachment-meta">
                {attachment.mime} · {formatBytes(attachment.size)}
              </span>
            </span>
            <DownloadOutlined className="attachment-download-icon" />
          </a>
        );
      })}
    </div>
  );
}
