import { Suspense, lazy, useState } from 'react';
import {
  AudioOutlined,
  DownloadOutlined,
  EyeOutlined,
  FileExcelOutlined,
  FileImageOutlined,
  FileOutlined,
  FilePdfOutlined,
  FileTextOutlined,
  FileWordOutlined,
  VideoCameraOutlined,
} from '@ant-design/icons';
import { Avatar, Card, Flex, Image, Typography, theme } from 'antd';
import { ErrorBoundary } from './ErrorBoundary';
import { AttachmentPreviewFallback } from './AttachmentPreviewFallback';
import { formatBytes } from './format';
import type { AttachmentInfo, AttachmentPreviewKind } from './types';

const AttachmentPreviewModal = lazy(() =>
  import('./AttachmentPreviewEntry').then((module) => ({
    default: module.AttachmentPreviewModal,
  })),
);

function attachmentTypeLabel(attachment: AttachmentInfo): string {
  if (attachment.kind === 'image') return '图片';
  const mime = (attachment.mime || '').toLowerCase();
  if (mime === 'application/pdf') return 'PDF';
  if (mime.includes('wordprocessingml') || mime === 'application/msword') return 'Word';
  if (mime.includes('spreadsheetml') || mime.includes('excel') || mime.includes('sheet')) return 'Excel';
  if (mime.includes('presentationml')) return 'PPT';
  if (mime === 'text/plain' || mime === 'text/markdown' || mime.startsWith('text/')) return '文本';
  if (mime.includes('json')) return 'JSON';
  if (mime.includes('zip')) return '压缩包';
  if (mime.startsWith('audio/')) return '音频';
  if (mime.startsWith('video/')) return '视频';
  const ext = attachment.name.includes('.') ? attachment.name.split('.').pop() : '';
  return ext && ext.length <= 6 ? ext.toUpperCase() : '文件';
}

function previewKindOf(attachment: AttachmentInfo): AttachmentPreviewKind | undefined {
  return attachment.previewKind ?? (attachment.kind === 'image' ? 'image' : undefined);
}

function fileIcon(kind: AttachmentPreviewKind | undefined) {
  switch (kind) {
    case 'image':
      return <FileImageOutlined />;
    case 'audio':
      return <AudioOutlined />;
    case 'video':
      return <VideoCameraOutlined />;
    case 'pdf':
      return <FilePdfOutlined />;
    case 'docx':
      return <FileWordOutlined />;
    case 'spreadsheet':
      return <FileExcelOutlined />;
    case 'text':
      return <FileTextOutlined />;
    default:
      return <FileOutlined />;
  }
}

function AttachmentGridContent({
  attachments,
  compact = false,
}: {
  attachments?: AttachmentInfo[];
  compact?: boolean;
}) {
  const { token } = theme.useToken();
  const [preview, setPreview] = useState<AttachmentInfo | null>(null);
  if (!attachments || attachments.length === 0) return null;
  const imageGallery = attachments.filter(
    (attachment) => previewKindOf(attachment) === 'image' && Boolean(attachment.url),
  );
  return (
    <>
      <Flex
        wrap="wrap"
        gap={8}
        className={`attachment-grid ${compact ? 'attachment-grid-compact' : ''}`}
      >
        {attachments.map((attachment) => {
          const kind = previewKindOf(attachment);
          if (kind === 'image' && attachment.url) {
            return (
              <Card
                key={attachment.id}
                size="small"
                className="attachment-image-card"
                style={{ width: compact ? 112 : 164, maxWidth: '100%' }}
                styles={{ body: { padding: 6 } }}
              >
                <Flex vertical gap={6}>
                  <button
                    type="button"
                    className="attachment-image-trigger"
                    aria-label={`预览图片：${attachment.name}`}
                    onClick={() => setPreview(attachment)}
                  >
                    <Image
                      className="attachment-image"
                      rootClassName="attachment-image-thumb"
                      src={attachment.url}
                      alt={attachment.name}
                      width={compact ? 98 : 150}
                      height={compact ? 74 : 113}
                      preview={false}
                      loading="lazy"
                      decoding="async"
                      fetchPriority="low"
                      style={{
                        width: '100%',
                        height: 'auto',
                        aspectRatio: '4 / 3',
                        borderRadius: token.borderRadius,
                        objectFit: 'cover',
                      }}
                    />
                  </button>
                  <Flex vertical gap={0}>
                    <Typography.Text ellipsis={{ tooltip: attachment.name }} className="ui-text-meta">
                      {attachment.name}
                    </Typography.Text>
                    {attachment.size > 0 && (
                      <Typography.Text type="secondary" className="ui-text-meta">
                        {formatBytes(attachment.size)}
                      </Typography.Text>
                    )}
                  </Flex>
                </Flex>
              </Card>
            );
          }
          if (attachment.kind === 'image' && !attachment.url) {
            return (
              <Card
                key={attachment.id || attachment.name}
                size="small"
                className="attachment-file-card"
                style={{ width: compact ? 220 : 280, maxWidth: '100%' }}
                styles={{ body: { padding: '8px 10px' } }}
              >
                <Flex align="center" gap={10}>
                  <Avatar
                    shape="square"
                    size={34}
                    icon={<FileImageOutlined />}
                    style={{
                      background: token.colorFillTertiary,
                      color: token.colorTextSecondary,
                      flex: 'none',
                    }}
                  />
                  <Flex vertical gap={0} flex={1} style={{ minWidth: 0 }}>
                    <Typography.Text ellipsis={{ tooltip: attachment.name }} style={{ fontSize: 13 }}>
                      {attachment.name}
                    </Typography.Text>
                    <Typography.Text type="secondary" ellipsis className="ui-text-meta">
                      旧格式图片（无法预览）
                    </Typography.Text>
                  </Flex>
                </Flex>
              </Card>
            );
          }
          if (kind && attachment.url) {
            return (
              <a
                key={attachment.id}
                href={attachment.url}
                title={`打开 ${attachment.name}`}
                aria-label={`打开 ${attachment.name}`}
                onClick={(event) => {
                  if (
                    event.metaKey ||
                    event.ctrlKey ||
                    event.shiftKey ||
                    event.altKey ||
                    event.button !== 0
                  ) {
                    return;
                  }
                  event.preventDefault();
                  setPreview(attachment);
                }}
                style={{ color: 'inherit', textDecoration: 'none', maxWidth: '100%' }}
              >
                <Card
                  size="small"
                  hoverable
                  className="attachment-file-card"
                  style={{ width: compact ? 220 : 280, maxWidth: '100%' }}
                  styles={{ body: { padding: '8px 10px' } }}
                >
                  <Flex align="center" gap={10}>
                    <Avatar
                      shape="square"
                      size={34}
                      icon={fileIcon(kind)}
                      style={{
                        background: token.colorFillTertiary,
                        color: token.colorTextSecondary,
                        flex: 'none',
                      }}
                    />
                    <Flex vertical gap={0} flex={1} style={{ minWidth: 0 }}>
                      <Typography.Text ellipsis={{ tooltip: attachment.name }} style={{ fontSize: 13 }}>
                        {attachment.name}
                      </Typography.Text>
                      <Typography.Text
                        type="secondary"
                        ellipsis
                        className="ui-text-meta"
                        title={attachment.mime}
                      >
                        {attachmentTypeLabel(attachment)}
                        {attachment.size > 0 ? ` · ${formatBytes(attachment.size)}` : ''}
                      </Typography.Text>
                    </Flex>
                    <EyeOutlined style={{ color: token.colorTextTertiary, flex: 'none' }} />
                  </Flex>
                </Card>
              </a>
            );
          }
          return (
            <a
              key={attachment.id}
              href={attachment.url}
              download={attachment.name}
              title={`下载 ${attachment.name}`}
              aria-label={`下载 ${attachment.name}`}
              style={{ color: 'inherit', textDecoration: 'none', maxWidth: '100%' }}
            >
              <Card
                size="small"
                hoverable
                className="attachment-file-card"
                style={{ width: compact ? 220 : 280, maxWidth: '100%' }}
                styles={{ body: { padding: '8px 10px' } }}
              >
                <Flex align="center" gap={10}>
                  <Avatar
                    shape="square"
                    size={34}
                    icon={fileIcon(kind)}
                    style={{
                      background: token.colorFillTertiary,
                      color: token.colorTextSecondary,
                      flex: 'none',
                    }}
                  />
                  <Flex vertical gap={0} flex={1} style={{ minWidth: 0 }}>
                    <Typography.Text ellipsis={{ tooltip: attachment.name }} style={{ fontSize: 13 }}>
                      {attachment.name}
                    </Typography.Text>
                    <Typography.Text
                      type="secondary"
                      ellipsis
                      className="ui-text-meta"
                      title={attachment.mime}
                    >
                      {attachmentTypeLabel(attachment)}
                      {attachment.size > 0 ? ` · ${formatBytes(attachment.size)}` : ''}
                    </Typography.Text>
                  </Flex>
                  <DownloadOutlined style={{ color: token.colorTextTertiary, flex: 'none' }} />
                </Flex>
              </Card>
            </a>
          );
        })}
      </Flex>
      {preview && (
        <Suspense fallback={<AttachmentPreviewFallback />}>
          <AttachmentPreviewModal
            attachment={preview}
            gallery={imageGallery}
            onGalleryChange={(next) => setPreview(next)}
            onClose={() => setPreview(null)}
          />
        </Suspense>
      )}
    </>
  );
}

export function AttachmentGrid({
  attachments,
  compact = false,
}: {
  attachments?: AttachmentInfo[];
  compact?: boolean;
}) {
  const resetKey = (attachments ?? [])
    .map((attachment) => `${attachment.id}:${attachment.url ?? ''}`)
    .join('|');
  return (
    <ErrorBoundary
      compact
      scope="attachments"
      title="附件区域渲染失败"
      description="该附件暂时无法展示，可重试或继续其他操作。"
      resetKey={resetKey}
    >
      <AttachmentGridContent attachments={attachments} compact={compact} />
    </ErrorBoundary>
  );
}
