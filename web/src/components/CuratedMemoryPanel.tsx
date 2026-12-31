import { useEffect, useRef, useState } from 'react';
import { lists, readNote, useRead } from './readOrSay';
import { SuggestNotes } from './SuggestNotes';
import { MemoryLedgerSection } from './MemoryLedgerSection';

interface DreamProposalItem {
  id: string;
  state: string;
  title: string;
  content: string;
  privacy_class: string;
}

interface DreamRunReport {
  proposals: DreamProposalItem[];
  skipped_temporary: number;
  skipped_secret: number;
  skipped_duplicate: number;
  skipped_empty: number;
  skipped_over_limit: number;
}

function isDreamProposalItem(v: unknown): v is DreamProposalItem {
  if (!v || typeof v !== 'object') return false;
  const p = v as Record<string, unknown>;
  return (
    typeof p.id === 'string' &&
    p.state === 'Proposed' &&
    typeof p.title === 'string' &&
    typeof p.content === 'string' &&
    typeof p.privacy_class === 'string'
  );
}

function isDreamRunReport(v: unknown): v is DreamRunReport {
  if (!v || typeof v !== 'object') return false;
  const r = v as Record<string, unknown>;
  return (
    Array.isArray(r.proposals) &&
    r.proposals.every(isDreamProposalItem) &&
    typeof r.skipped_temporary === 'number' &&
    typeof r.skipped_secret === 'number' &&
    typeof r.skipped_duplicate === 'number' &&
    typeof r.skipped_empty === 'number' &&
    typeof r.skipped_over_limit === 'number'
  );
}

function dreamPrivacyLabel(raw: string): string {
  if (raw === 'api_ok') return 'API allowed';
  if (raw === 'local_only') return 'Local Only';
  return 'Privacy unknown';
}

// Curated memory (#35). Owner-only screen.
// Notes reach the AI only after you approve them here. Nothing is written
// in the background: notes come from you, from an agent you gave the
// "memory.propose" permission, or from a local model when you ask it to
// read a chat.

type NoteState = 'candidate' | 'review' | 'blocked' | 'approved' | 'rejected' | 'quarantined' | 'superseded';

interface Note {
  id: string;
  title: string;
  content: string;
  tier: 'personal' | 'accepted';
  state: NoteState;
  proposed_by: string;
  source_session_id: string;
  rationale: string;
  created_at: number;
  expires_at: number | null;
  decided_by: string | null;
  block_reason: string | null;
  supersedes: string | null;
  origin_local_only: boolean;
  origin_privacy: string;
  conflicts_with: string[];
}

const STATE_LABEL: Record<NoteState, string> = {
  candidate: 'Waiting for you',
  review: 'Waiting for you (changes an approved note)',
  blocked: 'Blocked',
  approved: 'Approved — used in chats',
  rejected: 'Rejected',
  quarantined: 'Expired — no longer used',
  superseded: 'Replaced by a newer note',
};

async function errorText(res: Response): Promise<string> {
  try {
    const d = await res.json();
    if (d && typeof d.error === 'string') return d.error;
  } catch {
    /* not JSON */
  }
  return `Request failed (HTTP ${res.status}).`;
}

const PRIVACY_NOTE: Record<string, string> = {
  local_only:
    'Written in a Local Only chat (or while Local Only was on): it stays in that chat and is only sent to models on this computer.',
  fleet: 'Written in a Linked devices chat: it stays in that chat and is only sent to models on this computer until devices can be linked.',
  self_hosted:
    'Written in a My own computers chat: it stays in that chat and is only sent where My own computers (or a stricter setting) allows.',
};

function age(unix: number, now: number): string {
  const s = Math.max(0, now - unix);
  if (s < 3600) return `${Math.max(1, Math.round(s / 60))} min ago`;
  if (s < 86400) return `${Math.round(s / 3600)} h ago`;
  return `${Math.round(s / 86400)} days ago`;
}

function expiry(unix: number | null, now: number): string {
  if (!unix) return '';
  const s = unix - now;
  if (s <= 0) return 'expired';
  return `expires in ${Math.max(1, Math.round(s / 86400))} days`;
}

const fromChat = (n: Note) => n.source_session_id !== 'owner';

function source(n: Note): string {
  const who =
    n.proposed_by === 'owner' || n.proposed_by.startsWith('owner:')
      ? 'you'
      : n.proposed_by.startsWith('suggested:')
        ? 'a local model you asked'
        : n.proposed_by;
  const chat = fromChat(n) ? `chat ${n.source_session_id.slice(0, 8)}` : 'no chat';
  const where = n.tier === 'personal' ? 'that chat only' : 'all chats';
  return `From ${who} in ${chat} · used in ${where}`;
}

export function CuratedMemoryPanel({ activeSessionId }: { activeSessionId: string | null }) {
  const saved = useRead<{ notes: Note[]; now?: number }>('/api/memory/curated', (b) => lists(b, 'notes'));
  // Null while not known: not read yet, or the read failed.
  const notes = saved.problem ? null : (saved.data?.notes ?? null);
  const [opened] = useState(() => Math.floor(Date.now() / 1000));
  const now = typeof saved.data?.now === 'number' ? saved.data.now : opened;
  const load = saved.again;
  // Why an action did not happen.
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);
  const [showDone, setShowDone] = useState(false);
  const [form, setForm] = useState({ title: '', content: '', thisChatOnly: true });
  const [dreamPreview, setDreamPreview] = useState<DreamRunReport | null>(null);
  const [dreamBusy, setDreamBusy] = useState(false);
  const [dreamError, setDreamError] = useState('');
  const [dreamSentIds, setDreamSentIds] = useState<string[]>([]);
  const dreamReqSeq = useRef(0);
  const dreamAbort = useRef<AbortController | null>(null);

  useEffect(() => {
    dreamReqSeq.current += 1;
    dreamAbort.current?.abort();
    dreamAbort.current = null;
    setDreamPreview(null);
    setDreamBusy(false);
    setDreamError('');
    setDreamSentIds([]);
    return () => {
      dreamAbort.current?.abort();
    };
  }, [activeSessionId]);

  const previewDream = async () => {
    if (!activeSessionId) return;
    dreamAbort.current?.abort();
    const controller = new AbortController();
    dreamAbort.current = controller;
    const seq = ++dreamReqSeq.current;
    setDreamBusy(true);
    setDreamError('');
    setDreamPreview(null);
    setDreamSentIds([]);
    try {
      const res = await fetch('/api/memory/curated/dream-preview', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ session_id: activeSessionId }),
        signal: controller.signal,
      });
      if (seq !== dreamReqSeq.current) return;
      if (!res.ok) {
        setDreamError(await errorText(res));
        return;
      }
      const d = await res.json().catch(() => null);
      if (seq !== dreamReqSeq.current) return;
      if (!d || d.propose_only !== true || d.stored !== false || !isDreamRunReport(d.report)) {
        setDreamError('Unexpected response from dream preview.');
        return;
      }
      setDreamPreview(d.report);
    } catch (e) {
      if (controller.signal.aborted || seq !== dreamReqSeq.current) return;
      setDreamError(e instanceof Error ? e.message : String(e));
    } finally {
      if (seq === dreamReqSeq.current) {
        setDreamBusy(false);
      }
    }
  };

  const sendDreamToReview = async (candidate: DreamProposalItem) => {
    const seq = dreamReqSeq.current;
    const sid = activeSessionId;
    if (!sid) return;
    setBusy(true);
    setError('');
    setNotice('');
    try {
      const res = await fetch('/api/memory/curated/propose', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          title: candidate.title,
          content: candidate.content,
          session_id: sid,
        }),
      });
      if (!res.ok) {
        if (seq === dreamReqSeq.current) setError(await errorText(res));
      } else if (seq === dreamReqSeq.current) {
        setDreamSentIds((prev) => (prev.includes(candidate.id) ? prev : [...prev, candidate.id]));
        setNotice('Saved for review. Approve it below to start using it.');
      }
    } catch (e) {
      if (seq === dreamReqSeq.current) setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
      await load();
    }
  };

  const run = async (what: () => Promise<Response>, done: string) => {
    setBusy(true);
    setError('');
    setNotice('');
    try {
      const res = await what();
      if (!res.ok) setError(await errorText(res));
      else setNotice(done);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
      await load();
    }
  };

  const decide = (id: string, approve: boolean, scope?: 'this_chat' | 'all_chats') =>
    run(
      () =>
        fetch(`/api/memory/curated/${encodeURIComponent(id)}/decide`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(scope ? { approve, scope } : { approve }),
        }),
      approve ? 'Approved. It will be used from the next message.' : 'Rejected. It will not be used.',
    );

  const propose = () => {
    if (form.thisChatOnly && !activeSessionId) {
      setError('Open a chat first, or untick "Only this chat".');
      return;
    }
    const body: Record<string, string> = { title: form.title, content: form.content };
    if (form.thisChatOnly && activeSessionId) body.session_id = activeSessionId;
    else body.tier = 'accepted';
    void run(
      () =>
        fetch('/api/memory/curated/propose', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(body),
        }),
      'Saved for review. Approve it below to start using it.',
    ).then(() => setForm({ title: '', content: '', thisChatOnly: form.thisChatOnly }));
  };

  const isWaiting = (n: Note) => n.state === 'candidate' || n.state === 'review' || n.state === 'blocked';
  const waiting = (notes ?? []).filter(isWaiting);
  const done = (notes ?? []).filter((n) => !isWaiting(n));
  const byId = new Map((notes ?? []).map((n) => [n.id, n]));

  const row = (n: Note) => (
    <div key={n.id} style={{ borderTop: '1px solid var(--border)', padding: '10px 0' }}>
      <div style={{ display: 'flex', justifyContent: 'space-between', gap: 8, flexWrap: 'wrap' }}>
        <strong>{n.title || 'Note'}</strong>
        <span>{STATE_LABEL[n.state]}</span>
      </div>
      <div style={{ whiteSpace: 'pre-wrap', margin: '4px 0' }}>{n.content}</div>
      <div style={{ fontSize: 12, opacity: 0.8 }}>
        {source(n)} · {age(n.created_at, now)}
        {n.expires_at ? ` · ${expiry(n.expires_at, now)}` : ''}
        {n.rationale ? ` · Why: ${n.rationale}` : ''}
      </div>
      {n.origin_local_only && (
        <div style={{ marginTop: 4 }}>
          {PRIVACY_NOTE[n.origin_privacy] ??
            'Written under a stricter privacy setting: it stays in that chat and is only used when that setting (or a stricter one) applies.'}
        </div>
      )}
      {n.block_reason && <div style={{ color: 'var(--danger, #b42318)', marginTop: 4 }}>{n.block_reason}</div>}
      {n.supersedes && (
        <div style={{ marginTop: 4 }}>
          Approving replaces: "{byId.get(n.supersedes)?.content ?? n.supersedes}"
        </div>
      )}
      {n.conflicts_with.length > 0 && (
        <div style={{ color: 'var(--warning, #b54708)', marginTop: 4 }}>
          This may contradict an approved note:{' '}
          {n.conflicts_with.map((id) => `"${byId.get(id)?.content ?? id}"`).join(', ')}
        </div>
      )}
      {isWaiting(n) && (
        <div className="control-group" style={{ marginTop: 6 }}>
          {n.state !== 'blocked' && !fromChat(n) && (
            <button className="btn sm" disabled={busy} onClick={() => void decide(n.id, true)}>
              Approve
            </button>
          )}
          {n.state !== 'blocked' && fromChat(n) && (
            <button className="btn sm" disabled={busy} onClick={() => void decide(n.id, true, 'this_chat')}>
              Approve for that chat
            </button>
          )}
          {n.state !== 'blocked' && fromChat(n) && !n.origin_local_only && (
            <button className="btn sm" disabled={busy} onClick={() => void decide(n.id, true, 'all_chats')}>
              Approve for all chats
            </button>
          )}
          <button className="btn sm" disabled={busy} onClick={() => void decide(n.id, false)}>
            Reject
          </button>
        </div>
      )}
    </div>
  );

  return (
    <div className="card">
      <div className="card-header">
        <h3 className="card-title">Memory to review ({notes ? waiting.length : 'unknown'})</h3>
        <button className="btn sm" onClick={() => void load()} disabled={busy}>
          Refresh
        </button>
      </div>
      <p style={{ marginTop: 0 }}>
        Saved notes are given to the AI as background facts, but only after you approve them. Approved notes expire (after 90
        days unless set otherwise) and then stop being used.
      </p>
      {/* Always there, so that what appears in it is announced. */}
      <div role="status">
        {error && <div style={{ color: 'var(--danger, #b42318)' }}>{error}</div>}
        {notice && <div>{notice}</div>}
      </div>
      {readNote([['the notes', saved]])}

      <SuggestNotes activeSessionId={activeSessionId} onDone={() => void load()} />

      {activeSessionId && (
        <div style={{ borderTop: '1px solid var(--border)', padding: '10px 0', display: 'flex', flexDirection: 'column', gap: 6 }}>
          <strong>Preview dream diffs (propose-only)</strong>
          <span style={{ fontSize: 12, opacity: 0.85 }}>
            Scans this chat locally with no model call and writes nothing until you send a candidate to review.
          </span>
          <div className="control-group">
            <button type="button" className="btn sm" disabled={dreamBusy || busy} onClick={() => void previewDream()}>
              {dreamBusy ? 'Previewing…' : 'Preview dream diffs'}
            </button>
          </div>
          {dreamError && <div style={{ color: 'var(--danger, #b42318)' }}>{dreamError}</div>}
          {dreamPreview && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
              <div style={{ fontSize: 12, opacity: 0.8 }}>
                Skipped — temporary: {dreamPreview.skipped_temporary}, secret: {dreamPreview.skipped_secret}, duplicate:{' '}
                {dreamPreview.skipped_duplicate}, empty: {dreamPreview.skipped_empty}, over limit:{' '}
                {dreamPreview.skipped_over_limit}
              </div>
              {dreamPreview.proposals.length === 0 ? (
                <div style={{ fontSize: 12 }}>No new candidate notes found.</div>
              ) : (
                dreamPreview.proposals.map((p) => {
                  const sent = dreamSentIds.includes(p.id);
                  return (
                    <div key={p.id} style={{ borderTop: '1px solid var(--border)', padding: '8px 0' }}>
                      <div style={{ display: 'flex', justifyContent: 'space-between', gap: 8, flexWrap: 'wrap' }}>
                        <strong>{p.title || 'Candidate note'}</strong>
                        <span style={{ fontSize: 12, opacity: 0.8 }}>{dreamPrivacyLabel(p.privacy_class)}</span>
                      </div>
                      <div style={{ whiteSpace: 'pre-wrap', margin: '4px 0' }}>{p.content}</div>
                      <div className="control-group">
                        <button
                          type="button"
                          className="btn sm"
                          disabled={busy || sent}
                          onClick={() => void sendDreamToReview(p)}
                        >
                          {sent ? 'Sent to review' : 'Send to review'}
                        </button>
                      </div>
                    </div>
                  );
                })
              )}
            </div>
          )}
        </div>
      )}

      <div style={{ display: 'flex', flexDirection: 'column', gap: 6, margin: '8px 0' }}>
        <input
          placeholder="Title (optional), e.g. Deploy target"
          value={form.title}
          onChange={(e) => setForm({ ...form, title: e.target.value })}
        />
        <textarea
          placeholder="The fact to remember, e.g. Deploys go to the staging cluster first."
          rows={2}
          value={form.content}
          onChange={(e) => setForm({ ...form, content: e.target.value })}
        />
        <label>
          <input
            type="checkbox"
            checked={form.thisChatOnly}
            onChange={(e) => setForm({ ...form, thisChatOnly: e.target.checked })}
          />{' '}
          Only this chat
        </label>
        <div className="control-group">
          <button className="btn sm" disabled={busy || !form.content.trim()} onClick={propose}>
            Propose note
          </button>
        </div>
      </div>

      {notes && waiting.length === 0 ? <p>Nothing is waiting for review.</p> : waiting.map(row)}

      <div className="control-group" style={{ marginTop: 8 }}>
        <button className="btn sm" onClick={() => setShowDone(!showDone)}>
          {showDone ? 'Hide decided notes' : `Show decided notes (${notes ? done.length : 'unknown'})`}
        </button>
        <button
          className="btn sm"
          disabled={busy}
          onClick={() => void run(() => fetch('/api/memory/curated/sweep', { method: 'POST' }), 'Expired notes were taken out of use.')}
        >
          Check expiry now
        </button>
        <button
          className="btn sm"
          disabled={busy}
          onClick={() =>
            void run(() => fetch('/api/memory/curated/prune', { method: 'POST' }), 'Rejected, expired and replaced notes were deleted.')
          }
        >
          Delete rejected and expired
        </button>
      </div>
      {showDone && done.map(row)}
      <MemoryLedgerSection activeSessionId={activeSessionId} />
    </div>
  );
}
