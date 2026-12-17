import React, { useState } from 'react';

interface MarkdownRendererProps {
  content: string;
}

/**
 * Lightweight, zero-dependency Gemini-style Markdown renderer:
 * - Fenced code blocks with language badge + one-click Copy button
 * - Headings (h1-h3), bullet & numbered lists, bold/italic/inline-code
 * - Plain-English spacing and readable measure
 */
export const MarkdownRenderer: React.FC<MarkdownRendererProps> = ({ content }) => {
  const [copiedIdx, setCopiedIdx] = useState<number | null>(null);

  if (!content) return null;

  // Split by fenced code blocks ```lang\n...\n```
  const segments: Array<{ type: 'text' | 'code'; lang?: string; body: string }> = [];
  const fenceRegex = /```([a-zA-Z0-9_+-]*)\n([\s\S]*?)```/g;
  let lastIndex = 0;
  let match: RegExpExecArray | null;

  while ((match = fenceRegex.exec(content)) !== null) {
    if (match.index > lastIndex) {
      segments.push({ type: 'text', body: content.slice(lastIndex, match.index) });
    }
    segments.push({
      type: 'code',
      lang: match[1] || 'code',
      body: match[2].replace(/\n$/, ''),
    });
    lastIndex = fenceRegex.lastIndex;
  }
  if (lastIndex < content.length) {
    segments.push({ type: 'text', body: content.slice(lastIndex) });
  }

  const handleCopy = (code: string, idx: number) => {
    navigator.clipboard?.writeText(code).catch(() => {});
    setCopiedIdx(idx);
    setTimeout(() => setCopiedIdx(null), 1600);
  };

  return (
    <div className="md-body">
      {segments.map((seg, idx) => {
        if (seg.type === 'code') {
          return (
            <div key={idx} className="md-code-card">
              <div className="md-code-header">
                <span className="md-code-lang">{seg.lang}</span>
                <button
                  type="button"
                  className="md-copy-btn"
                  onClick={() => handleCopy(seg.body, idx)}
                >
                  {copiedIdx === idx ? 'Copied' : 'Copy code'}
                </button>
              </div>
              <pre className="md-code-pre">
                <code>{seg.body}</code>
              </pre>
            </div>
          );
        }
        return <TextBlocks key={idx} text={seg.body} />;
      })}
    </div>
  );
};

const TextBlocks: React.FC<{ text: string }> = ({ text }) => {
  const lines = text.split('\n');
  const blocks: React.ReactNode[] = [];
  let listItems: { ordered: boolean; items: string[] } | null = null;
  let paraLines: string[] = [];

  const flushPara = (key: string) => {
    if (paraLines.length > 0) {
      blocks.push(
        <p key={key} className="md-p">
          {renderInline(paraLines.join(' '))}
        </p>
      );
      paraLines = [];
    }
  };

  const flushList = (key: string) => {
    if (listItems) {
      const Tag = listItems.ordered ? 'ol' : 'ul';
      blocks.push(
        <Tag key={key} className={listItems.ordered ? 'md-ol' : 'md-ul'}>
          {listItems.items.map((it, i) => (
            <li key={i}>{renderInline(it)}</li>
          ))}
        </Tag>
      );
      listItems = null;
    }
  };

  lines.forEach((rawLine, idx) => {
    const line = rawLine.trim();
    if (!line) {
      flushPara(`p-${idx}`);
      flushList(`l-${idx}`);
      return;
    }
    const h3 = line.match(/^###\s+(.*)$/);
    const h2 = line.match(/^##\s+(.*)$/);
    const h1 = line.match(/^#\s+(.*)$/);
    if (h1 || h2 || h3) {
      flushPara(`p-${idx}`);
      flushList(`l-${idx}`);
      if (h1) blocks.push(<h3 key={`h-${idx}`} className="md-h1">{renderInline(h1[1])}</h3>);
      else if (h2) blocks.push(<h4 key={`h-${idx}`} className="md-h2">{renderInline(h2[1])}</h4>);
      else if (h3) blocks.push(<h5 key={`h-${idx}`} className="md-h3">{renderInline(h3[1])}</h5>);
      return;
    }

    const ul = line.match(/^[-*•]\s+(.*)$/);
    if (ul) {
      flushPara(`p-${idx}`);
      if (listItems && listItems.ordered) flushList(`l-${idx}`);
      if (!listItems) listItems = { ordered: false, items: [] };
      listItems.items.push(ul[1]);
      return;
    }

    const ol = line.match(/^\d+\.\s+(.*)$/);
    if (ol) {
      flushPara(`p-${idx}`);
      if (listItems && !listItems.ordered) flushList(`l-${idx}`);
      if (!listItems) listItems = { ordered: true, items: [] };
      listItems.items.push(ol[1]);
      return;
    }

    flushList(`l-${idx}`);
    paraLines.push(line);
  });

  flushPara('p-end');
  flushList('l-end');

  return <>{blocks}</>;
};

function renderInline(text: string): React.ReactNode[] {
  const tokens = text.split(/(`[^`]+`|\*\*[^*]+\*\*|\*[^*]+\*)/g);
  return tokens.map((tok, i) => {
    if (tok.startsWith('`') && tok.endsWith('`') && tok.length > 2) {
      return (
        <code key={i} className="md-inline-code">
          {tok.slice(1, -1)}
        </code>
      );
    }
    if (tok.startsWith('**') && tok.endsWith('**') && tok.length > 4) {
      return <strong key={i}>{tok.slice(2, -2)}</strong>;
    }
    if (tok.startsWith('*') && tok.endsWith('*') && tok.length > 2) {
      return <em key={i}>{tok.slice(1, -1)}</em>;
    }
    return <React.Fragment key={i}>{tok}</React.Fragment>;
  });
}
