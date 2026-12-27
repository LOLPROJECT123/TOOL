import { useCallback, useState } from 'react';
import { lists, readNote, useRead } from './readOrSay';
import { reviewOf, reviewSentence, stopSentence, type Review } from './openSpecReview';
import {
  ALL_PROVIDERS,
  BUDGET_BOUNDS,
  COUNCIL_LENSES,
  PRIVACY_CLASSES,
  PRIVACY_CLASS_LABEL,
  allowsEndpoint,
  buildCouncilStartPayload,
  councilStartStatusMessage,
  createDefaultCouncilDraft,
  type CouncilPrivacyClass,
  type CouncilStartDraft,
} from './openSpecCouncilStart';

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
  const listed = useRead<{ changes: ListItem[] }>('/api/openspec/changes', (b) => lists(b, 'changes'));
  // Null while not known: not read yet, or the read failed.
  const items = listed.problem ? null : (listed.data?.changes ?? null);
  const load = listed.again;
  const [selected, setSelected] = useState<Detail | null>(null);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);
  const [form, setForm] = useState({ change_id: '', title: '', proposal_md: '', tasks: '' });
  // The council reviews of one change. `list` is null when they could not be read.
  const [reviews, setReviews] = useState<{ id: string; list: Review[] | null } | null>(null);
  // The review the owner is about to go past.
  const [pastReview, setPastReview] = useState('');
  // Draft state for starting a council review from the change view (#39).
  const [councilDraft, setCouncilDraft] = useState<CouncilStartDraft>(createDefaultCouncilDraft);

  const loadReviews = useCallback(async (id: string) => {
    let list: Review[] | null = null;
    try {
      const res = await fetch(`/api/council/sessions?openspec_change_id=${encodeURIComponent(id)}`);
      if (res.ok) list = (await res.json()).reviews ?? null;
    } catch {
      /* said on the screen as not read */
    }
    setReviews({ id, list });
  }, []);

  const open = useCallback(
    async (id: string) => {
      setPastReview('');
      const res = await fetch(`/api/openspec/changes/${encodeURIComponent(id)}`);
      if (!res.ok) {
        setError(await errorText(res));
        return;
      }
      setSelected(await res.json());
      await loadReviews(id);
    },
    [loadReviews],
  );

  // Returns true when the request succeeded.
  const run = async (what: () => Promise<Response>, done: string, id?: string): Promise<boolean> => {
    setBusy(true);
    setError('');
    setNotice('');
    let ok = false;
    try {
      const res = await what();
      if (!res.ok) {
        setError(await errorText(res));
      } else {
        setNotice(done);
        ok = true;
      }
    } catch {
      setError('Could not confirm that it was done. Refresh to see the current state.');
    } finally {
      setBusy(false);
      try {
        await load();
        if (id && ok) await open(id);
        else if (id && selected?.change.change_id === id) await open(id);
      } catch {
        /* the message above, or Refresh, says what is known */
      }
    }
    return ok;
  };

  const stopReview = async (id: string, reviewId: string) => {
    setBusy(true);
    setError('');
    setNotice('');
    try {
      const res = await fetch(`/api/council/sessions/${encodeURIComponent(reviewId)}/stop`, { method: 'POST' });
      if (!res.ok) setError(await errorText(res));
      else setNotice(stopSentence((await res.json()).state));
    } catch {
      setError('Could not confirm that the review was stopped. Refresh to see where it is.');
    }
    setBusy(false);
    await loadReviews(id);
  };

  const updateReviewer = (index: number, patch: Partial<CouncilStartDraft['reviewers'][number]>) => {
    setCouncilDraft((prev) => ({
      ...prev,
      reviewers: prev.reviewers.map((r, i) => {
        if (i !== index) return r;
        const next = { ...r, ...patch };
        if (patch.provider !== undefined && !allowsEndpoint(patch.provider)) {
          next.endpoint = '';
        }
        return next;
      }),
    }));
  };

  const updateBudget = (key: keyof NonNullable<CouncilStartDraft['budget']>, value: string) => {
    setCouncilDraft((prev) => ({
      ...prev,
      budget: { ...(prev.budget ?? {}), [key]: value },
    }));
  };

  const startCouncilReview = async (id: string) => {
    if (busy) return;
    const built = buildCouncilStartPayload(id, councilDraft);
    if (!built.ok) {
      setError(built.error);
      setNotice('');
      return;
    }
    setBusy(true);
    setError('');
    setNotice('');
    try {
      const res = await fetch('/api/council/sessions', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(built.payload),
      });
      if (!res.ok) {
        setError(await errorText(res));
      } else {
        let data: { status?: string } | null = null;
        try {
          data = await res.json();
        } catch {
          data = null;
        }
        setNotice(councilStartStatusMessage(data));
      }
    } catch {
      setError('Could not confirm whether the council review started. Refresh to check.');
    } finally {
      setBusy(false);
      await loadReviews(id);
    }
  };

  const applyAnyway = (id: string, reviewId: string) =>
    run(
      () =>
        fetch(`/api/openspec/changes/${encodeURIComponent(id)}/apply`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ apply_despite_review: reviewId }),
        }),
      'Marked as applied, past the council review. No tasks were run.',
      id,
    );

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
    ).then((ok) => {
      // Keep what was typed if create failed, so it can be fixed.
      if (ok) setForm({ change_id: '', title: '', proposal_md: '', tasks: '' });
    });
  };

  // Approve or deny the text shown on screen. The gateway refuses to
  // approve unless `shownSha` is the hash of the files now and of the text
  // the request was made for. No approval code is involved.
  const decide = (id: string, decision: 'approved' | 'denied', shownSha: string) =>
    run(
      () =>
        fetch(`/api/openspec/changes/${encodeURIComponent(id)}/decide`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ decision, content_sha256: shownSha }),
        }),
      decision === 'approved' ? 'Approved.' : 'Denied.',
      id,
    );

  const post = (id: string, action: 'apply' | 'archive' | 'renew', done: string) =>
    run(() => fetch(`/api/openspec/changes/${encodeURIComponent(id)}/${action}`, { method: 'POST' }), done, id);

  const s = selected;
  const read = s && reviews?.id === s.change.change_id ? reviews : null;
  const review = s && read?.list ? reviewOf(read.list, s.current_content_sha256) : null;
  const blocking = review?.blocking ?? null;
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
        change is done. It does not run any tasks. You can approve only the text shown here, and only while it is still
        the text the request was made for. If anyone edits the files after the request, approving and marking as applied
        are blocked until a new request is made for the new text and you approve that.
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

      {readNote([['the list of changes', listed]])}

      {!items?.length ? (
        items && <p>No changes yet.</p>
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
          {!s.unchanged_since_request && (
            <div className="badge warn" role="alert" style={{ display: 'block', marginBottom: 8 }}>
              {s.change.state === 'proposed'
                ? 'The files changed after approval was requested, so the text below is not what the request is for. It cannot be approved or marked as applied. Choose "Ask for approval of this text" to replace the old request with one for the text shown here.'
                : `The files changed after this change was ${s.change.state === 'archived' ? 'archived' : 'marked as applied'}. The text below is not the text that was approved.`}
            </div>
          )}
          <h4>proposal.md</h4>
          <pre className="mono" style={{ whiteSpace: 'pre-wrap', maxHeight: 320, overflow: 'auto' }}>{s.proposal_md}</pre>
          <h4>tasks.md</h4>
          <pre className="mono" style={{ whiteSpace: 'pre-wrap', maxHeight: 240, overflow: 'auto' }}>{s.tasks_md}</pre>
          {read && read.list === null && (
            <div className="badge warn" role="alert" style={{ display: 'block', marginBottom: 8 }}>
              Could not read the council reviews of this change, so their result is unknown.{' '}
              <button className="btn sm" onClick={() => void loadReviews(s.change.change_id)}>
                Try again
              </button>
            </div>
          )}
          {review?.shown && (
            <div style={{ marginBottom: 8 }}>
              <h4>Council review</h4>
              <p style={{ margin: '4px 0' }}>{reviewSentence(review.shown, review.forEarlierText)}</p>
              {review.refusedBefore && (
                <p style={{ margin: '4px 0' }}>An earlier review of this same text did not approve it.</p>
              )}
              {['not_approved', 'stopped'].includes(review.shown.status) && (
                <ul>
                  {(review.shown.blocking_reasons ?? []).map((reason, i) => (
                    <li key={i}>{reason}</li>
                  ))}
                </ul>
              )}
              {(review.shown.notes ?? []).map((note, i) => (
                <p key={i} style={{ margin: '2px 0', opacity: 0.8 }}>
                  {note}
                </p>
              ))}
              {review.shown.status === 'running' && (
                <div className="control-group">
                  <button className="btn" disabled={busy} onClick={() => void stopReview(s.change.change_id, review.shown!.review_id)}>
                    Stop the review
                  </button>
                  <button className="btn" disabled={busy} onClick={() => void loadReviews(s.change.change_id)}>
                    Check the review again
                  </button>
                </div>
              )}
            </div>
          )}
          {s.change.state === 'proposed' && (
            <details style={{ marginBottom: 12 }}>
              <summary>Start council review</summary>
              <div style={{ display: 'flex', flexDirection: 'column', gap: 8, marginTop: 8 }}>
                <p style={{ margin: 0, opacity: 0.85 }}>
                  Choose three reviewers (one per blind lens). The result is advice.
                </p>
                {COUNCIL_LENSES.map((lens, idx) => {
                  const r = councilDraft.reviewers[idx];
                  const showEndpoint = allowsEndpoint(r.provider);
                  return (
                    <div
                      key={lens.id}
                      style={{ display: 'flex', flexDirection: 'column', gap: 4, padding: '6px 8px', border: '1px solid var(--border, #333)' }}
                    >
                      <div style={{ fontWeight: 600 }}>
                        {lens.label}{' '}
                        <span style={{ fontWeight: 400, opacity: 0.8 }}>— {lens.description}</span>
                      </div>
                      <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
                        <select
                          aria-label={`${lens.label} provider`}
                          className="text-input"
                          value={r.provider}
                          disabled={busy}
                          onChange={(e) => updateReviewer(idx, { provider: e.target.value })}
                        >
                          {ALL_PROVIDERS.map((p) => (
                            <option key={p} value={p}>
                              {p}
                            </option>
                          ))}
                        </select>
                        <input
                          aria-label={`${lens.label} model`}
                          className="text-input mono"
                          placeholder="Model ID (e.g. qwen3:8b)"
                          value={r.model_id}
                          disabled={busy}
                          onChange={(e) => updateReviewer(idx, { model_id: e.target.value })}
                        />
                        {showEndpoint && (
                          <input
                            aria-label={`${lens.label} endpoint`}
                            className="text-input mono"
                            placeholder={
                              r.provider === 'openai_compat'
                                ? 'Endpoint URL (required)'
                                : 'Endpoint URL (optional)'
                            }
                            value={r.endpoint ?? ''}
                            disabled={busy}
                            onChange={(e) => updateReviewer(idx, { endpoint: e.target.value })}
                          />
                        )}
                      </div>
                    </div>
                  );
                })}
                <div style={{ display: 'flex', gap: 12, flexWrap: 'wrap', alignItems: 'center' }}>
                  <label style={{ display: 'flex', gap: 6, alignItems: 'center' }}>
                    Privacy
                    <select
                      aria-label="Council privacy class"
                      className="text-input"
                      value={councilDraft.privacy_class ?? 'local_only'}
                      disabled={busy}
                      onChange={(e) => setCouncilDraft((prev) => ({ ...prev, privacy_class: e.target.value }))}
                    >
                      {PRIVACY_CLASSES.map((pc) => (
                        <option key={pc} value={pc}>
                          {PRIVACY_CLASS_LABEL[pc as CouncilPrivacyClass]}
                        </option>
                      ))}
                    </select>
                  </label>
                  <label style={{ display: 'flex', gap: 6, alignItems: 'center' }}>
                    <input
                      type="checkbox"
                      checked={councilDraft.allow_paid === true}
                      disabled={busy}
                      onChange={(e) => setCouncilDraft((prev) => ({ ...prev, allow_paid: e.target.checked }))}
                    />
                    Allow paid / third-party reviewers
                  </label>
                </div>
                {(councilDraft.privacy_class ?? 'local_only') !== 'local_only' && (
                  <div className="badge warn" role="alert" style={{ display: 'block' }}>
                    This review may send the proposal and tasks off this computer. The gateway still enforces
                    the stricter of this chat&apos;s privacy level and any active Local Only or Airplane Mode lock.
                  </div>
                )}
                {councilDraft.allow_paid === true && (
                  <div className="badge warn" role="alert" style={{ display: 'block' }}>
                    Paid or third-party reviewers may incur charges up to the review cost cap. Paid models must
                    also be enabled in model settings.
                  </div>
                )}
                <details>
                  <summary>Optional budget limits</summary>
                  <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', marginTop: 6 }}>
                    <label style={{ display: 'flex', flexDirection: 'column', gap: 2 }}>
                      Max output tokens / reviewer ({BUDGET_BOUNDS.max_tokens_per_reviewer.min}–{BUDGET_BOUNDS.max_tokens_per_reviewer.max})
                      <input
                        className="text-input mono"
                        placeholder={String(BUDGET_BOUNDS.max_tokens_per_reviewer.default)}
                        value={councilDraft.budget?.max_tokens_per_reviewer ?? ''}
                        disabled={busy}
                        onChange={(e) => updateBudget('max_tokens_per_reviewer', e.target.value)}
                      />
                    </label>
                    <label style={{ display: 'flex', flexDirection: 'column', gap: 2 }}>
                      Max input tokens / reviewer ({BUDGET_BOUNDS.max_input_tokens_per_reviewer.min}–{BUDGET_BOUNDS.max_input_tokens_per_reviewer.max})
                      <input
                        className="text-input mono"
                        placeholder={String(BUDGET_BOUNDS.max_input_tokens_per_reviewer.default)}
                        value={councilDraft.budget?.max_input_tokens_per_reviewer ?? ''}
                        disabled={busy}
                        onChange={(e) => updateBudget('max_input_tokens_per_reviewer', e.target.value)}
                      />
                    </label>
                    <label style={{ display: 'flex', flexDirection: 'column', gap: 2 }}>
                      Max total cost USD (up to {BUDGET_BOUNDS.max_total_cost_usd.max.toFixed(2)})
                      <input
                        className="text-input mono"
                        placeholder={BUDGET_BOUNDS.max_total_cost_usd.default.toFixed(2)}
                        value={councilDraft.budget?.max_total_cost_usd ?? ''}
                        disabled={busy}
                        onChange={(e) => updateBudget('max_total_cost_usd', e.target.value)}
                      />
                    </label>
                    <label style={{ display: 'flex', flexDirection: 'column', gap: 2 }}>
                      Expiry seconds ({BUDGET_BOUNDS.ttl_secs.min}–{BUDGET_BOUNDS.ttl_secs.max})
                      <input
                        className="text-input mono"
                        placeholder={String(BUDGET_BOUNDS.ttl_secs.default)}
                        value={councilDraft.budget?.ttl_secs ?? ''}
                        disabled={busy}
                        onChange={(e) => updateBudget('ttl_secs', e.target.value)}
                      />
                    </label>
                  </div>
                </details>
                <div>
                  <button
                    className="btn primary"
                    disabled={busy}
                    onClick={() => void startCouncilReview(s.change.change_id)}
                  >
                    {busy ? 'Starting review…' : 'Start review'}
                  </button>
                </div>
              </div>
            </details>
          )}
          <div className="control-group">
            {s.change.state === 'proposed' && s.approval_status === 'waiting' && (
              <>
                {s.unchanged_since_request && (
                  <button
                    className="btn primary"
                    disabled={busy}
                    onClick={() => void decide(s.change.change_id, 'approved', s.current_content_sha256)}
                  >
                    Approve this text
                  </button>
                )}
                <button
                  className="btn"
                  disabled={busy}
                  onClick={() => void decide(s.change.change_id, 'denied', s.current_content_sha256)}
                >
                  Deny
                </button>
              </>
            )}
            {s.change.state === 'proposed' && s.approval_status === 'approved' && s.unchanged_since_request && !blocking && (
              <button
                className="btn primary"
                disabled={busy}
                onClick={() => void post(s.change.change_id, 'apply', 'Marked as applied. No tasks were run.')}
              >
                Mark as applied (runs nothing)
              </button>
            )}
            {s.change.state === 'proposed' && s.approval_status === 'approved' && s.unchanged_since_request && blocking && (
              pastReview !== blocking.review_id ? (
                <button className="btn" disabled={busy} onClick={() => setPastReview(blocking.review_id)}>
                  Apply anyway…
                </button>
              ) : (
                <div role="group" aria-label="Apply although the council review did not approve">
                  <p style={{ margin: '4px 0' }}>
                    {reviewSentence(blocking, false)} If you apply anyway, the change is marked as applied and the audit log
                    records that you went past this review. No tasks are run.
                    {blocking.status === 'running' && ' The review goes on and may still cost money.'}
                  </p>
                  <button className="btn" disabled={busy} onClick={() => void applyAnyway(s.change.change_id, blocking.review_id)}>
                    Apply anyway
                  </button>{' '}
                  <button className="btn" disabled={busy} onClick={() => setPastReview('')}>
                    Cancel
                  </button>
                </div>
              )
            )}
            {s.change.state === 'proposed' &&
              (['denied', 'expired', 'none'].includes(s.approval_status) ||
                (['waiting', 'approved'].includes(s.approval_status) && !s.unchanged_since_request)) && (
                <button
                  className="btn"
                  disabled={busy}
                  onClick={() => void post(s.change.change_id, 'renew', 'New approval requested for the text shown here.')}
                >
                  {s.unchanged_since_request ? 'Ask for approval again' : 'Ask for approval of this text'}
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
