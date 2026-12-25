import {
  Children,
  cloneElement,
  isValidElement,
  useEffect,
  useMemo,
  useState,
  type ReactElement,
  type ReactNode,
} from 'react';
import { DownloadOutlined } from '@ant-design/icons';
import { Image } from 'antd';
import { formatBytes } from './format';
import type { AttachmentInfo, AttachmentPreviewKind } from './types';

function previewKindOf(attachment: AttachmentInfo): AttachmentPreviewKind | undefined {
  return attachment.previewKind ?? (attachment.kind === 'image' ? 'image' : undefined);
}

function sameAttachment(a: AttachmentInfo, b: AttachmentInfo): boolean {
  return a === b || (a.id === b.id && a.url === b.url);
}

export function ImagePreviewModal({
  attachment,
  gallery,
  onGalleryChange,
  onClose,
}: {
  attachment: AttachmentInfo;
  gallery?: AttachmentInfo[];
  onGalleryChange?: (attachment: AttachmentInfo) => void;
  onClose: () => void;
}) {
  const [open, setOpen] = useState(true);
  const images = useMemo(() => {
    const list = (gallery ?? []).filter(
      (item) => previewKindOf(item) === 'image' && Boolean(item.url),
    );
    if (!list.some((item) => sameAttachment(item, attachment))) {
      list.unshift(attachment);
    }
    return list;
  }, [attachment, gallery]);
  const attachmentIndex = Math.max(
    0,
    images.findIndex((item) => sameAttachment(item, attachment)),
  );
  // When a parent gallery controller is present it owns the active attachment.
  // Without one, navigate locally so switching still works for standalone callers.
  const [localIndex, setLocalIndex] = useState(attachmentIndex);
  const currentIndex = onGalleryChange
    ? attachmentIndex
    : Math.min(Math.max(localIndex, 0), Math.max(0, images.length - 1));
  const currentImage = images[currentIndex] ?? attachment;

  const handleChange = (next: number) => {
    setLocalIndex(next);
    const nextImage = images[next];
    if (nextImage && !sameAttachment(nextImage, attachment)) {
      onGalleryChange?.(nextImage);
    }
  };

  const renderFooter = (originalNode: ReactElement, current: number): ReactNode => {
    const target = images[current] ?? currentImage;
    const actionsNode = isValidElement<{ children?: ReactNode }>(originalNode)
      ? cloneElement(
          originalNode,
          {},
          ...Children.toArray(originalNode.props.children),
          <a
            key="download"
            className="ant-image-preview-actions-action attachment-preview-download-action"
            href={target.url}
            download={target.name}
            title={`下载 ${target.name}`}
            aria-label={`下载 ${target.name}`}
            onClick={(event) => event.stopPropagation()}
          >
            <DownloadOutlined />
          </a>,
        )
      : originalNode;
    return (
      <div className="attachment-image-preview-footer">
        <div className="attachment-image-preview-meta">
          <span className="attachment-image-preview-name" title={target.name}>
            {target.name}
          </span>
          <span className="attachment-image-preview-info">
            {target.mime}
            {target.size > 0 ? ` · ${formatBytes(target.size)}` : ''}
          </span>
        </div>
        <div className="attachment-image-preview-actions">{actionsNode}</div>
      </div>
    );
  };

  // Ant Design's image preview toolbar ships hard-coded English aria-labels
  // (zoomIn, rotateLeft, ...) and leaves its close / prev-next buttons
  // unlabeled. Localize them on the portal DOM as soon as the preview mounts.
  useEffect(() => {
    if (!open) return;
    const TOOLBAR_LABELS: Record<string, string> = {
      zoomIn: '放大',
      zoomOut: '缩小',
      rotateLeft: '向左旋转',
      rotateRight: '向右旋转',
      flipX: '水平翻转',
      flipY: '垂直翻转',
      prev: '上一张',
      next: '下一张',
    };
    const findScope = () =>
      document.querySelector<HTMLElement>('.attachment-image-preview-overlay');
    let scope = findScope();
    const apply = () => {
      const target = scope ?? findScope();
      if (!target) return;
      target
        .querySelectorAll<HTMLElement>('.ant-image-preview-actions-action')
        .forEach((element) => {
          const label = element.getAttribute('aria-label') ?? '';
          const localized = TOOLBAR_LABELS[label];
          if (localized) element.setAttribute('aria-label', localized);
        });
      const close = target.querySelector<HTMLElement>('.ant-image-preview-close');
      if (close && !close.getAttribute('aria-label')) {
        close.setAttribute('aria-label', '关闭图片预览');
      }
      const prev = target.querySelector<HTMLElement>('.ant-image-preview-switch-prev');
      if (prev && !prev.getAttribute('aria-label')) prev.setAttribute('aria-label', '上一张');
      const next = target.querySelector<HTMLElement>('.ant-image-preview-switch-next');
      if (next && !next.getAttribute('aria-label')) next.setAttribute('aria-label', '下一张');
    };
    apply();
    const observer = new MutationObserver((mutations) => {
      // Observe the preview overlay subtree when mounted; if the portal has not
      // attached yet (observing body), only react to preview-related mutations so
      // background chat streaming never triggers full-document queries.
      for (const mutation of mutations) {
        if (mutation.type === 'attributes') {
          const el = mutation.target as HTMLElement | null;
          const label = el?.getAttribute?.('aria-label') ?? '';
          if (TOOLBAR_LABELS[label]) {
            apply();
            return;
          }
          continue;
        }
        if (mutation.target instanceof Element && mutation.target.closest('.ant-image-preview')) {
          apply();
          return;
        }
        const related = [...Array.from(mutation.addedNodes), ...Array.from(mutation.removedNodes)].some(
          (node) =>
            node instanceof Element &&
            (node.classList.contains('ant-image-preview') ||
              node.classList.contains('attachment-image-preview-overlay') ||
              node.querySelector('.ant-image-preview, .attachment-image-preview-overlay') !== null),
        );
        if (related) {
          if (!scope || !scope.isConnected) scope = findScope();
          apply();
          return;
        }
      }
    });
    observer.observe(scope ?? document.body, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ['aria-label'],
    });
    return () => observer.disconnect();
  }, [open]);

  const previewConfig = {
    open,
    current: currentIndex,
    alt: currentImage.name,
    onOpenChange: (next: boolean) => {
      setOpen(next);
      if (!next) onClose();
    },
    onChange: handleChange,
    countRender: (current: number, total: number) =>
      total > 1 ? `${current} / ${total}` : null,
    actionsRender: (originalNode: ReactElement, info: { current?: number }) =>
      renderFooter(originalNode, info.current ?? currentIndex),
  };

  return (
    <Image.PreviewGroup
      items={images.map((item) => ({
        src: item.url,
        alt: item.name,
      }))}
      preview={previewConfig}
      classNames={{ popup: { root: 'attachment-image-preview-overlay' } }}
    />
  );
}
