import { useEffect, useRef } from 'react';
import { MarkdownRenderer } from '../../components/MarkdownRenderer';
import { CopyButton } from '../../components/CopyButton';
import { ContextTuckChip } from '../../components/ContextTuckChip';
import { cacheLabel, firstTokenLabel, prefixLabel, speedLabel } from '../../components/cacheMetrics';
import { formatLiveSpeed } from '../../components/usage-meter/liveSpeed.ts';
import type { EventRecord } from '../../types';
import type { Chat } from './useChat';
import { replyMarks } from './normalize';
import { selectedTextWithin } from './quoteToComposer';
import { replyCost } from '../../components/meterText';

function Message({
  event,
  onPutBack,
  onSummaryEdited,
  onQuote,
}: {
  event: EventRecord;
  onPutBack: (id: string) => Promise<void>;
  onSummaryEdited?: (snapshotId: string, editedText: string, sessionId?: string) => Promise<void> | void;
  onQuote?: (text: string) => void;
}) {
  const bubbleRef = useRef<HTMLDivElement>(null);
  const p = event.payload;
  const text = typeof p?.text === 'string' ? p.text : '';
  if (event.event_type === 'compaction_summary' && event.compacted) return null;
  const tucked = event.event_type === 'compaction_summary' && p?.snapshot_id && !event.compacted;
  const mine = event.actor_kind === 'user';
  if (!tucked && !text) return null;
  const metrics = p?.metrics && typeof p.metrics === 'object' ? p.metrics : null;
  return (
    <li className={mine ? 'm-msg m-mine' : 'm-msg'}>
      <span className="m-hidden">{mine ? 'You:' : `${event.actor_kind}:`}</span>
      <div className="m-bubble" ref={bubbleRef}>
        {tucked ? (
          <ContextTuckChip event={event} onPutBack={onPutBack} onSummaryEdited={onSummaryEdited} />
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
              {speedLabel(metrics.tok_per_sec, metrics.tok_per_sec_source, metrics.output_tokens)} · {firstTokenLabel(metrics.ttft_ms, metrics.ttft_source)} ·{' '}
              {cacheLabel(metrics)}
              {prefixLabel(metrics.prefix) && ` · ${prefixLabel(metrics.prefix)}`}
              {' · '}
              {replyCost(metrics)}
            </span>
          )}
          <CopyButton text={text} className="m-text-button" />
          {onQuote && (
            <button
              type="button"
              className="m-text-button"
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => {
                const chosen = selectedTextWithin(bubbleRef.current, window.getSelection()) ?? text;
                onQuote(chosen);
              }}
            >
              Quote
            </button>
          )}
        </div>
      )}
    </li>
  );
}

export function Messages({ chat, onQuote }: { chat: Chat; onQuote?: (text: string) => void }) {
  const end = useRef<HTMLDivElement>(null);
  const follow = useRef(true);
  const { events, streamingText, metrics, sending, unsaved = [] } = chat;

  // What Automatic picked, said once the reply is complete.
  const picked = sending ? undefined : chat.picked?.line;

  // Follow new text only while the reader is at the bottom.
  useEffect(() => {
    if (follow.current) end.current?.scrollIntoView({ block: 'end' });
  }, [events.length, streamingText, picked, unsaved.length]);

  return (
    <div
      className="m-scroll"
      onScroll={(e) => {
        const el = e.currentTarget;
        follow.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
      }}
    >
      {chat.linesReading && !sending && streamingText === null && (
        <p className="m-meta" role="status">
          Reading…
        </p>
      )}
      <ol className="m-messages">
        {events.map((ev) => (
          <Message
            key={ev.id}
            event={ev}
            onPutBack={chat.undoCompact}
            onSummaryEdited={() => chat.readLines()}
            onQuote={onQuote}
          />
        ))}
        {unsaved.map((reply) => (
          <li key={reply.n} className="m-msg">
            <span className="m-meta" role="alert">{reply.why}</span>
            <div className="m-bubble">
              <MarkdownRenderer content={reply.text || '…'} />
            </div>
            <div className="m-meta">
              <CopyButton text={reply.text} className="m-text-button" />
              <button type="button" className="m-text-button" aria-label="Close this unsaved reply" onClick={() => chat.closeUnsaved(reply.n)}>
                Close
              </button>
            </div>
          </li>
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
                  {/* The meter's figure, only while it is written. */}
                  {sending && formatLiveSpeed(metrics.tokPerSec) && `${formatLiveSpeed(metrics.tokPerSec)} · `}
                  {firstTokenLabel(metrics.ttftMs, metrics.ttftSource)}
                </span>
              </div>
            )}
          </li>
        )}
      </ol>
      {/* Always there, so a screen reader hears what appears in it. */}
      <div className="m-picked" role="status">
        {picked && <p>{picked}</p>}
      </div>
      <div ref={end} />
    </div>
  );
}
