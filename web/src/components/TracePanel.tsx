import { useState } from 'react';
import { lists, readNote, useRead } from './readOrSay';

// Timing of replies and other model requests (#48). Owner only. Times and
// counts, never content; the file is downloaded to this computer and nothing is
// sent anywhere.

interface Span {
  span_id: string;
  trace_id: string;
  kind: 'turn' | 'model_call' | 'compaction';
  status: string;
  start_ns: number;
  duration_ns: number | null;
  provider: string | null;
  model_asked: string | null;
  model_served: string | null;
  served_tracked: boolean;
  decline_category: string | null;
  input_tokens: number | null;
  output_tokens: number | null;
  ttft_ms: number | null;
  ttft_source: string | null;
  error_class: string | null;
  left_computer: boolean | null;
  origin: string | null;
}

interface Status {
  enabled: boolean;
  spans: number;
  max_spans: number;
  dropped: number;
  declined: number;
}

interface Preview {
  spans: number;
  turns: number;
  chats: number;
  fields: string[];
  upto: string;
}

const STATUS: Record<string, string> = {
  ok: 'Finished',
  running: 'Still running',
  refused: 'Refused before anything was sent',
  declined: 'The provider declined',
  failed: 'Failed',
  cancelled: 'Stopped',
  interrupted: 'Cut off by a restart',
  end_not_recorded: 'End not recorded',
};

const REASONS: Record<string, string> = {
  refused_before_sending: 'a check refused it before it left',
  spend_refused: 'the spending limit refused it',
  provider_declined: 'no other model was asked instead',
  engine_unreachable: 'the engine could not be reached',
  call_failed: 'the model did not return a reply',
  cancelled: 'it was stopped',
  interrupted: 'TOOL was restarted',
  internal: 'TOOL had a problem of its own',
};

// Where a turn came from. Rows from before it was kept are chat replies.
const ORIGINS: Record<string, string> = {
  chat: 'Chat reply',
  bot: 'Bot',
  side_question: 'Side question',
  improve_prompt: 'Improve prompt',
  decision: 'Decision helper',
  team: 'Team',
  cascade: 'Cascade',
  v1: 'Outside app (/v1)',
  compaction: 'Compact now',
};
const originName = (origin: string | null) => ORIGINS[origin ?? 'chat'] ?? 'Other';

const n = (x: number) => x.toLocaleString();
const reported = (x: number | null) => (x == null ? 'not reported' : n(x));
const ms = (x: number | null) =>
  x == null ? 'not reported' : x < 1000 ? `${Math.round(x)} ms` : `${(x / 1000).toFixed(1)} s`;

async function getJson<T>(url: string, init?: RequestInit): Promise<T> {
  const res = await fetch(url, init);
  const body = await res.json().catch(() => null);
  if (!res.ok || !body) throw new Error(body?.error ?? `The gateway answered ${res.status}.`);
  return body as T;
}

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));
const scroll = { overflowX: 'auto' } as const;
const cell = { padding: '4px 10px 4px 0', textAlign: 'left', verticalAlign: 'top' } as const;

interface Step {
  name: string;
  from: number | null;
  length: number | null;
  color: string;
}

// The steps of one turn, in milliseconds from its start. A step whose length
// was not measured is listed, not drawn.
function steps(spans: Span[]): { steps: Step[]; total: number | null } {
  const turn = spans.find((s) => s.kind === 'turn');
  if (!turn) return { steps: [], total: null };
  const at = (s: Span) => (s.start_ns - turn.start_ns) / 1e6;
  const total = turn.duration_ns == null ? null : turn.duration_ns / 1e6;
  const out: Step[] = [];
  const compaction = spans.find((s) => s.kind === 'compaction');
  const calls = spans.filter((s) => s.kind === 'model_call');
  const call = calls.length === 1 ? calls[0] : undefined;
  if (compaction) {
    out.push({ name: 'Tucking older messages away', from: 0, length: compaction.duration_ns == null ? null : compaction.duration_ns / 1e6, color: '#9a7b1c' });
  }
  if (calls.length > 1) {
    calls.forEach((c, i) => {
      const length = c.duration_ns == null ? null : c.duration_ns / 1e6;
      out.push({ name: `Model request ${i + 1}`, from: at(c), length, color: '#3b6fd1' });
    });
  }
  if (call) {
    const start = at(call);
    const length = call.duration_ns == null ? null : call.duration_ns / 1e6;
    const before = compaction?.duration_ns ? compaction.duration_ns / 1e6 : 0;
    out.push({ name: 'Getting ready', from: before, length: Math.max(start - before, 0), color: '#6c727a' });
    const first = call.ttft_source === 'measured' && call.ttft_ms != null && length != null ? Math.min(call.ttft_ms, length) : null;
    if (first != null && length != null) {
      out.push({ name: 'Waiting for the first words', from: start, length: first, color: '#3b6fd1' });
      out.push({ name: 'Writing', from: start + first, length: length - first, color: '#1f8a80' });
    } else {
      out.push({ name: 'Waiting for the whole reply (first words not timed)', from: start, length, color: '#3b6fd1' });
    }
    // Only a chat reply is saved as part of its turn.
    if (total != null && length != null && turn.status === 'ok' && originName(turn.origin) === ORIGINS.chat) {
      out.push({ name: 'Saving', from: start + length, length: Math.max(total - start - length, 0), color: '#7a5bc2' });
    }
  }
  return { steps: out, total };
}

// What was asked and what answered, for one model request or for a turn that
// made none.
function described(asked: Span, call: Span | undefined): string {
  let text = `${asked.provider ?? 'unknown provider'} · asked for ${asked.model_asked ?? 'a model whose name is not stored'}`;
  if (call?.served_tracked && (call.status === 'ok' || call.status === 'declined')) {
    text += ` · answered by ${call.model_served ?? 'a model that was not reported'}`;
  } else if (call?.model_served) {
    text += ` · the reply named ${call.model_served}`;
  }
  if (call?.decline_category) text += ` · category: ${call.decline_category}`;
  return text;
}

const figures = (call: Span) =>
  `Tokens in: ${reported(call.input_tokens)}. Tokens out: ${reported(call.output_tokens)}. ${
    call.left_computer == null
      ? 'Whether this request left this computer is not known.'
      : call.left_computer
        ? 'This request left this computer.'
        : 'This request did not leave this computer.'
  }`;

export function TurnView({ spans, open }: { spans: Span[]; open: boolean }) {
  const turn = spans.find((s) => s.kind === 'turn');
  if (!turn) return null;
  const calls = spans.filter((s) => s.kind === 'model_call');
  const call = calls.length === 1 ? calls[0] : undefined;
  const { steps: list, total } = steps(spans);
  // A finished turn keeps the reason of a request inside it that went wrong.
  const why = !turn.error_class
    ? undefined
    : turn.status === 'ok'
      ? turn.error_class === 'spend_refused'
        ? 'a further request was not made: the spending limit refused it'
        : 'a request inside it did not succeed'
      : REASONS[turn.error_class];
  // A turn without a model of its own shows its one request's.
  const asked = turn.provider || turn.model_asked ? turn : call;
  const several = calls.length > 1 ? `${calls.length} model requests` : '';
  const about = [several || (asked ? described(asked, call) : 'No model was asked'), why].filter(Boolean).join(' · ');
  return (
    <details open={open}>
      <summary>
        {originName(turn.origin)} · {new Date(turn.start_ns / 1e6).toLocaleString()} ·{' '}
        {STATUS[turn.status] ?? turn.status} · {total == null ? 'length not known' : ms(total)}
      </summary>
      <p>{about}</p>
      {total != null && total > 0 && (
        <div aria-hidden="true" style={{ display: 'flex', flexDirection: 'column', gap: 3 }}>
          {list.map((s) => (
            <div key={s.name} title={s.name} style={{ position: 'relative', height: 10, background: 'var(--bg-surface)' }}>
              {s.from != null && s.length != null && (
                <div
                  style={{
                    position: 'absolute',
                    left: `${Math.min((s.from / total) * 100, 99)}%`,
                    width: `${Math.max(Math.min((s.length / total) * 100, 100), 1)}%`,
                    height: '100%',
                    background: s.color,
                  }}
                />
              )}
            </div>
          ))}
        </div>
      )}
      <div style={scroll}>
        <table>
          <thead>
            <tr>
              <th style={cell}>Step</th>
              <th style={cell}>Starts after</th>
              <th style={cell}>Takes</th>
            </tr>
          </thead>
          <tbody>
            {list.map((s) => (
              <tr key={s.name}>
                <td style={cell}>
                  {/* The same colour as this step's bar. */}
                  <span aria-hidden="true" style={{ display: 'inline-block', width: 10, height: 10, marginRight: 6, background: s.color }} />
                  {s.name}
                </td>
                <td style={cell}>{ms(s.from)}</td>
                <td style={cell}>{ms(s.length)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {calls.map((c, i) => (
        <p key={c.span_id}>
          {calls.length > 1 ? `Model request ${i + 1}: ${described(c, c)} · ${STATUS[c.status] ?? c.status}. ` : ''}
          {figures(c)}
        </p>
      ))}
    </details>
  );
}

function Export({ sessionId }: { sessionId: string | null }) {
  const [choice, setChoice] = useState<'chat' | 'time'>(sessionId ? 'chat' : 'time');
  const [from, setFrom] = useState('');
  const [to, setTo] = useState('');
  const [preview, setPreview] = useState<{ query: string; data: Preview } | null>(null);
  const [error, setError] = useState('');

  const query = () => {
    const q = new URLSearchParams();
    if (choice === 'chat') {
      q.set('session_id', sessionId ?? '');
    } else {
      // The boxes hold local time; the gateway takes UTC.
      q.set('from', from ? new Date(from).toISOString() : '');
      q.set('to', to ? new Date(to).toISOString() : '');
    }
    return q.toString();
  };

  const look = async () => {
    setError('');
    setPreview(null);
    try {
      const q = query();
      const data = await getJson<Preview>(`/api/trace/export/preview?${q}`);
      // The download ends where the preview did.
      const exact = new URLSearchParams(q);
      exact.set('to', data.upto);
      setPreview({ query: exact.toString(), data });
    } catch (e) {
      setError(message(e));
    }
  };

  const download = async (q: string) => {
    setError('');
    try {
      const res = await fetch(`/api/trace/export?${q}`);
      if (!res.ok) {
        const body = await res.json().catch(() => null);
        throw new Error(body?.error ?? `The gateway answered ${res.status}.`);
      }
      const url = URL.createObjectURL(await res.blob());
      const link = document.createElement('a');
      link.href = url;
      link.download = 'harness-trace.json';
      link.click();
      URL.revokeObjectURL(url);
    } catch (e) {
      setError(message(e));
    }
  };

  return (
    <div>
      <h4>Save a copy</h4>
      <p>
        A file in the OpenTelemetry (OTLP) JSON format. It is saved on this computer; TOOL sends it nowhere. It holds
        times, counts, model names, where each request came from, chat ID numbers and, where a provider declined a
        request, its category. It holds no messages.
      </p>
      <fieldset style={{ border: 0, padding: 0, display: 'flex', flexWrap: 'wrap', gap: 12 }} onChange={() => setPreview(null)}>
        <legend>What to include</legend>
        <label>
          <input type="radio" name="trace-scope" checked={choice === 'chat'} disabled={!sessionId} onChange={() => setChoice('chat')} /> This chat
        </label>
        <label>
          <input type="radio" name="trace-scope" checked={choice === 'time'} onChange={() => setChoice('time')} /> Everything in a time range
        </label>
        {choice === 'time' && (
          <>
            <label>
              From <input type="datetime-local" value={from} onChange={(e) => setFrom(e.target.value)} />
            </label>
            <label>
              To <input type="datetime-local" value={to} onChange={(e) => setTo(e.target.value)} />
            </label>
          </>
        )}
      </fieldset>
      <button className="btn sm" onClick={() => void look()}>Show what is in it</button>
      {error && <p role="alert">{error}</p>}
      {preview && (
        <div role="status">
          <p>
            {n(preview.data.spans)} timed steps of {n(preview.data.turns)} replies and other requests. Chats named in it:{' '}
            {n(preview.data.chats)}. Each step carries some of these fields: {preview.data.fields.join(', ')}.
          </p>
          <button className="btn sm" disabled={preview.data.spans === 0} onClick={() => void download(preview.query)}>
            Download file
          </button>
        </div>
      )}
    </div>
  );
}

export function Panel({ sessionId }: { sessionId: string | null }) {
  // Why the switch could not be changed.
  const [error, setError] = useState('');
  const list = (chat: string) => `/api/trace/turns?session_id=${encodeURIComponent(chat)}`;
  const hasTurns = (b: unknown) => lists(b, 'turns');
  const state = useRead<Status>('/api/trace/status', (b) => typeof (b as Status | null)?.spans === 'number');
  const chat = useRead<{ turns: Span[][] }>(sessionId ? list(sessionId) : null, hasTurns);
  // An empty chat id lists the requests that belong to no chat.
  const rest = useRead<{ turns: Span[][] }>(list(''), hasTurns);
  // Each is null while it is not known: not read yet, or the read failed.
  const status = state.problem ? null : state.data;
  const turns = chat.problem ? null : (chat.data?.turns ?? null);
  const outside = rest.problem ? [] : (rest.data?.turns ?? []);

  const load = async () => {
    setError('');
    await Promise.all([state.again(), chat.again(), rest.again()]);
  };

  const change = async (enabled: boolean) => {
    setError('');
    try {
      await getJson('/api/trace/enabled', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ enabled }),
      });
      await load();
    } catch (e) {
      setError(message(e));
    }
  };

  return (
    <div className="card">
      <h3 className="card-title">How long did each reply and request take?</h3>
      <p>
        TOOL notes the times and token counts of chat replies and other model requests, such as side questions, bots and
        teams, and keeps them on this computer. Nothing is sent anywhere, which is why this is on unless you switch it
        off. Messages, replies and file names are not recorded, and temporary chats are never noted.
      </p>
      {!status && (
        <>
          <label>
            <input type="checkbox" checked={false} disabled readOnly /> Record timing
          </label>
          <p>{state.problem ? 'Whether timing is recorded is not known.' : 'Reading…'}</p>
        </>
      )}
      {status && (
        <>
          <label>
            <input type="checkbox" checked={status.enabled} onChange={(e) => void change(e.target.checked)} /> Record timing
          </label>
          <p>
            {n(status.spans)} timed steps kept (at most {n(status.max_spans)}).
            {status.dropped > 0 ? ` ${n(status.dropped)} could not be recorded since TOOL started.` : ''}
            {status.declined > 0 ? ` Declined by a provider: ${n(status.declined)} (not counted as errors).` : ''}
          </p>
        </>
      )}
      <button className="btn sm" onClick={() => void load()}>Refresh</button>
      {error && <p role="alert">{error}</p>}
      {readNote([['the recording status', state], ['the timing of this chat', chat], ['the requests outside any chat', rest]])}
      {!sessionId && <p>Open a chat to see the timing of its replies.</p>}
      {sessionId && status && turns?.length === 0 && <p>Nothing recorded for this chat yet.</p>}
      {!!turns?.length && <p>Up to 20 are shown, newest first.</p>}
      {turns?.map((spans, i) => (
        <TurnView key={spans[0]?.trace_id ?? i} spans={spans} open={i === 0} />
      ))}
      {outside.length > 0 && (
        <>
          <h4>Outside any chat</h4>
          <p>Up to 20 are shown, newest first.</p>
          {outside.map((spans, i) => (
            <TurnView key={spans[0]?.trace_id ?? i} spans={spans} open={false} />
          ))}
        </>
      )}
      <Export key={sessionId ?? ''} sessionId={sessionId} />
    </div>
  );
}

export function TracePanel({ sessionId }: { sessionId: string | null }) {
  return (
    <div style={{ padding: '0 24px 24px' }}>
      <div className="container-wide">
        <Panel key={sessionId ?? ''} sessionId={sessionId} />
      </div>
    </div>
  );
}
