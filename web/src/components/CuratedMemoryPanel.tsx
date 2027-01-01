import { useState } from 'react';
import { lists, readNote, useRead } from './readOrSay';
import { SuggestNotes } from './SuggestNotes';
import { MemoryLedgerSection } from './MemoryLedgerSection';
import { noteChange } from './NoteChange';
import { answerLost } from '../mobile/shell/reach';
import { CHANGED_SINCE, type ChangeTarget } from './noteDiff';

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
  removes?: boolean;
  target?: ChangeTarget | null;
}

const STATE_LABEL: Record<NoteState, string> = {
  candidate: 'Waiting for you',
  review: 'Waiting for you (changes an approved note)',
  blocked: 'Blocked',
  approved: 'Approved — used in chats',
  rejected: 'Rejected',
  quarantined: 'Expired — no longer used',
  superseded: 'Replaced or removed — no longer used',
};

const REMOVAL_LABEL: Partial<Record<NoteState, string>> = {
  review: 'Waiting for you (removes an approved note)',
  superseded: 'Removal you approved',
};

async function errorText(res: Response): Promise<string> {
  try {
    const d = await res.json();
    if (d && typeof d.error === 'string') return d.error;
  } catch {
    /* not JSON */
  }
  // No words from the gateway: something on the way may have lost its answer.
  return answerLost(res.status) ? UNCONFIRMED : `Request failed (HTTP ${res.status}).`;
}

const UNCONFIRMED = 'Could not confirm that this was done. Check the list before you try again.';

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
  const from = `From ${who} in ${chat}`;
  // A removal is used nowhere: it says what it takes the note out of, while
  // that note is known.
  if (n.removes) return n.target ? `${from} · removes it from ${n.target.tier === 'personal' ? 'that chat' : 'all chats'}` : from;
  return `${from} · used in ${n.tier === 'personal' ? 'that chat only' : 'all chats'}`;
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

  const run = async (what: () => Promise<Response>, done: string) => {
    setBusy(true);
    setError('');
    setNotice('');
    try {
      const res = await what();
      if (res.ok) setNotice(done);
      else setError(await errorText(res));
    } catch {
      setError(UNCONFIRMED);
    } finally {
      setBusy(false);
      await load();
    }
  };

  const decide = (id: string, approve: boolean, scope?: 'this_chat' | 'all_chats', removes = false) =>
    run(
      () =>
        fetch(`/api/memory/curated/${encodeURIComponent(id)}/decide`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(scope ? { approve, scope } : { approve }),
        }),
      !approve
        ? removes
          ? 'Rejected. The note stays in use.'
          : 'Rejected. It will not be used.'
        : removes
          ? 'Approved. The note is no longer used.'
          : 'Approved. It will be used from the next message.',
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

  const row = (n: Note) => {
    // A waiting change to a note in use, and whether it can still be approved.
    const change = isWaiting(n) && n.supersedes ? (n.target ?? null) : undefined;
    const stale = change !== undefined && !change?.unchanged;
    const approvable = n.state !== 'blocked' && !stale;
    // A new text for an all-chats note is used in all chats or not at all.
    const onlyAll = change?.tier === 'accepted' && !n.origin_local_only;
    return (
    <div key={n.id} style={{ borderTop: '1px solid var(--border)', padding: '10px 0' }}>
      <div style={{ display: 'flex', justifyContent: 'space-between', gap: 8, flexWrap: 'wrap' }}>
        <strong>{n.title || 'Note'}</strong>
        <span>{n.removes ? REMOVAL_LABEL[n.state] ?? STATE_LABEL[n.state] : STATE_LABEL[n.state]}</span>
      </div>
      {change ? (
        noteChange(change, n.removes ? null : n)
      ) : (
        <div style={{ whiteSpace: 'pre-wrap', margin: '4px 0' }}>{n.content}</div>
      )}
      {stale && <div style={{ color: 'var(--danger, #b42318)', marginTop: 4 }}>{CHANGED_SINCE}</div>}
      <div style={{ fontSize: 12, opacity: 0.8 }}>
        {source(n)} · {age(n.created_at, now)}
        {n.expires_at ? ` · ${expiry(n.expires_at, now)}` : ''}
        {n.rationale ? ` · Why: ${n.rationale}` : ''}
      </div>
      {n.origin_local_only && !n.removes && (
        <div style={{ marginTop: 4 }}>
          {PRIVACY_NOTE[n.origin_privacy] ??
            'Written under a stricter privacy setting: it stays in that chat and is only used when that setting (or a stricter one) applies.'}
        </div>
      )}
      {n.block_reason && <div style={{ color: 'var(--danger, #b42318)', marginTop: 4 }}>{n.block_reason}</div>}
      {n.conflicts_with.length > 0 && (
        <div style={{ color: 'var(--warning, #b54708)', marginTop: 4 }}>
          This may contradict an approved note:{' '}
          {n.conflicts_with.map((id) => `"${byId.get(id)?.content ?? id}"`).join(', ')}
        </div>
      )}
      {isWaiting(n) && (
        <div className="control-group" style={{ marginTop: 6 }}>
          {approvable && n.removes && (
            <button className="btn sm" disabled={busy} onClick={() => void decide(n.id, true, undefined, true)}>
              Approve removal
            </button>
          )}
          {approvable && !n.removes && !fromChat(n) && (
            <button className="btn sm" disabled={busy} onClick={() => void decide(n.id, true)}>
              Approve
            </button>
          )}
          {approvable && !n.removes && fromChat(n) && !onlyAll && (
            <button className="btn sm" disabled={busy} onClick={() => void decide(n.id, true, 'this_chat')}>
              Approve for that chat
            </button>
          )}
          {approvable && !n.removes && fromChat(n) && !n.origin_local_only && (
            <button className="btn sm" disabled={busy} onClick={() => void decide(n.id, true, 'all_chats')}>
              Approve for all chats
            </button>
          )}
          <button className="btn sm" disabled={busy} onClick={() => void decide(n.id, false, undefined, n.removes)}>
            Reject
          </button>
        </div>
      )}
    </div>
    );
  };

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
