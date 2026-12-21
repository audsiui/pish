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
import type { AttachmentInfo, AttachmentPreviewKind } from './types';

const AttachmentPreviewModal = lazy(() =>
  import('./AttachmentPreviewModal').then((module) => ({
    default: module.AttachmentPreviewModal,
  })),
);

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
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

export function AttachmentGrid({
  attachments,
  compact = false,
}: {
  attachments?: AttachmentInfo[];
  compact?: boolean;
}) {
  const { token } = theme.useToken();
  const [preview, setPreview] = useState<AttachmentInfo | null>(null);
  if (!attachments || attachments.length === 0) return null;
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
                style={{ width: compact ? 112 : 164 }}
                styles={{ body: { padding: 6 } }}
              >
                <Flex vertical gap={6}>
                  <Image
                    className="attachment-image"
                    src={attachment.url}
                    alt={attachment.name}
                    width={compact ? 98 : 150}
                    height={compact ? 98 : 150}
                    loading="lazy"
                    decoding="async"
                    fetchPriority="low"
                    style={{ borderRadius: token.borderRadius, objectFit: 'cover' }}
                    preview={{ mask: '查看' }}
                  />
                  <Flex vertical gap={0}>
                    <Typography.Text ellipsis={{ tooltip: attachment.name }} style={{ fontSize: 12 }}>
                      {attachment.name}
                    </Typography.Text>
                    {attachment.size > 0 && (
                      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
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
                style={{ width: compact ? 220 : 280 }}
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
                    <Typography.Text type="secondary" ellipsis style={{ fontSize: 12 }}>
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
                style={{ color: 'inherit', textDecoration: 'none' }}
              >
                <Card
                  size="small"
                  hoverable
                  className="attachment-file-card"
                  style={{ width: compact ? 220 : 280 }}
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
                      <Typography.Text type="secondary" ellipsis style={{ fontSize: 12 }}>
                        {attachment.mime}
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
              style={{ color: 'inherit', textDecoration: 'none' }}
            >
              <Card
                size="small"
                hoverable
                className="attachment-file-card"
                style={{ width: compact ? 220 : 280 }}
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
                    <Typography.Text type="secondary" ellipsis style={{ fontSize: 12 }}>
                      {attachment.mime}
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
        <Suspense fallback={null}>
          <AttachmentPreviewModal attachment={preview} onClose={() => setPreview(null)} />
        </Suspense>
      )}
    </>
  );
}
