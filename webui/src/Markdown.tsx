import { lazy, memo, Suspense, useEffect, useState, type MouseEvent } from 'react';
import { createPortal } from 'react-dom';
import { App as AntdApp, Button } from 'antd';
import { CheckOutlined, CloseOutlined, CopyOutlined, PictureOutlined } from '@ant-design/icons';
import type { ComponentProps, StreamingOption } from '@ant-design/x-markdown';

// Markdown rendering is only needed once a conversation has assistant/system
// content; loading the parser lazily keeps it out of the chat-shell preload.
const XMarkdown = lazy(async () => {
  const module = await import('@ant-design/x-markdown');
  return { default: module.default };
});

/** Read a string prop/attribute from a parser node or React prop bag. */
function readString(source: unknown, key: string): string {
  if (typeof source !== 'object' || source === null || !(key in source)) return '';
  const value: unknown = Reflect.get(source, key);
  return typeof value === 'string' ? value : '';
}

/** Extract the plain text of an html-react-parser DOM node. */
function domText(node: unknown): string {
  if (typeof node !== 'object' || node === null) return '';
  if ('type' in node && node.type === 'text') {
    return readString(node, 'data');
  }
  if ('children' in node && Array.isArray(node.children)) {
    return node.children.map(domText).join('');
  }
  return '';
}

function CodeBlock({ code, lang }: { code: string; lang?: string }) {
  const { message } = AntdApp.useApp();
  const [copied, setCopied] = useState(false);
  const [highlightedHtml, setHighlightedHtml] = useState<string | null>(null);

  const canHighlight = Boolean(lang?.trim()) && code.length <= 20_000;
  const shownHtml = canHighlight ? highlightedHtml : null;

  useEffect(() => {
    let cancelled = false;
    const trimmedLang = lang?.trim() ?? '';
    if (!trimmedLang || code.length > 20_000) return;
    // Lazy-load highlight.js on demand; keep previous html until the new one is
    // ready so streaming updates never flash uncolored text.
    void import('./highlightCode')
      .then((module) => {
        if (!cancelled) setHighlightedHtml(module.highlightCodeToHtml(code, trimmedLang));
      })
      .catch(() => {
        if (!cancelled) setHighlightedHtml(null);
      });
    return () => {
      cancelled = true;
    };
  }, [code, lang]);

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(code);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1500);
    } catch {
      message.error('复制失败，请手动选择内容复制');
    }
  };
  return (
    <div className="md-code">
      <div className="md-code-head">
        <span className="md-code-lang">{lang || 'text'}</span>
        <Button
          type="text"
          size="small"
          className="md-copy-btn"
          icon={copied ? <CheckOutlined /> : <CopyOutlined />}
          onClick={() => void copy()}
          aria-label="复制代码"
        >
          {copied ? '已复制' : '复制'}
        </Button>
      </div>
      <pre>
        {shownHtml !== null ? (
          <code className="hljs" dangerouslySetInnerHTML={{ __html: shownHtml }} />
        ) : (
          <code>{code}</code>
        )}
      </pre>
    </div>
  );
}

function MarkdownPre({ domNode, lang: propLang }: ComponentProps) {
  const children = 'children' in domNode && Array.isArray(domNode.children)
    ? domNode.children
    : [];
  const first: unknown = children[0];
  const codeNode =
    typeof first === 'object' &&
    first !== null &&
    'name' in first &&
    first.name === 'code'
      ? first
      : null;
  const attribs = codeNode && 'attribs' in codeNode ? codeNode.attribs : undefined;
  const rawLang = readString(attribs, 'data-lang');
  const classLang = readString(attribs, 'class').match(
    /(?:^|\s)language-([^\s]+)/,
  )?.[1] ?? '';
  const lang = rawLang || classLang || (propLang ? propLang.trim().split(/\s+/)[0] : '');
  const text = codeNode ? domText(codeNode) : domText(domNode);
  return <CodeBlock code={text.replace(/\n$/, '')} lang={lang} />;
}

function MarkdownCode({ domNode }: ComponentProps) {
  return <code className="md-inline-code">{domText(domNode)}</code>;
}

function inlineContent(props: ComponentProps): { content: ComponentProps['children']; text: string } {
  const text = domText(props.domNode);
  const children = props.children;
  const hasChildren =
    children !== undefined &&
    children !== null &&
    !(Array.isArray(children) && children.length === 0);
  return { content: hasChildren ? children : text, text };
}

function MarkdownLink(props: ComponentProps) {
  const { message } = AntdApp.useApp();
  const href = readString(props, 'href');
  const { content, text } = inlineContent(props);

  if (/^(https?:\/\/|mailto:)/i.test(href)) {
    return (
      <a href={href} target="_blank" rel="noopener noreferrer">
        {content}
      </a>
    );
  }
  if (!href) return <span>{content}</span>;

  const copyPath = async () => {
    try {
      if (!navigator.clipboard?.writeText) throw new Error('clipboard unavailable');
      await navigator.clipboard.writeText(href);
      message.success(`已复制路径：${href.length > 48 ? `${href.slice(0, 48)}…` : href}`);
    } catch {
      message.info(href);
    }
  };

  const cleanText = text.trim();
  const normalizedHref = href.replace(/^\.\//, '');
  const normalizedText = cleanText.replace(/^\.\//, '');
  const textIsPathOrFilename =
    cleanText === '' ||
    normalizedText === normalizedHref ||
    normalizedHref.endsWith(`/${normalizedText}`);
  const shortHint = href.length > 32 ? `…${href.slice(-31)}` : href;

  return (
    <span
      className="md-link-local"
      role="button"
      tabIndex={0}
      title={`路径：${href}（点击复制）`}
      onClick={(event) => {
        event.preventDefault();
        event.stopPropagation();
        void copyPath();
      }}
      onKeyDown={(event) => {
        if (event.repeat || (event.key !== 'Enter' && event.key !== ' ')) return;
        event.preventDefault();
        event.stopPropagation();
        void copyPath();
      }}
    >
      {content}
      {!textIsPathOrFilename && <code className="md-link-href">{shortHint}</code>}
    </span>
  );
}

function MarkdownImage(props: ComponentProps) {
  const { message } = AntdApp.useApp();
  const src = readString(props, 'src');
  const alt = readString(props, 'alt');
  const [previewSrc, setPreviewSrc] = useState<string | null>(null);
  const allowed = /^(https?:\/\/|\/api\/|data:image\/)/i.test(src);

  useEffect(() => {
    if (!previewSrc) return;
    const previousOverflow = document.body.style.overflow;
    document.body.style.overflow = 'hidden';
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setPreviewSrc(null);
    };
    window.addEventListener('keydown', onKeyDown);
    return () => {
      document.body.style.overflow = previousOverflow;
      window.removeEventListener('keydown', onKeyDown);
    };
  }, [previewSrc]);

  if (allowed) {
    /* eslint-disable jsx-a11y/click-events-have-key-events, jsx-a11y/no-noninteractive-element-interactions, jsx-a11y/no-static-element-interactions */
    return (
      <>
        <img
          className="md-image"
          src={src}
          alt={alt}
          loading="lazy"
          referrerPolicy="no-referrer"
          decoding="async"
          fetchPriority="low"
          onClick={(event) => {
            event.preventDefault();
            event.stopPropagation();
            setPreviewSrc(src);
          }}
        />
        {previewSrc &&
          createPortal(
            <div
              className="md-image-preview-overlay"
              role="dialog"
              aria-modal="true"
              aria-label={alt || '图片预览'}
              onClick={() => setPreviewSrc(null)}
            >
              <img
                src={previewSrc}
                className="md-image-preview-full"
                alt={alt}
                referrerPolicy="no-referrer"
                onClick={(event) => event.stopPropagation()}
              />
              <button
                type="button"
                className="md-image-preview-close"
                aria-label="关闭图片预览"
                autoFocus
                onClick={() => setPreviewSrc(null)}
              >
                <CloseOutlined />
              </button>
            </div>,
            document.body,
          )}
      </>
    );
    /* eslint-enable jsx-a11y/click-events-have-key-events, jsx-a11y/no-noninteractive-element-interactions, jsx-a11y/no-static-element-interactions */
  }

  const copySrc = async (event: MouseEvent<HTMLElement>) => {
    event.preventDefault();
    event.stopPropagation();
    try {
      if (!navigator.clipboard?.writeText || !src) throw new Error('clipboard unavailable');
      await navigator.clipboard.writeText(src);
      message.success(`已复制路径：${src.length > 48 ? `${src.slice(0, 48)}…` : src}`);
    } catch {
      message.info(src || alt);
    }
  };

  return (
    <span className="md-image-ref" title={src}>
      <PictureOutlined aria-hidden="true" />
      <span className="md-image-ref-alt">{alt || '图片'}</span>
      {src && <code className="md-image-ref-src">{src}</code>}
      <Button
        type="text"
        size="small"
        className="md-image-ref-copy"
        icon={<CopyOutlined />}
        aria-label={`复制图片路径：${src}`}
        title="复制图片路径"
        onClick={(event) => void copySrc(event)}
      />
    </span>
  );
}

function MarkdownTable({ children }: ComponentProps) {
  return (
    <div className="md-table-wrap" tabIndex={0} role="group" aria-label="表格，可横向滚动">
      <table>{children}</table>
    </div>
  );
}

const COMPONENTS = {
  pre: MarkdownPre,
  code: MarkdownCode,
  a: MarkdownLink,
  img: MarkdownImage,
  table: MarkdownTable,
};

/**
 * Static span styled by the CSS `md-tail-pulse` keyframes so the streaming
 * cursor never depends on JS animation and reduced-motion CSS can freeze it
 * at full opacity regardless of when the preference changes.
 */
function StreamingTail({ content }: { content?: string }) {
  return (
    <span className="md-tail" aria-hidden="true">
      {content ?? '▋'}
    </span>
  );
}

/**
 * Streaming configuration passed to Ant Design X Markdown while a turn is
 * still receiving deltas. Delta frames are already coalesced per animation
 * frame before they reach the UI, so an extra typewriter queue would only add
 * lag, flicker on half-parsed blocks, and a large catch-up jump when the turn
 * finishes. Render real tokens as they arrive with incremental sectioning and
 * a CSS-only tail cursor instead.
 */
const STREAMING: StreamingOption = {
  hasNextChunk: true,
  incremental: true,
  incompleteMarkdown: 'complete',
  typewriter: false,
  tail: { content: '▋', component: StreamingTail },
};

/**
 * Markdown renderer for chat content, built on Ant Design X Markdown.
 * Raw HTML in model output is escaped, so it cannot inject markup, and
 * images are restricted to safe external or attachment URLs (other local
 * paths are shown as copyable references instead of broken requests).
 */
export const Markdown = memo(function Markdown({
  text,
  streaming = false,
}: {
  text: string;
  streaming?: boolean;
}) {
  return (
    <Suspense fallback={<div className="md md-plain">{text}</div>}>
      <XMarkdown
        className="md"
        content={text}
        streaming={streaming ? STREAMING : false}
        components={COMPONENTS}
        disableDefaultStyles
        escapeRawHtml
      />
    </Suspense>
  );
});
