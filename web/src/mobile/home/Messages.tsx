import { useEffect, useRef, useState } from 'react';
import { MarkdownRenderer } from '../../components/MarkdownRenderer';
import { ContextTuckChip } from '../../components/ContextTuckChip';
import { cacheLabel, prefixLabel } from '../../components/cacheMetrics';
import type { EventRecord } from '../../types';
import type { Chat } from './useChat';

function Message({ event, onPutBack }: { event: EventRecord; onPutBack: (id: string) => Promise<void> }) {
  const [copied, setCopied] = useState(false);
  const p = event.payload;
  const tucked = event.event_type === 'compaction_summary' && p?.snapshot_id && !event.compacted;
  const mine = event.actor_kind === 'user';
  if (!tucked && !p?.text) return null;
  const metrics = p?.metrics;
  return (
    <li className={mine ? 'm-msg m-mine' : 'm-msg'}>
      <span className="m-hidden">{mine ? 'You:' : `${event.actor_kind}:`}</span>
      <div className="m-bubble">
        {tucked ? (
          <ContextTuckChip event={event} onPutBack={onPutBack} />
        ) : event.actor_kind === 'assistant' ? (
          <MarkdownRenderer content={p.text ?? ''} />
        ) : (
          p.text
        )}
      </div>
      {!mine && !tucked && (
        <div className="m-meta">
          {(p as { stopped_early?: boolean }).stopped_early && <span>Stopped early · tokens and cost not reported</span>}
          {metrics && (
            <span>
              {metrics.tok_per_sec} tok/s (reported) · TTFT {metrics.ttft_ms}ms (reported) · {cacheLabel(metrics)}
              {prefixLabel(metrics.prefix) && ` · ${prefixLabel(metrics.prefix)}`} · ${metrics.est_cost_usd.toFixed(5)}
            </span>
          )}
          <button
            type="button"
            className="m-text-button"
            onClick={async () => {
              try {
                await navigator.clipboard.writeText(p.text ?? '');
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
