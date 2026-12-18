import React, { useEffect, useState } from 'react';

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

export const NeedsYouInboxPanel: React.FC = () => {
  const [bucket, setBucket] = useState<'needs_you' | 'working' | 'unread'>('needs_you');
  const [snapshot, setSnapshot] = useState<InboxSnapshot>({
    counts: { needs_you: 0, working: 0, unread: 0 },
    needs_you: [],
    working: [],
    unread: [],
  });
  const [liveCounts, setLiveCounts] = useState<InboxCounts | null>(null);
  const [inputs, setInputs] = useState<Record<string, string>>({});
  const [feedback, setFeedback] = useState<string | null>(null);

  const loadInbox = async () => {
    try {
      const res = await fetch('/api/inbox');
      if (res.ok) {
        const data: InboxSnapshot = await res.json();
        setSnapshot(data);
        setLiveCounts(data.counts);
      }
    } catch {
      // gateway offline
    }
  };

  useEffect(() => {
    loadInbox();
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
        while (true) {
          const { value, done } = await reader.read();
          if (done) break;
          buf += decoder.decode(value, { stream: true });
          let nl = buf.indexOf('\n');
          while (nl !== -1) {
            const line = buf.slice(0, nl).trim();
            buf = buf.slice(nl + 1);
            if (line.startsWith('data:')) {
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

  const counts = liveCounts ?? snapshot.counts;
  const activeCards =
    bucket === 'needs_you'
      ? snapshot.needs_you
      : bucket === 'working'
        ? snapshot.working
        : snapshot.unread;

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
        decided_by: 'owner-mobile-inbox',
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
    setFeedback(
      res.ok
        ? 'Secret stored directly in OS keychain vault (omitted from logs & transcripts).'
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
          <h3 className="card-title">Needs-You Inbox (Hash &amp; Expiry Bound)</h3>
          <p className="muted" style={{ margin: '4px 0 0' }}>
            Mobile-ready approval, question, and secret cards with live SSE counts. Secrets go straight to the OS
            keychain vault — never transcripts or logs.
          </p>
        </div>
        <div className="control-group" style={{ flexWrap: 'wrap', gap: 8 }}>
          <button
            className={`btn sm ${bucket === 'needs_you' ? 'primary' : ''}`}
            onClick={() => setBucket('needs_you')}
          >
            Needs You ({counts.needs_you})
          </button>
          <button
            className={`btn sm ${bucket === 'working' ? 'primary' : ''}`}
            onClick={() => setBucket('working')}
          >
            Working ({counts.working})
          </button>
          <button
            className={`btn sm ${bucket === 'unread' ? 'primary' : ''}`}
            onClick={() => setBucket('unread')}
          >
            Unread ({counts.unread})
          </button>
          <button className="btn sm" onClick={loadInbox}>
            Refresh
          </button>
        </div>
      </div>

      {feedback && (
        <div className="muted" style={{ marginBottom: 10, fontSize: 12 }}>
          {feedback}
        </div>
      )}

      {activeCards.length === 0 ? (
        <p className="muted">No items in this bucket.</p>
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
              <div style={{ fontSize: 13 }}>{card.summary}</div>
              <div className="mono muted" style={{ fontSize: 11, wordBreak: 'break-all' }}>
                hash: {card.payload_hash.slice(0, 12)}…
                {card.expires_at ? ` · expires ${card.expires_at.slice(0, 19)}` : ''}
              </div>

              {bucket === 'needs_you' && card.kind === 'approval' && (
                <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
                  <input
                    type="text"
                    className="input"
                    placeholder="Single-use approval code"
                    value={inputs[card.id] ?? ''}
                    onChange={(e) => setInputs((p) => ({ ...p, [card.id]: e.target.value }))}
                    style={{ flex: '1 1 140px', minHeight: 36 }}
                  />
                  <button
                    className="btn sm primary"
                    style={{ minHeight: 36 }}
                    onClick={() => handleApprovalDecision(card, inputs[card.id] ?? '', 'approved')}
                  >
                    Approve
                  </button>
                  <button
                    className="btn sm danger"
                    style={{ minHeight: 36 }}
                    onClick={() => handleApprovalDecision(card, inputs[card.id] ?? '', 'denied')}
                  >
                    Deny
                  </button>
                </div>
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
    </div>
  );
};
