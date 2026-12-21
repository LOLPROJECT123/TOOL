import { useCallback, useEffect, useState } from 'react';

// OpenSpec change folders (#40). Owner-only screen.
// The approval code is looked up from the owner's approvals list and sent
// straight to the existing decide route; it is never shown on screen.
// "Mark as applied" only records the state. It does not run the tasks.

interface ChangeRow {
  change_id: string;
  session_id: string;
  title: string;
  state: 'proposed' | 'applied' | 'archived';
  content_sha256: string;
  approval_id: string | null;
  approved_by: string | null;
  created_at: string;
}

interface ListItem {
  change: ChangeRow;
  approval_status: string;
}

interface Detail extends ListItem {
  proposal_md: string;
  tasks_md: string;
  current_content_sha256: string;
  unchanged_since_request: boolean;
}

const APPROVAL_LABEL: Record<string, string> = {
  none: 'No approval requested',
  waiting: 'Waiting for your approval',
  approved: 'Approved — ready to mark as applied',
  denied: 'Denied',
  expired: 'Approval expired',
  used: 'Approval used',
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

export function OpenSpecPanel({ activeSessionId }: { activeSessionId: string | null }) {
  const [items, setItems] = useState<ListItem[]>([]);
  const [selected, setSelected] = useState<Detail | null>(null);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);
  const [form, setForm] = useState({ change_id: '', title: '', proposal_md: '', tasks: '' });

  const load = useCallback(async () => {
    const res = await fetch('/api/openspec/changes');
    if (!res.ok) {
      setError(`Could not load changes: ${await errorText(res)}`);
      return;
    }
    const d = await res.json();
    setItems(d.changes ?? []);
  }, []);

  const open = useCallback(async (id: string) => {
    const res = await fetch(`/api/openspec/changes/${encodeURIComponent(id)}`);
    if (!res.ok) {
      setError(await errorText(res));
      return;
    }
    setSelected(await res.json());
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const run = async (what: () => Promise<Response>, done: string, id?: string) => {
    setBusy(true);
    setError('');
    setNotice('');
    try {
      const res = await what();
      if (!res.ok) {
        setError(await errorText(res));
      } else {
        setNotice(done);
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
      await load();
      if (id) await open(id);
    }
  };

  const create = () => {
    if (!activeSessionId) {
      setError('Open or start a chat first. Each change belongs to one chat.');
      return;
    }
    const tasks = form.tasks
      .split('\n')
      .map((t) => t.trim())
      .filter(Boolean);
    const id = form.change_id.trim();
    void run(
      () =>
        fetch('/api/openspec/changes', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ session_id: activeSessionId, change_id: id, title: form.title, proposal_md: form.proposal_md, tasks }),
        }),
      'Change created. Read it below, then approve or deny it.',
      id,
    ).then(() => setForm({ change_id: '', title: '', proposal_md: '', tasks: '' }));
  };

  // Decide through the existing owner approvals route. The code is read
  // from the owner's approvals list and never displayed.
  const decide = (approvalId: string, decision: 'approved' | 'denied', id: string) =>
    run(
      async () => {
        const list = await fetch('/api/approvals');
        if (!list.ok) return list;
        const rows: { id: string; code: string; status: string }[] = await list.json();
        const row = rows.find((r) => r.id === approvalId && r.status === 'pending');
        if (!row) {
          return new Response(JSON.stringify({ error: 'This approval request is no longer waiting. Refresh and try again.' }), {
            status: 409,
          });
        }
        return fetch(`/api/approvals/${encodeURIComponent(row.code)}/decide`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ decision }),
        });
      },
      decision === 'approved' ? 'Approved.' : 'Denied.',
      id,
    );

  const post = (id: string, action: 'apply' | 'archive' | 'renew', done: string) =>
    run(() => fetch(`/api/openspec/changes/${encodeURIComponent(id)}/${action}`, { method: 'POST' }), done, id);

  const s = selected;
  return (
    <div className="card">
      <div className="card-header">
        <h3 className="card-title">Change proposals (OpenSpec)</h3>
        <button className="btn sm" onClick={() => void load()} disabled={busy}>
          Refresh
        </button>
      </div>
      <p style={{ marginTop: 0 }}>
        A change is a written proposal and a task list, saved as files in <span className="mono">openspec/changes/</span>{' '}
        in your workspace. You read it, then approve or deny it. <strong>Mark as applied</strong> only records that the
        change is done. It does not run any tasks. If anyone edits the files after you were asked, marking as applied is
        blocked until you approve the new text.
      </p>
      {error && <div className="badge warn" role="alert" style={{ display: 'block', marginBottom: 8 }}>{error}</div>}
      {notice && <div className="badge" style={{ display: 'block', marginBottom: 8 }}>{notice}</div>}

      <details style={{ marginBottom: 12 }}>
        <summary>New change</summary>
        <div style={{ display: 'flex', flexDirection: 'column', gap: 6, marginTop: 8 }}>
          <input
            className="text-input mono"
            placeholder="Short name: lowercase letters, digits and dashes (e.g. add-retry)"
            value={form.change_id}
            onChange={(e) => setForm({ ...form, change_id: e.target.value.toLowerCase() })}
          />
          <input
            className="text-input"
            placeholder="Title (one line)"
            value={form.title}
            onChange={(e) => setForm({ ...form, title: e.target.value })}
          />
          <textarea
            className="text-input"
            rows={6}
            placeholder="Proposal: why and what (Markdown)"
            value={form.proposal_md}
            onChange={(e) => setForm({ ...form, proposal_md: e.target.value })}
          />
          <textarea
            className="text-input"
            rows={4}
            placeholder="Tasks: one per line"
            value={form.tasks}
            onChange={(e) => setForm({ ...form, tasks: e.target.value })}
          />
          <button className="btn primary" onClick={create} disabled={busy || !form.change_id || !form.title || !form.proposal_md}>
            Create change
          </button>
        </div>
      </details>

      {items.length === 0 ? (
        <p>No changes yet.</p>
      ) : (
        <table style={{ width: '100%', borderCollapse: 'collapse', marginBottom: 12 }}>
          <thead>
            <tr>
              <th align="left">Name</th>
              <th align="left">Title</th>
              <th align="left">State</th>
              <th align="left">Approval</th>
            </tr>
          </thead>
          <tbody>
            {items.map((it) => (
              <tr key={it.change.change_id}>
                <td>
                  <button className="btn sm" onClick={() => void open(it.change.change_id)}>
                    {it.change.change_id}
                  </button>
                </td>
                <td>{it.change.title}</td>
                <td>{it.change.state}</td>
                <td>{APPROVAL_LABEL[it.approval_status] ?? it.approval_status}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}

      {s && (
        <div className="card" style={{ marginTop: 8 }}>
          <div className="card-header">
            <h3 className="card-title">
              {s.change.change_id}: {s.change.title}
            </h3>
            <button className="btn sm" onClick={() => setSelected(null)}>
              Close
            </button>
          </div>
          <p style={{ marginTop: 0 }}>
            State: <strong>{s.change.state}</strong> · Approval: {APPROVAL_LABEL[s.approval_status] ?? s.approval_status}
            {s.change.approved_by ? ` · Approved by ${s.change.approved_by}` : ''}
          </p>
          {!s.unchanged_since_request && s.change.state === 'proposed' && (
            <div className="badge warn" style={{ display: 'block', marginBottom: 8 }}>
              The files changed after approval was requested. Deny this request, then ask for a new one so you approve
              the text shown here.
            </div>
          )}
          <h4>proposal.md</h4>
          <pre className="mono" style={{ whiteSpace: 'pre-wrap', maxHeight: 320, overflow: 'auto' }}>{s.proposal_md}</pre>
          <h4>tasks.md</h4>
          <pre className="mono" style={{ whiteSpace: 'pre-wrap', maxHeight: 240, overflow: 'auto' }}>{s.tasks_md}</pre>
          <div className="control-group">
            {s.change.state === 'proposed' && s.approval_status === 'waiting' && s.change.approval_id && (
              <>
                <button
                  className="btn primary"
                  disabled={busy}
                  onClick={() => void decide(s.change.approval_id!, 'approved', s.change.change_id)}
                >
                  Approve
                </button>
                <button
                  className="btn"
                  disabled={busy}
                  onClick={() => void decide(s.change.approval_id!, 'denied', s.change.change_id)}
                >
                  Deny
                </button>
              </>
            )}
            {s.change.state === 'proposed' && s.approval_status === 'approved' && (
              <button
                className="btn primary"
                disabled={busy}
                onClick={() => void post(s.change.change_id, 'apply', 'Marked as applied. No tasks were run.')}
              >
                Mark as applied (runs nothing)
              </button>
            )}
            {s.change.state === 'proposed' && ['denied', 'expired', 'none'].includes(s.approval_status) && (
              <button
                className="btn"
                disabled={busy}
                onClick={() => void post(s.change.change_id, 'renew', 'New approval requested for the text shown here.')}
              >
                Ask for approval again
              </button>
            )}
            {s.change.state === 'applied' && (
              <button
                className="btn"
                disabled={busy}
                onClick={() => void post(s.change.change_id, 'archive', 'Moved to openspec/archive/.')}
              >
                Archive
              </button>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
