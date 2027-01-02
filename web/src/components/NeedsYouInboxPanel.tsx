import React, { useEffect, useState } from 'react';
import { NoticesSection } from './notices/NoticesSection';
import { WaitingRequests } from './WaitingRequests';
import { lists, readNote, useRead } from './readOrSay';

interface InboxCard {
  id: string;
  session_id: string;
  bucket: 'needs_you' | 'working' | 'unread';
  kind: 'approval' | 'question' | 'secret_request';
  title: string;
  summary: string;
  provider?: string | null;
  payload_hash: string;
  expires_at: string;
  status: string;
  created_at: string;
  binding_note?: string;
  /** Agent whose token created the card; absent when not known. */
  asked_by_name?: string | null;
}

interface InboxCounts {
  needs_you: number;
  working: number;
  unread: number;
}

interface InboxSnapshot {
  counts: InboxCounts;
  needs_you: InboxCard[];
  working: InboxCard[];
  unread: InboxCard[];
}

interface LaneItem {
  id: string;
  session_id: string;
  kind: string;
  title: string;
  summary: string;
  expires_at: string;
}

interface Lane {
  key: 'waiting' | 'working' | 'idle';
  label: string;
  count: number;
  items: LaneItem[];
}

interface Phone {
  id: string;
  kind: string;
  name: string;
  scopes: string[];
  created_at: number;
  expires_at: number;
  revoked_at: number | null;
  active: boolean;
}

const SCOPE_WORDS: Record<string, string> = {
  read_approvals: 'see approvals',
  decide_approvals: 'approve or deny with the code',
};

const day = (unix: number) => new Date(unix * 1000).toLocaleDateString();

/// Chats grouped as Waiting for you / Working / Idle. Each item appears once.
const LanesView: React.FC<{ lanes: Lane[] }> = ({ lanes }) => (
  <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(200px, 1fr))', gap: 12, marginBottom: 12 }}>
    {lanes.map((lane) => (
      <div key={lane.key} style={{ border: '1px solid var(--border)', borderRadius: 10, padding: 10 }}>
        <strong>
          {lane.label} ({lane.count})
        </strong>
        {lane.items.length === 0 ? (
          <p className="muted" style={{ margin: '6px 0 0', fontSize: 12 }}>
            Nothing here.
          </p>
        ) : (
          <ul style={{ margin: '6px 0 0', paddingLeft: 16, fontSize: 12 }}>
            {lane.items.slice(0, 8).map((i) => (
              <li key={i.id}>
                {i.title}
                <span className="muted"> · {i.summary}</span>
              </li>
            ))}
            {lane.items.length > 8 && <li className="muted">and {lane.items.length - 8} more</li>}
          </ul>
        )}
      </div>
    ))}
  </div>
);

/// Phones that may see approvals and approve or deny them with the code.
export const PhonesSection: React.FC = () => {
  const listed = useRead<Phone[]>('/api/principals', Array.isArray);
  const phones = listed.data?.filter((r) => r.kind === 'device') ?? null;
  const load = listed.again;
  const [name, setName] = useState('');
  const [canDecide, setCanDecide] = useState(true);
  const [days, setDays] = useState(7);
  const [newToken, setNewToken] = useState<string | null>(null);
  const [msg, setMsg] = useState<string | null>(null);

  const add = async () => {
    setNewToken(null);
    const scopes = canDecide ? ['read_approvals', 'decide_approvals'] : ['read_approvals'];
    // Stays when the answer, or the code in it, is lost.
    let said = `Could not confirm that ${name.trim()} was added. It may be in the list with a code nobody saw: if so, remove it there.`;
    try {
      const res = await fetch('/api/principals/devices', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ name: name.trim(), scopes, ttl_days: days }),
      });
      const d = await res.json().catch(() => ({}));
      if (!res.ok) said = d.error || 'Could not add the phone.';
      else if (d.token) {
        setNewToken(d.token);
        setName('');
        said = 'Phone added. Copy the token now: it is shown only once.';
      }
    } catch {
      // said below
    }
    setMsg(said);
    await load();
  };

  const remove = async (p: Phone) => {
    try {
      const res = await fetch(`/api/principals/${encodeURIComponent(p.id)}`, { method: 'DELETE' });
      setMsg(res.ok ? `${p.name} removed. Its token stopped working now.` : 'Could not remove the phone.');
    } catch {
      setMsg(`Could not confirm that ${p.name} was removed. Check the list.`);
    }
    setNewToken(null);
    await load();
  };

  return (
    <div style={{ borderTop: '1px solid var(--border)', marginTop: 16, paddingTop: 12 }}>
      <h4 style={{ margin: '0 0 4px' }}>Phones</h4>
      <p className="muted" style={{ margin: '0 0 8px', fontSize: 12 }}>
        A phone token can only list approvals and approve or deny one with its code. It cannot run tools, read chats
        or see codes. This computer only accepts connections from itself, so a phone needs a forward to it (for
        example an SSH tunnel); no phone app ships yet.
      </p>
      <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6, alignItems: 'center', marginBottom: 8 }}>
        <input
          className="input"
          placeholder="Phone name"
          value={name}
          maxLength={64}
          onChange={(e) => setName(e.target.value)}
          style={{ flex: '1 1 140px', minHeight: 32 }}
        />
        <label style={{ fontSize: 12 }}>
          <input type="checkbox" checked={canDecide} onChange={(e) => setCanDecide(e.target.checked)} /> Can approve or
          deny
        </label>
        <label style={{ fontSize: 12 }}>
          Days{' '}
          <input
            type="number"
            className="input"
            min={1}
            max={30}
            value={days}
            onChange={(e) => setDays(Math.max(1, Math.min(30, Number(e.target.value) || 7)))}
            style={{ width: 60 }}
          />
        </label>
        <button className="btn sm primary" disabled={!name.trim()} onClick={add}>
          Add phone
        </button>
      </div>
      {msg && (
        <div className="muted" style={{ fontSize: 12, marginBottom: 6 }}>
          {msg}
        </div>
      )}
      {newToken && (
        <div className="mono" style={{ fontSize: 12, wordBreak: 'break-all', marginBottom: 8 }}>
          {newToken}
        </div>
      )}
      {readNote([['the list of phones', listed]], !!phones?.length)}
      {!phones?.length ? (
        !listed.problem && (
          <p className="muted" style={{ fontSize: 12 }}>
            {phones ? 'No phones added.' : 'Reading the list of phones…'}
          </p>
        )
      ) : (
        <ul style={{ margin: 0, paddingLeft: 16, fontSize: 12 }}>
          {phones.map((p) => (
            <li key={p.id} style={{ marginBottom: 4 }}>
              <strong>{p.name}</strong> · can {p.scopes.map((s) => SCOPE_WORDS[s] ?? s).join(', ')} ·{' '}
              {p.active ? `works until ${day(p.expires_at)}` : p.revoked_at ? 'removed' : 'expired'}{' '}
              {p.active && (
                <button className="btn sm danger" onClick={() => remove(p)}>
                  Remove
                </button>
              )}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
};

/// The code field and buttons of one approval, with the gateway's note about
/// what the approval is tied to, when it sent one.
export const InboxApprovalControls: React.FC<{
  card: { id: string; binding_note?: string };
  code: string;
  onCode: (code: string) => void;
  onDecide: (decision: 'approved' | 'denied') => void;
}> = ({ card, code, onCode, onDecide }) => {
  const noteId = card.binding_note ? `binding-note-${card.id}` : undefined;
  return (
    <>
      {card.binding_note && (
        <div id={noteId} className="muted" style={{ fontSize: 12 }}>
          {card.binding_note}
        </div>
      )}
      <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
        <input
          type="text"
          className="input"
          placeholder="Single-use approval code"
          aria-label="Single-use approval code"
          aria-describedby={noteId}
          value={code}
          onChange={(e) => onCode(e.target.value)}
          style={{ flex: '1 1 140px', minHeight: 36 }}
        />
        <button className="btn sm primary" style={{ minHeight: 36 }} onClick={() => onDecide('approved')}>
          Approve
        </button>
        <button className="btn sm danger" style={{ minHeight: 36 }} onClick={() => onDecide('denied')}>
          Deny
        </button>
      </div>
    </>
  );
};

export const NeedsYouInboxPanel: React.FC = () => {
  const [bucket, setBucket] = useState<'needs_you' | 'working' | 'unread'>('needs_you');
  // 'unknown' once the stream says the gateway could not read the inbox.
  const [liveCounts, setLiveCounts] = useState<InboxCounts | 'unknown' | null>(null);
  const [inputs, setInputs] = useState<Record<string, string>>({});
  const [feedback, setFeedback] = useState<string | null>(null);

  // The two reads fail or succeed on their own.
  const inbox = useRead<InboxSnapshot>(
    '/api/inbox',
    (b) => lists(b, 'needs_you', 'working', 'unread') && typeof (b as InboxSnapshot).counts?.needs_you === 'number',
    (data) => setLiveCounts(data?.counts ?? null),
  );
  const overview = useRead<{ lanes: Lane[] }>('/api/inbox/lanes', (b) => lists(b, 'lanes'));
  // Old lanes are taken off: their counts would read as current.
  const unknown = liveCounts === 'unknown';
  const lanes = overview.problem || unknown ? [] : (overview.data?.lanes ?? []);
  const loadInbox = async () => {
    await Promise.all([inbox.again(), overview.again()]);
  };

  useEffect(() => {
    const controller = new AbortController();
    (async () => {
      try {
        const res = await fetch('/api/inbox/stream', {
          headers: { Accept: 'text/event-stream' },
          signal: controller.signal,
        });
        if (!res.ok || !res.body) return;
        const reader = res.body.getReader();
        const decoder = new TextDecoder();
        let buf = '';
        let event = '';
        while (true) {
          const { value, done } = await reader.read();
          if (done) break;
          buf += decoder.decode(value, { stream: true });
          let nl = buf.indexOf('\n');
          while (nl !== -1) {
            const line = buf.slice(0, nl).trim();
            buf = buf.slice(nl + 1);
            if (line.startsWith('event:')) event = line.slice(6).trim();
            if (line.startsWith('data:')) {
              if (event === 'counts-unknown') setLiveCounts('unknown');
              try {
                const parsed = JSON.parse(line.slice(5).trim());
                if (typeof parsed.needs_you === 'number') {
                  setLiveCounts(parsed);
                }
              } catch {
                // ignore malformed frame
              }
            }
            nl = buf.indexOf('\n');
          }
        }
      } catch {
        // stream closed
      }
    })();
    return () => controller.abort();
  }, []);

  // A count from before a failed read is not shown; the stream may send newer ones.
  const counts = liveCounts === 'unknown' ? null : (liveCounts ?? (inbox.problem ? null : (inbox.data?.counts ?? null)));
  const count = (which: keyof InboxCounts) => counts?.[which] ?? 'unknown';
  const activeCards = inbox.data?.[bucket] ?? [];

  const handleApprovalDecision = async (card: InboxCard, code: string, decision: 'approved' | 'denied') => {
    if (!code.trim()) {
      setFeedback('Enter the single-use approval code to decide.');
      return;
    }
    const res = await fetch(`/api/inbox/cards/${encodeURIComponent(card.id)}/decide`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        payload_hash: card.payload_hash,
        code: code.trim(),
        decision,
      }),
    });
    const d = await res.json().catch(() => ({}));
    setFeedback(res.ok ? `Approval ${decision}.` : d.error || 'Decision failed.');
    await loadInbox();
  };

  const handleSecretSubmit = async (card: InboxCard) => {
    const val = (inputs[card.id] ?? '').trim();
    if (!val) return;
    // Clear input immediately so the secret never lingers in component state
    setInputs((prev) => ({ ...prev, [card.id]: '' }));
    const res = await fetch(`/api/inbox/cards/${encodeURIComponent(card.id)}/secret`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ payload_hash: card.payload_hash, secret: val }),
    });
    const d = await res.json().catch(() => ({}));
    const where =
      d.kept === true
        ? " in your system's key store. It stays after a restart."
        : d.kept === false
          ? ' in memory only. Enter it again after a restart.'
          : '.';
    setFeedback(
      res.ok
        ? [`Saved the ${card.provider} key${where}`, d.notice].filter(Boolean).join(' ')
        : d.error || 'Failed to store secret.',
    );
    await loadInbox();
  };

  const handleQuestionAnswer = async (card: InboxCard) => {
    const val = (inputs[card.id] ?? '').trim();
    if (!val) return;
    setInputs((prev) => ({ ...prev, [card.id]: '' }));
    const res = await fetch(`/api/inbox/cards/${encodeURIComponent(card.id)}/answer`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ payload_hash: card.payload_hash, answer: val }),
    });
    const d = await res.json().catch(() => ({}));
    setFeedback(res.ok ? 'Answer recorded.' : d.error || 'Failed to submit answer.');
    await loadInbox();
  };

  return (
    <div className="card" style={{ marginBottom: 16 }}>
      <div className="card-header" style={{ flexWrap: 'wrap', gap: 10 }}>
        <div>
          <h3 className="card-title">Needs you</h3>
          <p className="muted" style={{ margin: '4px 0 0' }}>
            Approvals, questions and key requests from your chats. Approving needs the approval's one-time code.
            Keys you enter go to your system&apos;s key store, or stay in memory if it can&apos;t keep them. They never go to chats or logs.
          </p>
        </div>
        <div className="control-group" style={{ flexWrap: 'wrap', gap: 8 }}>
          <button
            className={`btn sm ${bucket === 'needs_you' ? 'primary' : ''}`}
            onClick={() => setBucket('needs_you')}
          >
            Needs You ({count('needs_you')})
          </button>
          <button
            className={`btn sm ${bucket === 'working' ? 'primary' : ''}`}
            onClick={() => setBucket('working')}
          >
            Working ({count('working')})
          </button>
          <button
            className={`btn sm ${bucket === 'unread' ? 'primary' : ''}`}
            onClick={() => setBucket('unread')}
          >
            Unread ({count('unread')})
          </button>
          <button className="btn sm" onClick={loadInbox}>
            Refresh
          </button>
        </div>
      </div>

      <NoticesSection />

      <WaitingRequests onDecided={() => void loadInbox()} />

      {readNote([['the inbox', inbox], ['the overview of chats', overview]], !!inbox.problem && activeCards.length > 0)}
      {lanes.length > 0 && <LanesView lanes={lanes} />}

      {feedback && (
        <div className="muted" style={{ marginBottom: 10, fontSize: 12 }}>
          {feedback}
        </div>
      )}

      {activeCards.length === 0 ? (
        !inbox.problem && !unknown && <p className="muted">{inbox.data ? 'No items in this bucket.' : 'Reading the inbox…'}</p>
      ) : (
        <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(260px, 1fr))', gap: 12 }}>
          {activeCards.map((card) => (
            <div
              key={card.id}
              style={{
                border: '1px solid var(--border)',
                borderRadius: 10,
                padding: 12,
                display: 'flex',
                flexDirection: 'column',
                gap: 8,
              }}
            >
              <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8 }}>
                <strong>{card.title}</strong>
                <span className="badge">{card.kind}</span>
              </div>
              {card.asked_by_name && (
                <div className="muted" style={{ fontSize: 12 }}>{`Asked by agent ${card.asked_by_name}`}</div>
              )}
              <div style={{ fontSize: 13 }}>{card.summary}</div>
              <div className="mono muted" style={{ fontSize: 11, wordBreak: 'break-all' }}>
                hash: {card.payload_hash.slice(0, 12)}…
                {card.expires_at ? ` · expires ${card.expires_at.slice(0, 19)}` : ''}
              </div>

              {bucket === 'needs_you' && card.kind === 'approval' && (
                <InboxApprovalControls
                  card={card}
                  code={inputs[card.id] ?? ''}
                  onCode={(code) => setInputs((p) => ({ ...p, [card.id]: code }))}
                  onDecide={(decision) => handleApprovalDecision(card, inputs[card.id] ?? '', decision)}
                />
              )}

              {bucket === 'needs_you' && card.kind === 'secret_request' && (
                <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
                  <input
                    type="password"
                    autoComplete="off"
                    className="input"
                    placeholder={`Secret for ${card.provider || 'provider'}`}
                    value={inputs[card.id] ?? ''}
                    onChange={(e) => setInputs((p) => ({ ...p, [card.id]: e.target.value }))}
                    style={{ flex: '1 1 160px', minHeight: 36 }}
                  />
                  <button
                    className="btn sm primary"
                    style={{ minHeight: 36 }}
                    onClick={() => handleSecretSubmit(card)}
                  >
                    Store in Vault
                  </button>
                </div>
              )}

              {bucket === 'needs_you' && card.kind === 'question' && (
                <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
                  <input
                    type="text"
                    className="input"
                    placeholder="Your reply…"
                    value={inputs[card.id] ?? ''}
                    onChange={(e) => setInputs((p) => ({ ...p, [card.id]: e.target.value }))}
                    style={{ flex: '1 1 160px', minHeight: 36 }}
                  />
                  <button
                    className="btn sm primary"
                    style={{ minHeight: 36 }}
                    onClick={() => handleQuestionAnswer(card)}
                  >
                    Reply
                  </button>
                </div>
              )}
            </div>
          ))}
        </div>
      )}

      <PhonesSection />
    </div>
  );
};
