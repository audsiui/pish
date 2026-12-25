import { Suspense, lazy } from 'react';
import { AttachmentPreviewFallback } from './AttachmentPreviewFallback';
import type { AttachmentInfo, AttachmentPreviewKind } from './types';
import type { AttachmentPreviewModalProps } from './AttachmentPreviewModal';

const LazyImagePreview = lazy(() =>
  import('./ImagePreviewModal').then((module) => ({
    default: module.ImagePreviewModal,
  })),
);

const LazyFullPreview = lazy(() =>
  import('./AttachmentPreviewModal').then((module) => ({
    default: module.AttachmentPreviewModal,
  })),
);

function previewKindOf(attachment: AttachmentInfo): AttachmentPreviewKind | undefined {
  return attachment.previewKind ?? (attachment.kind === 'image' ? 'image' : undefined);
}

export function AttachmentPreviewModal(props: AttachmentPreviewModalProps) {
  const { attachment } = props;
  const kind = attachment ? previewKindOf(attachment) : undefined;
  if (attachment && kind === 'image' && attachment.url) {
    return (
      <Suspense fallback={<AttachmentPreviewFallback />}>
        <LazyImagePreview
          attachment={attachment}
          gallery={props.gallery}
          onGalleryChange={props.onGalleryChange}
          onClose={props.onClose}
        />
      </Suspense>
    );
  }
  return (
    <Suspense fallback={<AttachmentPreviewFallback />}>
      <LazyFullPreview {...props} />
    </Suspense>
  );
}
