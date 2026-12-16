import { memo, useDeferredValue, useState, type ReactNode } from 'react';
import { Button } from 'antd';
import { CheckOutlined, CopyOutlined } from '@ant-design/icons';

const INLINE_SOURCE =
  /(!\[([^\]\n]*)\]\(([^)\s]+)\))|(`[^`\n]+`)|(\[([^\]\n]+)\]\(([^)\s]+)\))|(\*\*([^*\n]+)\*\*)|(__([^_\n]+)__)|(~~([^~\n]+)~~)/g;

function renderInline(text: string, keyPrefix: string): ReactNode[] {
  const re = new RegExp(INLINE_SOURCE.source, 'g');
  const nodes: ReactNode[] = [];
  let lastIndex = 0;
  let index = 0;
  let match: RegExpExecArray | null;
  while ((match = re.exec(text)) !== null) {
    if (match.index > lastIndex) nodes.push(text.slice(lastIndex, match.index));
    const key = `${keyPrefix}-${index}`;
    index += 1;
    if (match[1]) {
      const alt = match[2];
      const url = match[3];
      if (/^(https?:\/\/|\/api\/)/i.test(url)) {
        nodes.push(
          <img
            key={key}
            className="md-image"
            src={url}
            alt={alt}
            loading="lazy"
            referrerPolicy="no-referrer"
            decoding="async"
          />,
        );
      } else {
        nodes.push(match[0]);
      }
    } else if (match[4]) {
      nodes.push(
        <code key={key} className="md-inline-code">
          {match[4].slice(1, -1)}
        </code>,
      );
    } else if (match[5]) {
      const label = match[6];
      const url = match[7];
      if (/^(https?:\/\/|mailto:)/i.test(url)) {
        nodes.push(
          <a key={key} href={url} target="_blank" rel="noopener noreferrer">
            {renderInline(label, key)}
          </a>,
        );
      } else {
        nodes.push(match[0]);
      }
    } else if (match[8]) {
      nodes.push(<strong key={key}>{renderInline(match[9], key)}</strong>);
    } else if (match[10]) {
      nodes.push(<strong key={key}>{renderInline(match[11], key)}</strong>);
    } else if (match[12]) {
      nodes.push(<del key={key}>{renderInline(match[13], key)}</del>);
    }
    lastIndex = re.lastIndex;
  }
  if (lastIndex < text.length) nodes.push(text.slice(lastIndex));
  return nodes;
}

function CodeBlock({ code, lang }: { code: string; lang?: string }) {
  const [copied, setCopied] = useState(false);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(code);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1500);
    } catch {
      // Clipboard is unavailable in some embedded contexts; keep the UI quiet.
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

function splitTableRow(line: string): string[] {
  let value = line.trim();
  if (value.startsWith('|')) value = value.slice(1);
  if (value.endsWith('|')) value = value.slice(0, -1);
  return value.split('|').map((cell) => cell.trim());
}

function tableAlign(cell: string): 'left' | 'center' | 'right' | undefined {
  const value = cell.trim();
  const left = value.startsWith(':');
  const right = value.endsWith(':');
  if (left && right) return 'center';
  if (right) return 'right';
  if (left) return 'left';
  return undefined;
}

/**
 * Small, safe Markdown renderer for chat content.
 * It returns React nodes only (no dangerouslySetInnerHTML), so model output
 * cannot inject HTML or scripts.
 */
export const Markdown = memo(function Markdown({
  text,
  streaming = false,
}: {
  text: string;
  streaming?: boolean;
}) {
  // While tokens stream in, parse the deferred copy so typing and button
  // clicks stay responsive on a long answer; the final non-streaming render
  // always uses the complete text.
  const deferredText = useDeferredValue(text);
  const source = streaming ? deferredText : text;
  const lines = source.replace(/\r\n?/g, '\n').split('\n');
  const blocks: ReactNode[] = [];
  let paragraph: string[] = [];

  const flushParagraph = () => {
    if (paragraph.length === 0) return;
    const linesToRender = paragraph;
    paragraph = [];
    blocks.push(
      <p key={`block-${blocks.length}`}>
        {linesToRender.map((line, lineIndex) => (
          <span key={lineIndex}>
            {lineIndex > 0 && <br />}
            {renderInline(line, `p-${lineIndex}`)}
          </span>
        ))}
      </p>,
    );
  };

  let index = 0;
  while (index < lines.length) {
    const line = lines[index];

    const fence = line.match(/^\s*```(\S*)\s*$/);
    if (fence) {
      flushParagraph();
      const lang = fence[1] || '';
      const codeLines: string[] = [];
      index += 1;
      while (index < lines.length && !/^\s*```\s*$/.test(lines[index])) {
        codeLines.push(lines[index]);
        index += 1;
      }
      if (index < lines.length) index += 1;
      blocks.push(
        <CodeBlock key={`block-${blocks.length}`} code={codeLines.join('\n')} lang={lang} />,
      );
      continue;
    }

    if (/^\s*$/.test(line)) {
      flushParagraph();
      index += 1;
      continue;
    }

    const heading = line.match(/^(#{1,4})\s+(.+)$/);
    if (heading) {
      flushParagraph();
      const level = heading[1].length;
      const content = renderInline(heading[2], 'h');
      const blockKey = `block-${blocks.length}`;
      if (level === 1) blocks.push(<h1 key={blockKey}>{content}</h1>);
      else if (level === 2) blocks.push(<h2 key={blockKey}>{content}</h2>);
      else if (level === 3) blocks.push(<h3 key={blockKey}>{content}</h3>);
      else blocks.push(<h4 key={blockKey}>{content}</h4>);
      index += 1;
      continue;
    }

    if (/^\s*(?:---+|\*\*\*+|___+)\s*$/.test(line)) {
      flushParagraph();
      blocks.push(<hr key={`block-${blocks.length}`} />);
      index += 1;
      continue;
    }

    if (/^\s*>\s?/.test(line)) {
      flushParagraph();
      const quoteLines: string[] = [];
      while (index < lines.length && /^\s*>\s?/.test(lines[index])) {
        quoteLines.push(lines[index].replace(/^\s*>\s?/, ''));
        index += 1;
      }
      blocks.push(
        <blockquote key={`block-${blocks.length}`}>
          {quoteLines.map((quoteLine, quoteIndex) => (
            <span key={quoteIndex}>
              {quoteIndex > 0 && <br />}
              {renderInline(quoteLine, `q-${quoteIndex}`)}
            </span>
          ))}
        </blockquote>,
      );
      continue;
    }

    if (
      line.includes('|') &&
      index + 1 < lines.length &&
      /^\s*\|?\s*:?-{3,}:?\s*(\|\s*:?-{3,}:?\s*)+\|?\s*$/.test(lines[index + 1])
    ) {
      flushParagraph();
      const header = splitTableRow(line);
      const aligns = splitTableRow(lines[index + 1]).map(tableAlign);
      index += 2;
      const rows: string[][] = [];
      while (index < lines.length && lines[index].includes('|') && !/^\s*$/.test(lines[index])) {
        rows.push(splitTableRow(lines[index]));
        index += 1;
      }
      blocks.push(
        <div className="md-table-wrap" key={`block-${blocks.length}`}>
          <table>
            <thead>
              <tr>
                {header.map((cell, cellIndex) => (
                  <th key={cellIndex} style={{ textAlign: aligns[cellIndex] }}>
                    {renderInline(cell, `th-${cellIndex}`)}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {rows.map((row, rowIndex) => (
                <tr key={rowIndex}>
                  {header.map((_, cellIndex) => (
                    <td key={cellIndex} style={{ textAlign: aligns[cellIndex] }}>
                      {renderInline(row[cellIndex] ?? '', `td-${rowIndex}-${cellIndex}`)}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>,
      );
      continue;
    }

    if (/^\s*[-*+]\s+/.test(line)) {
      flushParagraph();
      const items: string[] = [];
      while (index < lines.length && /^\s*[-*+]\s+/.test(lines[index])) {
        items.push(lines[index].replace(/^\s*[-*+]\s+/, ''));
        index += 1;
      }
      blocks.push(
        <ul key={`block-${blocks.length}`}>
          {items.map((item, itemIndex) => (
            <li key={itemIndex}>{renderInline(item, `ul-${itemIndex}`)}</li>
          ))}
        </ul>,
      );
      continue;
    }

    if (/^\s*\d+[.)]\s+/.test(line)) {
      flushParagraph();
      const items: string[] = [];
      while (index < lines.length && /^\s*\d+[.)]\s+/.test(lines[index])) {
        items.push(lines[index].replace(/^\s*\d+[.)]\s+/, ''));
        index += 1;
      }
      blocks.push(
        <ol key={`block-${blocks.length}`}>
          {items.map((item, itemIndex) => (
            <li key={itemIndex}>{renderInline(item, `ol-${itemIndex}`)}</li>
          ))}
        </ol>,
      );
      continue;
    }

    paragraph.push(line.trim());
    index += 1;
  }
  flushParagraph();

  return <div className={streaming ? 'md md-streaming' : 'md'}>{blocks}</div>;
});
