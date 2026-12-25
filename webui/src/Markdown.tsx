import { lazy, memo, Suspense, useState } from 'react';
import { App as AntdApp, Button, Image } from 'antd';
import { CheckOutlined, CopyOutlined } from '@ant-design/icons';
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
        <code>{code}</code>
      </pre>
    </div>
  );
}

function MarkdownPre({ domNode }: ComponentProps) {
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
  const lang = rawLang || classLang;
  const text = codeNode ? domText(codeNode) : domText(domNode);
  return <CodeBlock code={text.replace(/\n$/, '')} lang={lang} />;
}

function MarkdownCode({ domNode }: ComponentProps) {
  return <code className="md-inline-code">{domText(domNode)}</code>;
}

function MarkdownLink(props: ComponentProps) {
  const href = readString(props, 'href');
  const text = domText(props.domNode);
  if (!/^(https?:\/\/|mailto:)/i.test(href)) return <span>{text}</span>;
  return (
    <a href={href} target="_blank" rel="noopener noreferrer">
      {text}
    </a>
  );
}

function MarkdownImage(props: ComponentProps) {
  const src = readString(props, 'src');
  const alt = readString(props, 'alt');
  if (!/^(https?:\/\/|\/api\/)/i.test(src)) return <span>{alt}</span>;
  return (
    <Image
      className="md-image"
      rootClassName="md-image-root"
      src={src}
      alt={alt}
      loading="lazy"
      referrerPolicy="no-referrer"
      decoding="async"
      fetchPriority="low"
      preview={{ cover: false }}
    />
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
 * links/images are restricted to safe external or attachment URLs.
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
