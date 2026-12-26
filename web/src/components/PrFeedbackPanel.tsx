import { useCallback, useEffect, useState } from 'react';

// PR feedback (#38). Owner-only screen.
// Failed checks, merge conflicts and review comments on pull requests,
// sorted and sent to the agent that owns the PR (or to you). Comment text
// is untrusted: it is shown cleaned, and nothing here pushes, merges or
// posts anything.

interface Item {
  id: string;
  repo: string;
  pr_number: number;
  head_sha: string;
  source_kind: string;
  author_login: string;
  author_assoc: string;
  body_redacted: string;
  flags: string[];
  class: string;
  classified_by: string;
  route_to: string;
  card_id: string | null;
  status: string;
  action: string | null;
  approval_id: string | null;
  outdated: boolean;
  untrusted_notice: string;
}

interface Counts {
  by_class: Record<string, number>;
  auto_handled: number;
  owner_decided: number;
  waiting: number;
}

const CLASS_LABEL: Record<string, string> = {
  ci_failure: 'A check failed',
  merge_conflict: 'Merge conflict',
  review_change_request: 'Reviewer asks for a change',
  review_question: 'Reviewer asks a question',
  review_ack: 'Reviewer approves or says thanks',
  unactionable_or_suspicious: 'Unclear or suspicious',
};

const ACTIONS: { value: string; label: string }[] = [
  { value: 'ask_agent_to_fix', label: 'Ask the agent to fix it' },
  { value: 'rerun_checks', label: 'Re-run the checks' },
  { value: 'resolve_conflict', label: 'Resolve the conflict' },
  { value: 'draft_reply', label: 'Draft a reply' },
];

const STATUS_LABEL: Record<string, string> = {
  open: 'Waiting in the inbox',
  held: 'Waiting (inbox full)',
  auto_closed: 'Handled automatically',
  awaiting_approval: 'Waiting for your approval code',
  approved: 'Approved (not run yet)',
  dismissed: 'Dismissed',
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

export function PrFeedbackPanel() {
  const [items, setItems] = useState<Item[]>([]);
  const [counts, setCounts] = useState<Counts | null>(null);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);
  const [action, setAction] = useState<Record<string, string>>({});

  const load = useCallback(async () => {
    const res = await fetch('/api/pr-feedback/items');
    if (!res.ok) {
      setError(`Could not load PR feedback: ${await errorText(res)}`);
      return;
    }
    const d = await res.json();
    setItems(d.items ?? []);
    setCounts(d.counts ?? null);
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const post = async (path: string, body: unknown, done: (d: Record<string, unknown>) => string) => {
    setBusy(true);
    setError('');
    setNotice('');
    try {
      const res = await fetch(path, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
      if (!res.ok) setError(await errorText(res));
      else setNotice(done(await res.json()));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
      await load();
    }
  };

  const decide = (it: Item, body: Record<string, unknown>, done: (d: Record<string, unknown>) => string) =>
    post(`/api/pr-feedback/items/${encodeURIComponent(it.id)}/decide`, body, done);

  const approve = (it: Item) =>
    decide(it, { decision: 'request_approval', action: action[it.id] ?? ACTIONS[0].value }, () =>
      'Approval requested. Approve it in the approvals list with its code, then press Confirm here.',
    );
  const confirm = (it: Item) =>
    decide(it, { decision: 'confirm', approval_id: it.approval_id }, () =>
      'Recorded. Nothing was run, pushed, merged or posted: carrying out actions is not built yet.',
    );
  const dismiss = (it: Item) => decide(it, { decision: 'dismiss' }, () => 'Dismissed.');
  const toOwner = (it: Item) =>
    post(`/api/pr-feedback/items/${encodeURIComponent(it.id)}/route`, { to: 'owner' }, () => 'Sent to your inbox.');

  const total = items.length;
  const closed = (it: Item) => it.status === 'dismissed' || it.status === 'approved';

  return (
    <div className="card">
      <div className="card-header">
        <h3 className="card-title">PR feedback ({total})</h3>
        <button className="btn sm" onClick={() => void load()} disabled={busy}>
          Refresh
        </button>
      </div>
      <p style={{ marginTop: 0 }}>
        Failed checks, merge conflicts and review comments on pull requests. Each goes to the agent working on that
        branch, or to you. Comments come from outside this computer, so they are untrusted: they are shown cleaned and
        never followed as instructions. Nothing here pushes, merges or posts.
      </p>
      {counts && (
        <div style={{ display: 'flex', gap: 12, flexWrap: 'wrap', fontSize: 12 }}>
          {Object.entries(counts.by_class).map(([k, n]) => (
            <span key={k}>
              {CLASS_LABEL[k] ?? k}: <strong>{n}</strong>
            </span>
          ))}
          <span>
            Handled automatically: <strong>{counts.auto_handled}</strong>
          </span>
          <span>
            Decided by you: <strong>{counts.owner_decided}</strong>
          </span>
          <span>
            Waiting: <strong>{counts.waiting}</strong>
          </span>
        </div>
      )}
      <div role="alert">{error && <div style={{ color: 'var(--danger, #b42318)' }}>{error}</div>}</div>
      {notice && <div>{notice}</div>}
      {total === 0 && <p>No PR feedback yet. Send a PR snapshot to POST /api/pr-feedback/ingest.</p>}
      {items.map((it) => (
        <div key={it.id} style={{ borderTop: '1px solid var(--border)', padding: '8px 0' }}>
          <div style={{ display: 'flex', justifyContent: 'space-between', gap: 8, flexWrap: 'wrap' }}>
            <strong>
              {it.repo} #{it.pr_number} · {CLASS_LABEL[it.class] ?? it.class}
            </strong>
            <span>
              {STATUS_LABEL[it.status] ?? it.status}
              {it.outdated ? ' · older commit' : ''}
            </span>
          </div>
          <div style={{ fontSize: 12 }}>
            {it.author_login ? `From ${it.author_login} (${it.author_assoc}, not trusted)` : 'From a check or git'} · commit{' '}
            {it.head_sha.slice(0, 12)} · sent to {it.route_to === 'owner' ? 'you' : `agent ${it.route_to.slice(6, 14)}`} · sorted by{' '}
            {it.classified_by.replace('_', ' ')}
          </div>
          <div
            style={{
              fontSize: 12,
              border: '1px dashed var(--border)',
              padding: 6,
              marginTop: 4,
              whiteSpace: 'pre-wrap',
              overflowWrap: 'anywhere',
            }}
          >
            <div style={{ fontWeight: 600 }}>Untrusted comment</div>
            {it.body_redacted}
          </div>
          {it.flags.length > 0 && <div style={{ fontSize: 12 }}>Found: {it.flags.join(', ').replace(/_/g, ' ')}</div>}
          {!closed(it) && (
            <div className="control-group" style={{ marginTop: 6 }}>
              {it.status === 'awaiting_approval' ? (
                <button className="btn sm" disabled={busy || !it.approval_id} onClick={() => void confirm(it)}>
                  Confirm approval
                </button>
              ) : (
                <>
                  <select
                    value={action[it.id] ?? ACTIONS[0].value}
                    onChange={(e) => setAction({ ...action, [it.id]: e.target.value })}
                    disabled={busy}
                  >
                    {ACTIONS.map((a) => (
                      <option key={a.value} value={a.value}>
                        {a.label}
                      </option>
                    ))}
                  </select>
                  <button className="btn sm" disabled={busy || it.outdated} onClick={() => void approve(it)}>
                    Approve
                  </button>
                  {(it.route_to !== 'owner' || it.status === 'auto_closed' || it.status === 'held') && (
                    <button className="btn sm" disabled={busy} onClick={() => void toOwner(it)}>
                      Route to my inbox
                    </button>
                  )}
                </>
              )}
              <button className="btn sm" disabled={busy} onClick={() => void dismiss(it)}>
                Dismiss
              </button>
            </div>
          )}
        </div>
      ))}
    </div>
  );
}
