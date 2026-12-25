import {
  Children,
  cloneElement,
  isValidElement,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactElement,
  type ReactNode,
} from 'react';
import {
  AudioOutlined,
  DownloadOutlined,
  EyeOutlined,
  FileExcelOutlined,
  FileImageOutlined,
  FilePdfOutlined,
  FileTextOutlined,
  FileWordOutlined,
  VideoCameraOutlined,
} from '@ant-design/icons';
import { Alert, Button, Flex, Image, Modal, Spin, Tabs, Typography, theme } from 'antd';
import CodeMirror, { type Extension } from '@uiw/react-codemirror';
import { LanguageDescription } from '@codemirror/language';
import { languages } from '@codemirror/language-data';
import { JsonView, darkStyles, defaultStyles } from 'react-json-view-lite';
import 'react-json-view-lite/dist/index.css';
import type { PDFDocumentProxy } from 'pdfjs-dist';
import { Markdown } from './Markdown';
import { formatBytes } from './format';
import { describeError } from './utils/errors';
import type { AttachmentInfo, AttachmentPreviewKind } from './types';

const TEXT_PREVIEW_BYTES = 256 * 1024;

type LoadState<T> =
  | { status: 'loading' }
  | ({ status: 'ready' } & T)
  | { status: 'error'; message: string };

function isDarkTheme(): boolean {
  return document.documentElement.dataset.theme === 'dark';
}

function previewIcon(kind: AttachmentPreviewKind | undefined) {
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
    default:
      return <FileTextOutlined />;
  }
}

function useAttachmentBinary(attachment: AttachmentInfo) {
  const [state, setState] = useState<LoadState<{ buffer: ArrayBuffer }>>({
    status: 'loading',
  });
  useEffect(() => {
    const controller = new AbortController();
    let active = true;
    void (async () => {
      try {
        const response = await fetch(attachment.url, {
          credentials: 'same-origin',
          signal: controller.signal,
        });
        if (!response.ok) throw new Error(`读取失败 (${response.status})`);
        const buffer = await response.arrayBuffer();
        if (active) setState({ status: 'ready', buffer });
      } catch (error) {
        if (active && !controller.signal.aborted) {
          setState({ status: 'error', message: describeError(error, '读取文件失败') });
        }
      }
    })();
    return () => {
      active = false;
      controller.abort();
    };
  }, [attachment.url]);
  return state;
}

function useAttachmentText(attachment: AttachmentInfo) {
  const [state, setState] =
    useState<LoadState<{ text: string; truncated: boolean }>>({ status: 'loading' });
  useEffect(() => {
    const controller = new AbortController();
    let active = true;
    const capped = attachment.size > TEXT_PREVIEW_BYTES;
    const headers: HeadersInit | undefined = capped
      ? { Range: `bytes=0-${TEXT_PREVIEW_BYTES - 1}` }
      : undefined;
    void (async () => {
      try {
        const response = await fetch(attachment.url, {
          credentials: 'same-origin',
          headers,
          signal: controller.signal,
        });
        if (!response.ok) throw new Error(`读取失败 (${response.status})`);
        const raw = await response.text();
        const truncated = response.status === 206 || raw.length > TEXT_PREVIEW_BYTES;
        const text = truncated ? raw.slice(0, TEXT_PREVIEW_BYTES) : raw;
        if (active) setState({ status: 'ready', text, truncated });
      } catch (error) {
        if (active && !controller.signal.aborted) {
          setState({ status: 'error', message: describeError(error, '读取文件失败') });
        }
      }
    })();
    return () => {
      active = false;
      controller.abort();
    };
  }, [attachment.url, attachment.size]);
  return state;
}

function PreviewLoading() {
  return (
    <Flex className="attachment-preview-loading" align="center" justify="center">
      <Spin description="正在加载预览…" />
    </Flex>
  );
}

function PreviewError({ message }: { message: string }) {
  return (
    <Alert
      type="error"
      showIcon
      title="无法预览此文件"
      description={message}
      className="attachment-preview-error"
    />
  );
}

function PdfPreview({ attachment }: { attachment: AttachmentInfo }) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [state, setState] = useState<
    { status: 'loading' } | { status: 'ready' } | { status: 'error'; message: string }
  >({ status: 'loading' });
  useEffect(() => {
    const controller = new AbortController();
    let active = true;
    let pdf: PDFDocumentProxy | null = null;
    let destroyPdf: (() => void) | null = null;
    let observer: IntersectionObserver | null = null;
    const activeRenderTasks = new Set<{ cancel: () => void }>();
    const pending: Array<{ pageNumber: number; shell: HTMLElement }> = [];
    const scheduled = new Set<number>();
    let renderingCount = 0;
    const host = containerRef.current;
    const scrollRoot = host?.closest<HTMLElement>('.attachment-pdf-viewer') ?? null;

    const pageWidth = () => Math.min(Math.max(host?.clientWidth || 760, 320), 960);

    const renderPage = async (pageNumber: number, shell: HTMLElement) => {
      try {
        if (!active || !pdf) return;
        const page = await pdf.getPage(pageNumber);
        if (!active) return;
        const base = page.getViewport({ scale: 1 });
        const scale = pageWidth() / base.width;
        const ratio = Math.min(window.devicePixelRatio || 1, 2);
        const viewport = page.getViewport({ scale: scale * ratio });
        const canvas = document.createElement('canvas');
        canvas.className = 'attachment-pdf-page';
        canvas.setAttribute('aria-hidden', 'true');
        canvas.width = Math.max(1, Math.floor(viewport.width));
        canvas.height = Math.max(1, Math.floor(viewport.height));
        const context = canvas.getContext('2d');
        if (!context) throw new Error('无法创建 PDF 画布');
        const renderTask = page.render({ canvasContext: context, canvas, viewport });
        activeRenderTasks.add(renderTask);
        try {
          await renderTask.promise;
        } finally {
          activeRenderTasks.delete(renderTask);
        }
        if (!active) return;
        shell.replaceChildren(canvas);
        shell.style.minHeight = '0';
      } catch (error) {
        if (!active || (error as { name?: string } | null)?.name === 'RenderingCancelledException') {
          return;
        }
        shell.textContent = '页面渲染失败';
      }
    };

    const pumpQueue = () => {
      while (active && renderingCount < 2 && pending.length > 0) {
        const next = pending.shift();
        if (!next) break;
        renderingCount += 1;
        void renderPage(next.pageNumber, next.shell).finally(() => {
          renderingCount -= 1;
          pumpQueue();
        });
      }
    };

    const schedulePage = (pageNumber: number, shell: HTMLElement) => {
      if (scheduled.has(pageNumber)) return;
      scheduled.add(pageNumber);
      pending.push({ pageNumber, shell });
      pumpQueue();
    };

    void (async () => {
      try {
        const response = await fetch(attachment.url, {
          credentials: 'same-origin',
          signal: controller.signal,
        });
        if (!response.ok) throw new Error(`读取失败 (${response.status})`);
        const data = new Uint8Array(await response.arrayBuffer());
        const [pdfjsLib, workerModule] = await Promise.all([
          import('pdfjs-dist'),
          import('pdfjs-dist/build/pdf.worker.min.mjs?url'),
        ]);
        if (!active) return;
        pdfjsLib.GlobalWorkerOptions.workerSrc = workerModule.default;
        const pdfjsBase = __PDFJS_ASSET_BASE__;
        const loadingTask = pdfjsLib.getDocument({
          data,
          cMapUrl: `${pdfjsBase}/cmaps/`,
          cMapPacked: true,
          standardFontDataUrl: `${pdfjsBase}/standard_fonts/`,
          wasmUrl: `${pdfjsBase}/wasm/`,
          iccUrl: `${pdfjsBase}/iccs/`,
          disableWorkerRendering: true,
        });
        destroyPdf = () => {
          void loadingTask.destroy();
        };
        pdf = await loadingTask.promise;
        if (!active) return;
        if (!host) throw new Error('预览容器不可用');
        host.replaceChildren();
        const shells: HTMLElement[] = [];
        for (let pageNumber = 1; pageNumber <= pdf.numPages; pageNumber += 1) {
          const shell = document.createElement('div');
          shell.className = 'attachment-pdf-page-shell';
          shell.dataset.pageNumber = String(pageNumber);
          shell.setAttribute('role', 'img');
          shell.setAttribute('aria-label', `PDF 第 ${pageNumber} 页，共 ${pdf.numPages} 页`);
          shell.textContent = `第 ${pageNumber} 页`;
          host.appendChild(shell);
          shells.push(shell);
        }
        if (typeof IntersectionObserver === 'undefined') {
          for (const shell of shells) {
            schedulePage(Number(shell.dataset.pageNumber), shell);
          }
        } else {
          observer = new IntersectionObserver(
            (entries) => {
              for (const entry of entries) {
                if (!entry.isIntersecting) continue;
                const shell = entry.target as HTMLElement;
                observer?.unobserve(shell);
                const pageNumber = Number(shell.dataset.pageNumber);
                if (Number.isFinite(pageNumber)) schedulePage(pageNumber, shell);
              }
            },
            { root: scrollRoot, rootMargin: '800px 0px' },
          );
          for (const shell of shells) observer.observe(shell);
        }
        if (active) setState({ status: 'ready' });
      } catch (error) {
        if (active && !controller.signal.aborted) {
          host?.replaceChildren();
          setState({ status: 'error', message: describeError(error, '读取文件失败') });
        }
      }
    })();
    return () => {
      active = false;
      observer?.disconnect();
      for (const task of activeRenderTasks) task.cancel();
      activeRenderTasks.clear();
      controller.abort();
      host?.replaceChildren();
      destroyPdf?.();
    };
  }, [attachment.url]);
  return (
    <div
      className="attachment-pdf-viewer"
      tabIndex={0}
      role="region"
      aria-label="PDF 文档预览，可滚动阅读"
    >
      {state.status === 'loading' && <PreviewLoading />}
      {state.status === 'error' && <PreviewError message={state.message} />}
      <div ref={containerRef} className="attachment-pdf-pages" aria-label="PDF 页面列表" role="group" />
    </div>
  );
}

function DocxPreview({ attachment }: { attachment: AttachmentInfo }) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const [state, setState] = useState<
    { status: 'loading' } | { status: 'ready' } | { status: 'error'; message: string }
  >({ status: 'loading' });
  useEffect(() => {
    const controller = new AbortController();
    let active = true;
    const host = containerRef.current;
    void (async () => {
      try {
        const response = await fetch(attachment.url, {
          credentials: 'same-origin',
          signal: controller.signal,
        });
        if (!response.ok) throw new Error(`读取失败 (${response.status})`);
        const buffer = await response.arrayBuffer();
        const { renderAsync } = await import('docx-preview');
        if (!active) return;
        if (!host) throw new Error('预览容器不可用');
        host.replaceChildren();
        await renderAsync(buffer, host, undefined, {
          className: 'docx',
          inWrapper: true,
          breakPages: true,
          ignoreLastRenderedPageBreak: false,
          useBase64URL: true,
          renderHeaders: true,
          renderFooters: true,
          renderFootnotes: true,
          renderEndnotes: true,
        });
        if (active) setState({ status: 'ready' });
      } catch (error) {
        if (active && !controller.signal.aborted) {
          host?.replaceChildren();
          setState({ status: 'error', message: describeError(error, '读取文件失败') });
        }
      }
    })();
    return () => {
      active = false;
      controller.abort();
      host?.replaceChildren();
    };
  }, [attachment.url]);
  return (
    <div
      className="attachment-docx-viewer"
      tabIndex={0}
      role="region"
      aria-label="Word 文档预览，可滚动阅读"
    >
      {state.status === 'loading' && <PreviewLoading />}
      {state.status === 'error' && <PreviewError message={state.message} />}
      <div ref={containerRef} className="attachment-docx-pages" />
    </div>
  );
}

function SpreadsheetPreview({ attachment }: { attachment: AttachmentInfo }) {
  const binary = useAttachmentBinary(attachment);
  const [workbook, setWorkbook] = useState<
    LoadState<{ sheets: { name: string; html: string }[] }>
  >({ status: 'loading' });
  useEffect(() => {
    if (binary.status !== 'ready') return;
    let active = true;
    void (async () => {
      try {
        const XLSX = await import('xlsx');
        const parsed = XLSX.read(new Uint8Array(binary.buffer), {
          type: 'array',
          cellDates: true,
          cellStyles: true,
        });
        const sheets = parsed.SheetNames.map((name) => ({
          name,
          html: XLSX.utils.sheet_to_html(parsed.Sheets[name]),
        }));
        if (active) setWorkbook({ status: 'ready', sheets });
      } catch (error) {
        if (active) setWorkbook({ status: 'error', message: describeError(error, '读取文件失败') });
      }
    })();
    return () => {
      active = false;
    };
  }, [binary]);
  if (binary.status === 'error') return <PreviewError message={binary.message} />;
  if (workbook.status === 'loading') return <PreviewLoading />;
  if (workbook.status === 'error') return <PreviewError message={workbook.message} />;
  if (workbook.sheets.length === 0) {
    return <PreviewError message="工作簿中没有可显示的工作表" />;
  }
  if (workbook.sheets.length === 1) {
    return (
      <div className="attachment-sheet-preview">
        <div
          className="attachment-sheet-scroll"
          tabIndex={0}
          role="region"
          aria-label="工作表数据，可滚动查看"
        >
          <div
            className="attachment-sheet-table"
            dangerouslySetInnerHTML={{ __html: workbook.sheets[0].html }}
          />
        </div>
      </div>
    );
  }
  return (
    <div className="attachment-sheet-preview">
      <Tabs
        size="small"
        items={workbook.sheets.map((sheet, index) => ({
          key: String(index),
          label: sheet.name || `工作表 ${index + 1}`,
          children: (
            <div
              className="attachment-sheet-scroll"
              tabIndex={0}
              role="region"
              aria-label={`工作表 ${sheet.name || index + 1} 数据，可滚动查看`}
            >
              <div
                className="attachment-sheet-table"
                dangerouslySetInnerHTML={{ __html: sheet.html }}
              />
            </div>
          ),
        }))}
      />
    </div>
  );
}

function CodePreview({
  filename,
  value,
}: {
  filename: string;
  value: string;
}) {
  const [extensions, setExtensions] = useState<Extension[]>([]);
  const viewerRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    let active = true;
    const description = LanguageDescription.matchFilename(languages, filename);
    if (!description) return;
    void description
      .load()
      .then((support) => {
        if (active) setExtensions([support]);
      })
      .catch(() => {
        if (active) setExtensions([]);
      });
    return () => {
      active = false;
    };
  }, [filename]);
  // Read-only CodeMirror sets contenteditable=false (not focusable), so the
  // wrapper handles reading keys and scrolls the viewer via the keyboard.
  const handleKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    const scroller = viewerRef.current?.querySelector<HTMLElement>('.cm-scroller');
    if (!scroller) return;
    let delta = 0;
    switch (event.key) {
      case 'ArrowDown':
        delta = 48;
        break;
      case 'ArrowUp':
        delta = -48;
        break;
      case 'PageDown':
        delta = scroller.clientHeight * 0.9;
        break;
      case 'PageUp':
        delta = -scroller.clientHeight * 0.9;
        break;
      case 'Home':
        delta = -scroller.scrollHeight;
        break;
      case 'End':
        delta = scroller.scrollHeight;
        break;
      default:
        return;
    }
    event.preventDefault();
    scroller.scrollBy({ top: delta });
  };
  return (
    // oxlint-disable-next-line jsx-a11y/no-noninteractive-element-interactions -- focusable read-only scroll region captures reading keys for CodeMirror
    <div
      className="attachment-text-viewer"
      ref={viewerRef}
      tabIndex={0}
      role="region"
      aria-label={`代码预览：${filename}，使用方向键或 PageUp/PageDown 滚动`}
      onKeyDown={handleKeyDown}
    >
      <CodeMirror
        value={value}
        readOnly
        editable={false}
        maxHeight="68vh"
        theme={isDarkTheme() ? 'dark' : 'light'}
        extensions={extensions}
        basicSetup={{
          lineNumbers: true,
          foldGutter: true,
          highlightActiveLine: false,
          highlightActiveLineGutter: false,
          autocompletion: false,
          closeBrackets: false,
        }}
      />
    </div>
  );
}

function expandJsonTopLevels(level: number): boolean {
  return level < 2;
}

function TextPreview({ attachment }: { attachment: AttachmentInfo }) {
  const state = useAttachmentText(attachment);
  const name = attachment.name.toLowerCase();
  const isMarkdown = name.endsWith('.md') || name.endsWith('.markdown');
  const isJson = name.endsWith('.json') || attachment.mime === 'application/json';
  const parsedJson = useMemo(() => {
    if (!isJson || state.status !== 'ready' || state.truncated) return null;
    try {
      const value: unknown = JSON.parse(state.text);
      if (typeof value === 'object' && value !== null) {
        return Array.isArray(value)
          ? { value: value as unknown[] }
          : { value: value as Record<string, unknown> };
      }
    } catch {
      return null;
    }
    return null;
  }, [isJson, state]);

  if (state.status === 'loading') return <PreviewLoading />;
  if (state.status === 'error') return <PreviewError message={state.message} />;

  let content;
  if (isMarkdown) {
    content = (
      <div
        className="attachment-markdown-preview"
        tabIndex={0}
        role="region"
        aria-label="Markdown 文档预览，可滚动阅读"
      >
        <Markdown text={state.text} />
      </div>
    );
  } else if (parsedJson) {
    content = (
      <div className="attachment-json-preview">
        <JsonView
          data={parsedJson.value}
          style={isDarkTheme() ? darkStyles : defaultStyles}
          shouldExpandNode={expandJsonTopLevels}
          clickToExpandNode
          aria-label="JSON 预览"
        />
      </div>
    );
  } else {
    content = <CodePreview key={attachment.id} filename={attachment.name} value={state.text} />;
  }

  return (
    <Flex vertical gap={8}>
      {content}
      {state.truncated && (
        <Typography.Text type="secondary" className="attachment-preview-note">
          文件较大，仅预览前 256 KB；完整内容请下载或在新标签页打开。
        </Typography.Text>
      )}
    </Flex>
  );
}

function MediaPreview({ attachment }: { attachment: AttachmentInfo }) {
  if (attachment.previewKind === 'audio') {
    return (
      <div className="attachment-media-preview">
        <audio className="attachment-audio" controls preload="metadata" src={attachment.url} />
      </div>
    );
  }
  return (
    <div className="attachment-media-preview">
      <video
        className="attachment-video"
        controls
        playsInline
        preload="metadata"
        src={attachment.url}
      />
    </div>
  );
}

function previewKindOf(attachment: AttachmentInfo): AttachmentPreviewKind | undefined {
  return attachment.previewKind ?? (attachment.kind === 'image' ? 'image' : undefined);
}

function sameAttachment(a: AttachmentInfo, b: AttachmentInfo): boolean {
  return a === b || (a.id === b.id && a.url === b.url);
}

function ImagePreviewModal({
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
    const apply = () => {
      const scope = document.querySelector<HTMLElement>(
        '.attachment-image-preview-overlay',
      );
      if (!scope) return;
      scope
        .querySelectorAll<HTMLElement>('.ant-image-preview-actions-action')
        .forEach((element) => {
          const label = element.getAttribute('aria-label') ?? '';
          const localized = TOOLBAR_LABELS[label];
          if (localized) element.setAttribute('aria-label', localized);
        });
      const close = scope.querySelector<HTMLElement>('.ant-image-preview-close');
      if (close && !close.getAttribute('aria-label')) {
        close.setAttribute('aria-label', '关闭图片预览');
      }
      const prev = scope.querySelector<HTMLElement>('.ant-image-preview-switch-prev');
      if (prev && !prev.getAttribute('aria-label')) prev.setAttribute('aria-label', '上一张');
      const next = scope.querySelector<HTMLElement>('.ant-image-preview-switch-next');
      if (next && !next.getAttribute('aria-label')) next.setAttribute('aria-label', '下一张');
    };
    apply();
    const observer = new MutationObserver(apply);
    observer.observe(document.body, { childList: true, subtree: true });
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

function PreviewBody({ attachment }: { attachment: AttachmentInfo }) {
  const kind = previewKindOf(attachment);
  switch (kind) {
    case 'image':
      return <PreviewError message="图片地址不可用" />;
    case 'audio':
    case 'video':
      return <MediaPreview attachment={attachment} />;
    case 'pdf':
      return <PdfPreview attachment={attachment} />;
    case 'docx':
      return <DocxPreview attachment={attachment} />;
    case 'spreadsheet':
      return <SpreadsheetPreview attachment={attachment} />;
    case 'text':
      return <TextPreview attachment={attachment} />;
    default:
      return <PreviewError message="暂不支持预览此格式" />;
  }
}

export function AttachmentPreviewModal({
  attachment,
  onClose,
  gallery,
  onGalleryChange,
}: {
  attachment: AttachmentInfo | null;
  onClose: () => void;
  /** Optional sibling images so the image preview can switch between them. */
  gallery?: AttachmentInfo[];
  onGalleryChange?: (attachment: AttachmentInfo) => void;
}) {
  const { token } = theme.useToken();
  const kind = attachment ? previewKindOf(attachment) : undefined;

  if (attachment && kind === 'image' && attachment.url) {
    return (
      <ImagePreviewModal
        attachment={attachment}
        gallery={gallery}
        onGalleryChange={onGalleryChange}
        onClose={onClose}
      />
    );
  }

  const width =
    kind === 'spreadsheet' || kind === 'pdf'
      ? 960
      : kind === 'video'
        ? 900
        : kind === 'text' || kind === 'docx'
          ? 840
          : 640;
  const canOpenInTab =
    kind === 'audio' || kind === 'video' || kind === 'pdf' || kind === 'text';

  return (
    <Modal
      open={attachment !== null}
      title={
        attachment ? (
          <Flex align="center" gap={8} className="attachment-preview-title">
            <span style={{ color: token.colorTextSecondary, flex: 'none' }}>
              {previewIcon(kind)}
            </span>
            <Typography.Text
              ellipsis={{ tooltip: attachment.name }}
              style={{ fontSize: 15, fontWeight: 600 }}
            >
              {attachment.name}
            </Typography.Text>
          </Flex>
        ) : null
      }
      footer={
        attachment ? (
          <Flex align="center" justify="space-between" gap={8} wrap="wrap">
            <Typography.Text type="secondary" className="ui-text-meta">
              {attachment.mime}
              {attachment.size > 0 ? ` · ${formatBytes(attachment.size)}` : ''}
            </Typography.Text>
            <Flex gap={8} wrap="wrap">
              {canOpenInTab && (
                <Button
                  href={attachment.url}
                  target="_blank"
                  rel="noopener noreferrer"
                  icon={<EyeOutlined />}
                >
                  新标签页打开
                </Button>
              )}
              <Button
                href={attachment.url}
                download={attachment.name}
                icon={<DownloadOutlined />}
              >
                下载
              </Button>
            </Flex>
          </Flex>
        ) : null
      }
      centered
      destroyOnHidden
      width={width}
      className="attachment-preview-modal"
      onCancel={onClose}
      styles={{ body: { paddingTop: 4 } }}
    >
      {attachment && <PreviewBody key={attachment.id} attachment={attachment} />}
    </Modal>
  );
}
