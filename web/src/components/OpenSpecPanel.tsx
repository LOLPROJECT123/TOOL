import { useCallback, useEffect, useRef, useState } from 'react';
import { lists, readNote, useRead } from './readOrSay';
import { reviewOf, reviewSentence, stopSentence, totalCost, voteFacts, type Review } from './openSpecReview';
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

// How long after a start the reviews are read, until the running one is seen.
const LOOK_AFTER_MS = [300, 1000, 3000, 8000];

export function OpenSpecPanel({ activeSessionId }: { activeSessionId: string | null }) {
  const listed = useRead<{ changes: ListItem[] }>('/api/openspec/changes', (b) => lists(b, 'changes'));
  // Null while not known: not read yet, or the read failed.
  const items = listed.problem ? null : (listed.data?.changes ?? null);
  const load = listed.again;
  const [selected, setSelected] = useState<Detail | null>(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [form, setForm] = useState({ change_id: '', title: '', proposal_md: '', tasks: '' });
  // The council reviews of each change. `null`: they could not be read.
  const [reviews, setReviews] = useState(new Map<string, Review[] | null>());
  // Changes whose start request has not answered, and how the last one ended.
  const [starting, setStarting] = useState<string[]>([]);
  const [told, setTold] = useState(new Map<string, { text: string; bad: boolean }>());
  // The change the owner asked for last: a late answer changes no other.
  const wanted = useRef('');
  // The change on screen, and how often the owner has opened or closed one.
  const shown = useRef('');
  const moves = useRef(0);
  // The change that paid reviewers were allowed for, on screen at the time.
  const [paidFor, setPaidFor] = useState('');
  const startingNow = useRef(new Set<string>());
  const reads = useRef(new Map<string, number>());
  const looking = useRef(new Set<number>());
  // The review the owner is about to go past.
  const [pastReview, setPastReview] = useState('');
  // Draft state for starting a council review from the change view (#39).
  const [councilDraft, setCouncilDraft] = useState<CouncilStartDraft>(createDefaultCouncilDraft);

  const loadReviews = useCallback(async (id: string) => {
    const mine = (reads.current.get(id) ?? 0) + 1;
    reads.current.set(id, mine);
    let list: Review[] | null = null;
    try {
      const res = await fetch(`/api/council/sessions?openspec_change_id=${encodeURIComponent(id)}`);
      if (res.ok) list = (await res.json()).reviews ?? null;
    } catch {
      /* said on the screen as not read */
    }
    // A later read has been asked for: this answer is old.
    if (reads.current.get(id) === mine) setReviews((all) => new Map(all).set(id, list));
    return list;
  }, []);

  useEffect(() => () => looking.current.forEach((t) => window.clearTimeout(t)), []);

  const readDetail = async (id: string): Promise<Detail> => {
    const res = await fetch(`/api/openspec/changes/${encodeURIComponent(id)}`);
    if (!res.ok) throw new Error(await errorText(res));
    return res.json();
  };

  const show = (detail: Detail) => {
    shown.current = detail.change.change_id;
    setSelected(detail);
  };

  const open = useCallback(
    async (id: string) => {
      // Paid reviewers are allowed for one change at a time.
      if (wanted.current !== id) setPaidFor('');
      wanted.current = id;
      setPastReview('');
      let detail: Detail;
      try {
        detail = await readDetail(id);
      } catch (e) {
        if (wanted.current !== id) return;
        wanted.current = shown.current;
        setError(e instanceof Error && e.message ? e.message : 'Could not read the change.');
        return;
      }
      if (wanted.current !== id) return;
      show(detail);
      await loadReviews(id);
    },
    [loadReviews],
  );

  const choose = (id: string) => {
    moves.current += 1;
    void open(id);
  };

  const close = () => {
    moves.current += 1;
    wanted.current = '';
    shown.current = '';
    setPaidFor('');
    setSelected(null);
    setPastReview('');
  };

  const refresh = () => {
    setError('');
    void load();
    if (wanted.current) void open(wanted.current);
  };
  const tell = (id: string, text: string, bad = false) =>
    setTold((all) => {
      const next = new Map(all);
      next.delete(id);
      if (text) next.set(id, { text, bad });
      return next;
    });

  // Returns true when the request succeeded. What it says is said under the
  // change it was for.
  // `opens`: the request makes the change that is then shown.
  const run = async (what: () => Promise<Response>, done: string, id: string, opens = false): Promise<boolean> => {
    const at = moves.current;
    setBusy(true);
    setError('');
    tell(id, '');
    let ok = false;
    try {
      const res = await what();
      if (!res.ok) {
        tell(id, await errorText(res), true);
      } else {
        ok = true;
        const moved = opens && moves.current !== at;
        tell(id, moved ? 'Change created. It is in the list below.' : done);
      }
    } catch {
      tell(id, 'Could not confirm that it was done. Refresh to see the current state.', true);
    } finally {
      setBusy(false);
      try {
        await load();
        if ((ok && opens && moves.current === at) || wanted.current === id) {
          await open(id);
        } else if (shown.current === id) {
          // Another change is being read: that read is left to finish.
          const detail = await readDetail(id);
          if (shown.current === id) show(detail);
        }
      } catch {
        /* the message above, or Refresh, says what is known */
      }
    }
    return ok;
  };

  const stopReview = async (id: string, reviewId: string) => {
    setBusy(true);
    setError('');
    tell(id, '');
    try {
      const res = await fetch(`/api/council/sessions/${encodeURIComponent(reviewId)}/stop`, { method: 'POST' });
      if (!res.ok) tell(id, await errorText(res), true);
      else tell(id, stopSentence((await res.json()).state));
    } catch {
      tell(id, 'Could not confirm that the review was stopped. Refresh to see where it is.', true);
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

  // The start request answers only when the review ends, so it holds nothing
  // else up, and the reviews are read while it runs.
  const startCouncilReview = async (id: string) => {
    if (startingNow.current.has(id)) return;
    const built = buildCouncilStartPayload(id, { ...councilDraft, allow_paid: paidFor === id });
    if (!built.ok) {
      tell(id, built.error, true);
      return;
    }
    startingNow.current.add(id);
    setStarting([...startingNow.current]);
    tell(id, '');
    setPaidFor('');
    let answered = false;
    let timer = 0;
    const look = (n: number) => {
      timer = window.setTimeout(async () => {
        looking.current.delete(timer);
        if (answered) return;
        const list = await loadReviews(id);
        if (!answered && !list?.some((r) => r.status === 'running') && n + 1 < LOOK_AFTER_MS.length) look(n + 1);
      }, LOOK_AFTER_MS[n]);
      looking.current.add(timer);
    };
    try {
      const request = fetch('/api/council/sessions', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(built.payload),
      });
      look(0);
      const res = await request;
      if (!res.ok) {
        tell(id, await errorText(res), true);
      } else {
        let data: { status?: string } | null = null;
        try {
          data = await res.json();
        } catch {
          data = null;
        }
        tell(id, councilStartStatusMessage(data));
      }
    } catch {
      tell(id, 'Could not confirm whether the council review started. Refresh to check.', true);
    } finally {
      answered = true;
      window.clearTimeout(timer);
      looking.current.delete(timer);
      startingNow.current.delete(id);
      setStarting([...startingNow.current]);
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
      true,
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
  const list = s ? reviews.get(s.change.change_id) : undefined;
  const review = s && list ? reviewOf(list, s.current_content_sha256) : null;
  const blocking = review?.blocking ?? null;
  const startingThis = s ? starting.includes(s.change.change_id) : false;
  const paid = s !== null && paidFor === s.change.change_id;
  return (
    <div className="card">
      <div className="card-header">
        <h3 className="card-title">Change proposals (OpenSpec)</h3>
        <button className="btn sm" onClick={refresh} disabled={busy}>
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
      {[...told].map(([id, said]) => (
        <div key={id} className={said.bad ? 'badge warn' : 'badge'} role={said.bad ? 'alert' : 'status'} style={{ display: 'block', marginBottom: 8 }}>
          {id}: {said.text}
        </div>
      ))}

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
                  <button className="btn sm" onClick={() => choose(it.change.change_id)}>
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
            <button className="btn sm" onClick={close}>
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
          {list === null && (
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
              {review.shown.status !== 'running' &&
                (review.shown.votes?.length ? (
                  <>
                    {review.shown.votes.map((vote, i) => {
                      const v = voteFacts(vote);
                      return (
                        <div key={i} style={{ margin: '6px 0', overflowWrap: 'anywhere' }}>
                          <strong>{v.title}</strong>
                          <p style={{ margin: '2px 0' }}>{v.facts}</p>
                          {v.reasons.map((why, n) => (
                            <p key={n} style={{ margin: '2px 0', opacity: 0.8, whiteSpace: 'pre-wrap' }}>
                              {why}
                            </p>
                          ))}
                        </div>
                      );
                    })}
                    <p style={{ margin: '4px 0' }}>{totalCost(review.shown)}</p>
                  </>
                ) : (
                  <p style={{ margin: '4px 0' }}>Scores, answering models and cost: not known.</p>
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
                          placeholder="Model name (e.g. qwen3:8b)"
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
                      checked={paid}
                      disabled={busy}
                      onChange={(e) => setPaidFor(e.target.checked ? s.change.change_id : '')}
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
                {paid && (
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
                    disabled={busy || startingThis}
                    onClick={() => void startCouncilReview(s.change.change_id)}
                  >
                    {startingThis ? 'Review under way…' : 'Start review'}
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
