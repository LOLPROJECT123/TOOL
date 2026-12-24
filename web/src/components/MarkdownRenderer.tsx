import React, { useEffect, useRef, useState } from 'react';
import { canCopy, splitMarkdownFences } from './coreHelpers';

interface MarkdownRendererProps {
  content: string;
}

/**
 * Lightweight, zero-dependency Gemini-style Markdown renderer:
 * - Fenced code blocks with language badge + one-click Copy button
 * - Headings (h1-h6), bullet & numbered lists, bold/italic/inline-code
 * - Plain-English spacing and readable measure
 */
export const MarkdownRenderer: React.FC<MarkdownRendererProps> = ({ content }) => {
  const [copyState, setCopyState] = useState<{ idx: number; status: 'copied' | 'failed' } | null>(null);
  const copyTimerRef = useRef<number | null>(null);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
    };
  }, []);

  if (!content) return null;

  const segments = splitMarkdownFences(content);

  const scheduleReset = (delayMs: number) => {
    if (copyTimerRef.current !== null) {
      window.clearTimeout(copyTimerRef.current);
    }
    copyTimerRef.current = window.setTimeout(() => {
      copyTimerRef.current = null;
      setCopyState(null);
    }, delayMs);
  };

  const handleCopy = (code: string, idx: number) => {
    if (copyTimerRef.current !== null) {
      window.clearTimeout(copyTimerRef.current);
      copyTimerRef.current = null;
    }
    if (!navigator.clipboard?.writeText) {
      setCopyState({ idx, status: 'failed' });
      scheduleReset(2000);
      return;
    }
    navigator.clipboard
      .writeText(code)
      .then(() => {
        if (!mountedRef.current) return;
        setCopyState({ idx, status: 'copied' });
        scheduleReset(1600);
      })
      .catch(() => {
        if (!mountedRef.current) return;
        setCopyState({ idx, status: 'failed' });
        scheduleReset(2000);
      });
  };

  return (
    <div className="md-body">
      <span
        role="status"
        aria-live="polite"
        style={{
          position: 'absolute',
          width: 1,
          height: 1,
          padding: 0,
          margin: -1,
          overflow: 'hidden',
          clip: 'rect(0, 0, 0, 0)',
          whiteSpace: 'nowrap',
          border: 0,
        }}
      >
        {copyState?.status === 'copied'
          ? 'Code copied to clipboard.'
          : copyState?.status === 'failed'
            ? 'Could not copy code to clipboard.'
            : ''}
      </span>
      {segments.map((seg, idx) => {
        if (seg.type === 'code') {
          const isThis = copyState?.idx === idx;
          const label = isThis ? (copyState.status === 'copied' ? 'Copied' : 'Copy failed') : 'Copy code';
          return (
            <div key={idx} className="md-code-card">
              <div className="md-code-header">
                <span className="md-code-lang">{seg.lang}</span>
                {canCopy(seg) && (
                  <button
                    type="button"
                    className="md-copy-btn"
                    aria-label={`Copy ${seg.lang || 'code'} block`}
                    onClick={() => handleCopy(seg.body, idx)}
                  >
                    {label}
                  </button>
                )}
              </div>
              <pre className="md-code-pre" tabIndex={0}>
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
  const lines = text.split(/\r?\n/);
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
    const heading = line.match(/^(#{1,6})\s+(.*)$/);
    if (heading) {
      flushPara(`p-${idx}`);
      flushList(`l-${idx}`);
      const level = heading[1].length;
      const body = renderInline(heading[2]);
      if (level === 1) blocks.push(<h3 key={`h-${idx}`} className="md-h1">{body}</h3>);
      else if (level === 2) blocks.push(<h4 key={`h-${idx}`} className="md-h2">{body}</h4>);
      else if (level === 3) blocks.push(<h5 key={`h-${idx}`} className="md-h3">{body}</h5>);
      else blocks.push(<h6 key={`h-${idx}`} className="md-h3">{body}</h6>);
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
