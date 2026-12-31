import { useCallback, useEffect, useRef, useState } from 'react';
import type { EventRecord } from '../types';
import { addedLines, newestReply } from './addedByTool';
import {
  type CompactionMetrics,
  compactionSummaryLine,
  formatCompressionRatio,
  formatTokensDelta,
  parseCompactionMetrics,
} from './compactionMetrics';
import { shortenedMarks } from './shortened';

// Context tab (#48). Owner-only screen: what each request was made of, what
// changed, what was tucked away and what TOOL recorded. Numbers and labels
// only; names from the server are rendered as plain text.

interface Part {
  part: string;
  bytes: number;
  messages: number;
  est_tokens: number;
}

interface RequestRow {
  provider: string;
  model_asked: string;
  model_served: string | null;
  served_tracked: boolean;
  declined: boolean;
  decline_category: string | null;
  cut_off: boolean;
  context_limit: number;
  limit_stated: boolean;
  unreadable: boolean;
  parts: Part[];
  total_bytes: number;
  adds_up: boolean;
  replied: boolean;
  input_tokens: number | null;
  cached_tokens: number | null;
  cache_write_tokens: number | null;
  prefix_status: string | null;
  prefix_index: number | null;
  prefix_reason: string | null;
  after_restart: boolean;
}

interface Action {
  by: 'agent' | 'you' | 'tool' | 'unclear';
  actor: string;
  tool: string;
  status: 'done' | 'failed' | 'refused' | 'waiting' | 'unknown';
  outcome: string;
  at: string;
}

interface Turn {
  seq: number;
  at: string;
  request: RequestRow | null;
  previous: RequestRow | null;
  actions: Action[];
  more_actions: boolean;
  note: string | null;
}

interface TurnsPage {
  turns: Turn[];
  next_before: number | null;
  limit_note: string | null;
  not_linked: Action[];
  more_not_linked: boolean;
}

interface Tucked {
  snapshot_id: string;
  at: string;
  messages: number;
  full_text_bytes: number | null;
  stored_bytes: number | null;
  summary_bytes: number | null;
  difference_bytes: number | null;
  stored_copies: 'intact' | 'damaged' | 'unknown' | 'already_put_back';
  reason: string | null;
  input_tokens_before: number | null;
  input_tokens_after: number | null;
}

// Each part has a letter, so the bar can be read without colour.
const PARTS: Record<string, [string, string, string]> = {
  base_instructions: ['A', 'Base instructions', '#3b6fd1'],
  preamble: ['B', 'Small-window preamble', '#7a5bc2'],
  skills: ['C', 'Skills', '#b0568f'],
  notes: ['D', 'Memory notes', '#b75c36'],
  summaries: ['E', 'Summaries of tucked-away messages', '#8f7218'],
  tool_pointers: ['F', 'Pointers to stored tool output', '#4a8238'],
  earlier_user: ['G', 'Your earlier messages', '#1d8278'],
  earlier_replies: ['H', 'Earlier replies', '#297ca5'],
  tool_output: ['I', 'Tool output', '#8a6a55'],
  current_message: ['J', 'This message', '#c0392b'],
  other: ['K', 'Other', '#6c727a'],
};

const STATUS: Record<Action['status'], string> = {
  done: 'Done (recorded)',
  failed: 'Failed (recorded)',
  refused: 'Refused (recorded)',
  waiting: 'Waiting',
  unknown: 'Unknown',
};

const COPIES = {
  intact: 'Intact',
  damaged: 'Damaged or missing',
  unknown: 'Unknown',
  already_put_back: 'Already put back',
};

const REASONS: Record<string, string> = {
  model_changed: 'the model changed',
  system_changed: 'the instructions at the start changed',
  message_changed: 'an earlier message changed',
  history_shortened: 'the history got shorter',
};

// Who the record names. The assistant's actions come first.
const BY: [Action['by'], string][] = [
  ['agent', 'By the assistant or its agents'],
  ['unclear', 'The record does not say who'],
  ['tool', 'By TOOL itself'],
  ['you', 'By you'],
];

const n = (x: number) => x.toLocaleString();
const difference = (x: number | null) =>
  x == null ? 'unknown' : x < 0 ? `the prompt grew by ${n(-x)} bytes` : `${n(x)} bytes smaller`;
const reported = (x: number | null) => (x == null ? 'not reported' : n(x));
const partName = (p: string) => PARTS[p]?.[1] ?? 'Other';
const estimated = (r: RequestRow) => r.parts.reduce((sum, p) => sum + p.est_tokens, 0);
const share = (tokens: number, limit: number) => (limit > 0 ? `${Math.round((tokens / limit) * 100)}%` : 'unknown');

async function getJson<T>(url: string): Promise<T> {
  const res = await fetch(url);
  const body = await res.json().catch(() => null);
  if (!res.ok || !body) throw new Error(body?.error ?? `The gateway answered ${res.status}.`);
  return body as T;
}

const scroll = { overflowX: 'auto' } as const;
const cell = { padding: '4px 10px 4px 0', textAlign: 'left', verticalAlign: 'top' } as const;

function Bar({ r }: { r: RequestRow }) {
  return (
    <div aria-hidden="true" style={{ display: 'flex', height: 22, borderRadius: 6, overflow: 'hidden', border: '1px solid var(--border-strong)' }}>
      {r.parts.map((p) => (
        <div
          key={p.part}
          title={`${partName(p.part)}: ${n(p.bytes)} bytes`}
          style={{ flexGrow: p.bytes, flexBasis: 0, minWidth: 14, background: PARTS[p.part]?.[2] ?? '#6c727a', color: '#fff', fontSize: 11, textAlign: 'center', borderRight: '2px solid var(--border-strong)' }}
        >
          {PARTS[p.part]?.[0] ?? 'K'}
        </div>
      ))}
    </div>
  );
}

function PartsTable({ r, previous: last }: { r: RequestRow; previous: RequestRow | null }) {
  // Nothing is compared with a request whose parts cannot be read.
  const previous = last?.unreadable ? null : last;
  const none = last?.unreadable ? "can't compare" : 'nothing to compare';
  const before = new Map(previous?.parts.map((p) => [p.part, p.bytes]));
  const now = new Set(r.parts.map((p) => p.part));
  const rows = [
    ...r.parts,
    ...(previous?.parts.filter((p) => !now.has(p.part)).map((p) => ({ ...p, bytes: 0, messages: 0, est_tokens: 0 })) ?? []),
  ];
  const change = (p: Part) => {
    if (!previous) return none;
    const d = p.bytes - (before.get(p.part) ?? 0);
    return d === 0 ? 'no change' : `${d > 0 ? '+' : ''}${n(d)}`;
  };
  return (
    <div style={scroll}>
      <table>
        <thead>
          <tr>
            <th style={cell}>Part</th>
            <th style={cell}>Bytes (measured)</th>
            <th style={cell}>Messages</th>
            <th style={cell}>Tokens (estimate)</th>
            <th style={cell}>Bytes since the last request</th>
          </tr>
        </thead>
        <tbody>
          {rows.map((p) => (
            <tr key={p.part}>
              <td style={cell}>{PARTS[p.part]?.[0] ?? 'K'} · {partName(p.part)}</td>
              <td style={cell}>{n(p.bytes)}</td>
              <td style={cell}>{n(p.messages)}</td>
              <td style={cell}>about {n(p.est_tokens)}</td>
              <td style={cell}>{change(p)}</td>
            </tr>
          ))}
          <tr>
            <th style={cell}>Total sent</th>
            <td style={cell}>{n(r.total_bytes)}</td>
            <td style={cell} />
            <td style={cell}>about {n(estimated(r))}</td>
            <td style={cell}>{previous ? n(r.total_bytes - previous.total_bytes) : none}</td>
          </tr>
        </tbody>
      </table>
    </div>
  );
}

function cacheSentence(r: RequestRow) {
  if (r.prefix_status === 'stable') return 'The start of the request matched the one before, so a provider cache could reuse it.';
  if (r.prefix_status === 'diverged') {
    const why = REASONS[r.prefix_reason ?? ''] ?? 'something changed';
    return `The request stopped matching the one before at message ${r.prefix_index ?? 0}: ${why}.`;
  }
  if (r.prefix_status === 'first_request') {
    return r.after_restart
      ? 'First request after a restart, or after TOOL forgot this chat: there was nothing to compare with.'
      : 'First request of this chat: there was nothing to compare with.';
  }
  return 'Whether the start matched the request before is unknown.';
}

// The model the provider named, apart from the one asked for. A longer dated
// name is shown as given; TOOL does not call it a switch.
function answeredBy(r: RequestRow) {
  if (r.model_served) return ` (the reply named ${r.model_served})`;
  // Older rows kept a name only when it differed, so an empty one says nothing.
  return r.served_tracked && (r.replied || r.declined) ? ' (answering model not reported)' : '';
}

function Request({ r, previous }: { r: RequestRow; previous: RequestRow | null }) {
  if (r.unreadable) {
    return <p role="alert">The stored parts of this request cannot be read by this version of TOOL.</p>;
  }
  return (
    <>
      <p>
        {r.provider} · {r.model_asked}
        {answeredBy(r)}
        {r.declined
          ? ` · the provider declined this request${r.decline_category ? ` (${r.decline_category})` : ''}; no reply was kept`
          : r.replied
            ? ''
            : ' · no reply came back, so TOOL cannot say how much reached the model'}
      </p>
      {r.cut_off && <p><strong>Cut off:</strong> the reply reached the length limit.</p>}
      {!r.adds_up && (
        <p role="alert">
          <strong>Does not add up:</strong> the parts below do not equal the total that was sent. Nothing was adjusted.
        </p>
      )}
      <Bar r={r} />
      <PartsTable r={r} previous={previous} />
      <ul>
        <li>Context window used: about {share(estimated(r), r.context_limit)} of {r.limit_stated ? '' : 'TOOL’s default window, '}{n(r.context_limit)} tokens (estimate).</li>
        <li>Input tokens the provider reported: {reported(r.input_tokens)}.</li>
        <li>
          Read from cache: {reported(r.cached_tokens)}. Written to cache: {reported(r.cache_write_tokens)}.
        </li>
        <li>{cacheSentence(r)}</li>
      </ul>
    </>
  );
}

function Actions({ actions, more }: { actions: Action[]; more: boolean }) {
  return (
    <>
      {BY.map(([by, label]) => {
        const group = actions.filter((a) => a.by === by);
        if (group.length === 0) return null;
        return (
          <div key={by}>
            <h5>{label}</h5>
            <ActionTable actions={group} />
          </div>
        );
      })}
      {more && <p>More actions were recorded than are shown here.</p>}
    </>
  );
}

function ActionTable({ actions }: { actions: Action[] }) {
  return (
    <div style={scroll}>
      <table>
        <thead>
          <tr>
            <th style={cell}>Who</th>
            <th style={cell}>What</th>
            <th style={cell}>Status</th>
            <th style={cell}>Recorded as</th>
            <th style={cell}>When</th>
          </tr>
        </thead>
        <tbody>
          {actions.map((a, i) => (
            <tr key={i}>
              <td style={cell}>{a.actor}</td>
              <td style={cell}>{a.tool}</td>
              <td style={cell}>{STATUS[a.status]}</td>
              <td style={cell}>{a.outcome}</td>
              <td style={cell}>{new Date(a.at).toLocaleString()}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function CompactionMetricsSummary({
  metrics,
  error,
}: {
  metrics: CompactionMetrics | null;
  error: string;
}) {
  return (
    <div style={{ marginBottom: 12 }}>
      <h4>Compaction metrics</h4>
      {error && <p role="alert">{error}</p>}
      {!metrics && !error && <p>Loading compaction metrics…</p>}
      {metrics && (
        <>
          <p>{compactionSummaryLine(metrics)}</p>
          <ul>
            <li>Total compactions: {n(metrics.total_snapshots)}</li>
            <li>
              Active vs restored: {n(metrics.active_snapshots)} active, {n(metrics.restored_snapshots)} restored ({metrics.reconciled ? 'reconciled' : 'not reconciled'})
            </li>
            <li>Owner-edited summaries: {n(metrics.edited_summaries_count)}</li>
            <li>
              Events compacted: {n(metrics.total_events_compacted)} · Blobs stored: {n(metrics.total_blobs_stored)} ({n(metrics.total_bytes_offloaded)} bytes)
            </li>
            <li>Token change: {formatTokensDelta(metrics.tokens_saved_total)}</li>
            <li>Compression ratio: {formatCompressionRatio(metrics.compression_ratio)}</li>
          </ul>
        </>
      )}
    </div>
  );
}

function ContextForChat({ sessionId }: { sessionId: string }) {
  const [page, setPage] = useState<TurnsPage | null>(null);
  const [tucked, setTucked] = useState<Tucked[]>([]);
  const [moreTucked, setMoreTucked] = useState<number | null>(null);
  const [metrics, setMetrics] = useState<CompactionMetrics | null>(null);
  const [metricsError, setMetricsError] = useState('');
  const [error, setError] = useState('');
  const loadSeqRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);
  const base = `/api/sessions/${encodeURIComponent(sessionId)}/context`;

  const load = useCallback(async () => {
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    const seq = ++loadSeqRef.current;

    setError('');
    setMetrics(null);
    setMetricsError('');

    const loadContext = async () => {
      try {
        const [turns, t] = await Promise.all([
          getJson<TurnsPage>(base),
          getJson<{ tucked: Tucked[]; next_before: number | null }>(`${base}/tucked`),
        ]);
        if (seq !== loadSeqRef.current || controller.signal.aborted) return;
        setPage(turns);
        setTucked(t.tucked);
        setMoreTucked(t.next_before);
      } catch (e) {
        if (seq !== loadSeqRef.current || controller.signal.aborted) return;
        setError(e instanceof Error ? e.message : String(e));
      }
    };

    const loadMetrics = async () => {
      try {
        const res = await fetch(`${base}/compaction-metrics`, { signal: controller.signal });
        const body = await res.json().catch(() => null);
        if (seq !== loadSeqRef.current || controller.signal.aborted) return;
        if (!res.ok) {
          setMetricsError(body?.error ?? `Compaction metrics unavailable (HTTP ${res.status}).`);
          return;
        }
        const parsed = parseCompactionMetrics(body);
        if (!parsed) {
          setMetricsError('Compaction metrics unavailable (unexpected response format).');
          return;
        }
        setMetrics(parsed);
      } catch (e) {
        if (seq !== loadSeqRef.current || controller.signal.aborted) return;
        if (e instanceof DOMException && e.name === 'AbortError') return;
        setMetricsError(e instanceof Error ? e.message : String(e));
      }
    };

    await Promise.all([loadContext(), loadMetrics()]);
  }, [base]);

  useEffect(() => {
    void load();
    return () => {
      abortRef.current?.abort();
    };
  }, [load]);

  const older = async () => {
    if (page?.next_before == null) return;
    try {
      const next = await getJson<TurnsPage>(`${base}?before=${page.next_before}`);
      setPage({ ...page, turns: [...page.turns, ...next.turns], next_before: next.next_before });
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const olderTucked = async () => {
    try {
      const next = await getJson<{ tucked: Tucked[]; next_before: number | null }>(`${base}/tucked?before=${moreTucked}`);
      setTucked([...tucked, ...next.tucked]);
      setMoreTucked(next.next_before);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  return (
    <>
      <button className="btn sm" onClick={() => void load()}>Refresh</button>
      {error && <p role="alert">{error}</p>}
      {!page && !error && <p>Loading…</p>}
      {page?.limit_note && <p role="status"><strong>{page.limit_note}</strong></p>}

      <div className="card">
        <h3 className="card-title">What is filling the context?</h3>
        <p>
          One entry per message you sent, newest first. Bytes are measured; token counts per part are estimates.
          "Recorded" lists only what TOOL itself wrote down. It does not read or judge what the reply says.
          "Done" means TOOL recorded that it ran, not that it worked.
        </p>
        {page && page.turns.length === 0 && <p>No messages in this chat yet.</p>}
        {page?.turns.map((t, i) => (
          <details key={t.seq} open={i === 0}>
            <summary>
              Message {t.seq} · {new Date(t.at).toLocaleString()} ·{' '}
              {t.request?.unreadable
                ? 'cannot be read'
                : t.request
                ? `${n(t.request.total_bytes)} bytes sent${t.request.adds_up ? '' : ' · does not add up'}`
                : 'not recorded'}
            </summary>
            {t.request ? (
              <Request r={t.request} previous={t.previous} />
            ) : (
              <p>What was sent for this message was not recorded.</p>
            )}
            <h4>What was recorded in this chat before your next message?</h4>
            {t.note && <p>{t.note}</p>}
            <Actions actions={t.actions} more={t.more_actions} />
          </details>
        ))}
        {page?.next_before != null && <button className="btn sm" onClick={() => void older()}>Show older</button>}
        {page && page.not_linked.length > 0 && (
          <details>
            <summary>
              Not linked to a message ({page.not_linked.length}
              {page.more_not_linked ? ', more not shown' : ''})
            </summary>
            <p>TOOL recorded these but cannot tie them to one chat and message, so they are not counted for any reply.</p>
            <Actions actions={page.not_linked} more={page.more_not_linked} />
          </details>
        )}
      </div>

      <div className="card">
        <h3 className="card-title">What was tucked away?</h3>
        <CompactionMetricsSummary metrics={metrics} error={metricsError} />
        {page && tucked.length === 0 && <p>Nothing has been tucked away in this chat.</p>}
        {tucked.length > 0 && (
          <>
            <p>
              The input token figures are from the request before and after. They are not a controlled comparison,
              because the new message differs too. For a controlled A/B test use the Eval Arena. Putting messages back runs
              further checks, so intact copies do not guarantee it will be allowed.
            </p>
            <p>
              Chats with a small window send shortened versions of long messages, so the real saving can be smaller. A
              large tool output stored outside the prompt counts as its pointer.
            </p>
            <div style={scroll}>
              <table>
                <thead>
                  <tr>
                    <th style={cell}>When</th>
                    <th style={cell}>Messages</th>
                    <th style={cell}>Full text of these messages (bytes)</th>
                    <th style={cell}>Summary (bytes)</th>
                    <th style={cell}>Difference from the full text</th>
                    <th style={cell}>Stored copy on disk, including metadata (bytes)</th>
                    <th style={cell}>Stored copies</th>
                    <th style={cell}>Input tokens before</th>
                    <th style={cell}>Input tokens after</th>
                  </tr>
                </thead>
                <tbody>
                  {tucked.map((s) => (
                    <tr key={s.snapshot_id}>
                      <td style={cell}>{new Date(s.at).toLocaleString()}</td>
                      <td style={cell}>{s.messages === 0 ? 'unknown' : n(s.messages)}</td>
                      <td style={cell}>{s.full_text_bytes == null ? 'unknown' : n(s.full_text_bytes)}</td>
                      <td style={cell}>{s.summary_bytes == null ? 'unknown' : n(s.summary_bytes)}</td>
                      <td style={cell}>{difference(s.difference_bytes)}</td>
                      <td style={cell}>{s.stored_bytes == null ? 'unknown' : n(s.stored_bytes)}</td>
                      <td style={cell}>{COPIES[s.stored_copies]}{s.reason ? `: ${s.reason}` : ''}</td>
                      <td style={cell}>{reported(s.input_tokens_before)}</td>
                      <td style={cell}>{reported(s.input_tokens_after)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </>
        )}
        {moreTucked != null && <button className="btn sm" onClick={() => void olderTucked()}>Show older</button>}
      </div>
    </>
  );
}

// From the reply itself, so it is there as soon as the reply is.
function NewestReply({ reply }: { reply: EventRecord }) {
  return (
    <div className="card">
      <h3 className="card-title">The newest reply</h3>
      {[...addedLines(reply.payload), ...shortenedMarks(reply.payload)].map((line) => <p key={line}>{line}</p>)}
    </div>
  );
}

export function ContextPanel({ sessionId, events = [] }: { sessionId: string | null; events?: EventRecord[] }) {
  const reply = sessionId ? newestReply(events, sessionId) : undefined;
  return (
    <div className="content-scroll">
      <div className="container-wide" style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
        <h2>Context</h2>
        {reply && <NewestReply reply={reply} />}
        {sessionId ? <ContextForChat key={sessionId} sessionId={sessionId} /> : <p>Open a chat to see what its requests were made of.</p>}
      </div>
    </div>
  );
}
