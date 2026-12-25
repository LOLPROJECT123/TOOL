import { useEffect, useRef, useState } from 'react';
import { MarkdownRenderer } from '../../components/MarkdownRenderer';
import { ContextTuckChip } from '../../components/ContextTuckChip';
import { cacheLabel, prefixLabel, speedLabel } from '../../components/cacheMetrics';
import type { EventRecord } from '../../types';
import type { Chat } from './useChat';
import { replyMarks } from './normalize';

function Message({ event, onPutBack }: { event: EventRecord; onPutBack: (id: string) => Promise<void> }) {
  const [copied, setCopied] = useState(false);
  const p = event.payload;
  const text = typeof p?.text === 'string' ? p.text : '';
  const tucked = event.event_type === 'compaction_summary' && p?.snapshot_id && !event.compacted;
  const mine = event.actor_kind === 'user';
  if (!tucked && !text) return null;
  const metrics = p?.metrics && typeof p.metrics === 'object' ? p.metrics : null;
  const hasTok = metrics !== null && typeof metrics.tok_per_sec === 'number' && Number.isFinite(metrics.tok_per_sec);
  const hasTtft = metrics !== null && typeof metrics.ttft_ms === 'number' && Number.isFinite(metrics.ttft_ms);
  const hasCost = metrics !== null && typeof metrics.est_cost_usd === 'number' && Number.isFinite(metrics.est_cost_usd);
  return (
    <li className={mine ? 'm-msg m-mine' : 'm-msg'}>
      <span className="m-hidden">{mine ? 'You:' : `${event.actor_kind}:`}</span>
      <div className="m-bubble">
        {tucked ? (
          <ContextTuckChip event={event} onPutBack={onPutBack} />
        ) : event.actor_kind === 'assistant' ? (
          <MarkdownRenderer content={text} />
        ) : (
          text
        )}
      </div>
      {!mine && !tucked && (
        <div className="m-meta">
          {replyMarks(p).map((mark) => (
            <span key={mark}>{mark}</span>
          ))}
          {metrics && (
            <span>
              {hasTok ? speedLabel(metrics.tok_per_sec, metrics.tok_per_sec_source) : '— tok/s'} · {hasTtft ? `TTFT ${metrics.ttft_ms}ms (reported)` : 'TTFT n/a'} ·{' '}
              {cacheLabel(metrics)}
              {prefixLabel(metrics.prefix) && ` · ${prefixLabel(metrics.prefix)}`}
              {hasCost ? ` · $${metrics.est_cost_usd.toFixed(5)}` : ''}
            </span>
          )}
          <button
            type="button"
            className="m-text-button"
            onClick={async () => {
              try {
                await navigator.clipboard.writeText(text);
                setCopied(true);
              } catch {
                /* clipboard unavailable */
              }
            }}
          >
            {copied ? 'Copied' : 'Copy'}
          </button>
        </div>
      )}
    </li>
  );
}

export function Messages({ chat }: { chat: Chat }) {
  const end = useRef<HTMLDivElement>(null);
  const follow = useRef(true);
  const { events, streamingText, metrics, sending } = chat;

  // Follow new text only while the reader is at the bottom.
  useEffect(() => {
    if (follow.current) end.current?.scrollIntoView({ block: 'end' });
  }, [events.length, streamingText]);

  return (
    <div
      className="m-scroll"
      onScroll={(e) => {
        const el = e.currentTarget;
        follow.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
      }}
    >
      <ol className="m-messages">
        {events.map((ev) => (
          <Message key={ev.id} event={ev} onPutBack={chat.undoCompact} />
        ))}
        {streamingText !== null && (
          <li className="m-msg">
            <span className="m-meta">{sending ? 'Writing…' : 'Not finished'}</span>
            <div className="m-bubble">
              <MarkdownRenderer content={streamingText || '…'} />
            </div>
            {metrics && (
              <div className="m-meta">
                <span>
                  {metrics.tokPerSec !== null ? `${metrics.tokPerSec} tok/s (${metrics.tokSource})` : '— tok/s'}
                  {' · '}
                  {metrics.ttftMs !== null ? `TTFT ${metrics.ttftMs}ms (${metrics.ttftSource})` : 'TTFT n/a'}
                </span>
              </div>
            )}
          </li>
        )}
      </ol>
      <div ref={end} />
    </div>
  );
}
