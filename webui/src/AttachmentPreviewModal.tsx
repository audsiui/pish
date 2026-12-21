import { useEffect, useMemo, useRef, useState } from 'react';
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
import { Alert, Button, Flex, Modal, Spin, Tabs, Typography, theme } from 'antd';
import CodeMirror, { type Extension } from '@uiw/react-codemirror';
import { LanguageDescription } from '@codemirror/language';
import { languages } from '@codemirror/language-data';
import { JsonView, darkStyles, defaultStyles } from 'react-json-view-lite';
import 'react-json-view-lite/dist/index.css';
import type { PDFDocumentProxy } from 'pdfjs-dist';
import { Markdown } from './Markdown';
import type { AttachmentInfo, AttachmentPreviewKind } from './types';

const TEXT_PREVIEW_BYTES = 256 * 1024;

type LoadState<T> =
  | { status: 'loading' }
  | ({ status: 'ready' } & T)
  | { status: 'error'; message: string };

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : '读取文件失败';
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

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
          setState({ status: 'error', message: errorMessage(error) });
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
          setState({ status: 'error', message: errorMessage(error) });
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
      message="无法预览此文件"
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
    const host = containerRef.current;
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
        const loadingTask = pdfjsLib.getDocument({
          data,
          cMapUrl: '/pdfjs/cmaps/',
          cMapPacked: true,
          standardFontDataUrl: '/pdfjs/standard_fonts/',
          wasmUrl: '/pdfjs/wasm/',
          iccUrl: '/pdfjs/iccs/',
          disableWorkerRendering: true,
        });
        destroyPdf = () => {
          void loadingTask.destroy();
        };
        pdf = await loadingTask.promise;
        if (!active) return;
        if (!host) throw new Error('预览容器不可用');
        host.replaceChildren();
        const maxWidth = Math.min(Math.max(host.clientWidth || 760, 320), 960);
        const ratio = window.devicePixelRatio || 1;
        for (let pageNumber = 1; pageNumber <= pdf.numPages; pageNumber += 1) {
          if (!active) break;
          const page = await pdf.getPage(pageNumber);
          const base = page.getViewport({ scale: 1 });
          const scale = maxWidth / base.width;
          const viewport = page.getViewport({ scale: scale * ratio });
          const canvas = document.createElement('canvas');
          canvas.className = 'attachment-pdf-page';
          canvas.width = Math.max(1, Math.floor(viewport.width));
          canvas.height = Math.max(1, Math.floor(viewport.height));
          const context = canvas.getContext('2d');
          if (!context) throw new Error('无法创建 PDF 画布');
          host.appendChild(canvas);
          await page.render({ canvasContext: context, canvas, viewport }).promise;
        }
        if (active) setState({ status: 'ready' });
      } catch (error) {
        if (active && !controller.signal.aborted) {
          host?.replaceChildren();
          setState({ status: 'error', message: errorMessage(error) });
        }
      }
    })();
    return () => {
      active = false;
      controller.abort();
      host?.replaceChildren();
      destroyPdf?.();
    };
  }, [attachment.url]);
  return (
    <div className="attachment-pdf-viewer">
      {state.status === 'loading' && <PreviewLoading />}
      {state.status === 'error' && <PreviewError message={state.message} />}
      <div ref={containerRef} className="attachment-pdf-pages" />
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
          setState({ status: 'error', message: errorMessage(error) });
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
    <div className="attachment-docx-viewer">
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
        if (active) setWorkbook({ status: 'error', message: errorMessage(error) });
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
        <div className="attachment-sheet-scroll">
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
            <div className="attachment-sheet-scroll">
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
  return (
    <div className="attachment-text-viewer">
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
      <div className="attachment-markdown-preview">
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

function PreviewBody({ attachment }: { attachment: AttachmentInfo }) {
  const kind = attachment.previewKind ?? (attachment.kind === 'image' ? 'image' : undefined);
  switch (kind) {
    case 'image':
      return (
        <div className="attachment-media-preview">
          <img className="attachment-image-full" src={attachment.url} alt={attachment.name} />
        </div>
      );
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
}: {
  attachment: AttachmentInfo | null;
  onClose: () => void;
}) {
  const { token } = theme.useToken();
  const kind = attachment
    ? (attachment.previewKind ?? (attachment.kind === 'image' ? 'image' : undefined))
    : undefined;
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
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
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
