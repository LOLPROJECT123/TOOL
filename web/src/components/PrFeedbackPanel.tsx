import { useRef, useState } from 'react';
import { lists, readNote, useRead } from './readOrSay';
import {
  CHECK_CONCLUSIONS,
  COMMENT_KINDS,
  MERGEABLE_STATES,
  agentChoice,
  agentProgress,
  buildFetchPayload,
  buildIngestPayload,
  parseSnapshotJson,
  workingAgents,
} from './prFeedbackActions';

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
  agent_read_at?: string | null;
  agent_state?: string | null;
  agent_state_at?: string | null;
  agent_commit?: string | null;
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

const notConfirmed =
  'Could not confirm that it was added: it may have been. The answer was lost or did not say what was added. Check the list before you send it again.';
// What the gateway's fetch leaves out.
const NOT_READ =
  'Only finished checks are read, at most 200 of them. Of the comments and review texts, at most the newest 100 are added. A review without text is not added.';

const CUT_OFF: Record<string, string> = {
  conversation_comments: 'Only the first 500 conversation comments were read; newer ones may be missing.',
  line_comments: 'Only the newest 500 comments on lines were read; older ones may be missing.',
  reviews: 'Only the first 500 reviews were read; newer ones may be missing.',
  checks: 'Only the first 200 check runs were read; others may be missing.',
};

/** What the gateway says one fetch did not add. */
function unreadText(unread: unknown): string {
  if (typeof unread !== 'object' || unread === null) return 'The gateway did not say whether anything was left out.';
  const u = unread as Record<string, unknown>;
  const said: string[] = [];
  const comments = typeof u.comments_left_out === 'number' ? u.comments_left_out : 0;
  const checks = typeof u.checks_left_out === 'number' ? u.checks_left_out : 0;
  if (comments > 0) said.push(`At least ${comments} older comments or reviews were left out.`);
  if (checks > 0) said.push(`Check runs not read: ${checks}.`);
  if (Array.isArray(u.lists_cut_off)) {
    for (const list of u.lists_cut_off) said.push(CUT_OFF[String(list)] ?? 'A list on GitHub was not read to its end.');
  }
  return said.join(' ');
}

interface Readiness {
  repo: string;
  pr_number: number;
  head_sha: string;
  fetched_at: string | null;
  as_of?: string[];
  ready: boolean;
  reasons: string[];
}

async function errorText(res: Response): Promise<string> {
  try {
    const d = await res.json();
    if (d && typeof d.error === 'string') return d.error;
  } catch {
    /* not JSON */
  }
  return `Request failed (HTTP ${res.status}).`;
}

export function PrFeedbackPanel({ activeSessionId }: { activeSessionId?: string | null } = {}) {
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false);
  const [action, setAction] = useState<Record<string, string>>({});

  const [formOpen, setFormOpen] = useState(false);
  const [formMode, setFormMode] = useState<'form' | 'json' | 'fetch'>('form');
  const [repo, setRepo] = useState('');
  const [prNumber, setPrNumber] = useState('');
  const [headSha, setHeadSha] = useState('');
  const [branch, setBranch] = useState('');
  const [mergeable, setMergeable] = useState('');
  const [checkName, setCheckName] = useState('');
  const [checkConclusion, setCheckConclusion] = useState('');
  const [commentKind, setCommentKind] = useState('review');
  const [authorLogin, setAuthorLogin] = useState('');
  const [commentBody, setCommentBody] = useState('');
  const [rawJson, setRawJson] = useState('');
  const [fetchSessionId, setFetchSessionId] = useState(activeSessionId ?? '');
  const [manifestId, setManifestId] = useState('');

  const [gateOpen, setGateOpen] = useState(false);
  // Read only while the part is open, from what the gateway has stored.
  const readiness = useRead<{ prs: Readiness[]; more?: boolean }>(gateOpen ? '/api/pr-feedback/readiness' : null, (body) => lists(body, 'prs'));

  const read = useRead<{ items: Item[]; counts?: Counts | null }>('/api/pr-feedback/items', (body) => lists(body, 'items'));
  const items = read.data?.items ?? [];
  const counts = read.data?.counts ?? null;
  const load = read.again;

  // The item whose "Send to an agent" is open. The agents are read only then.
  const [sendFor, setSendFor] = useState<string | null>(null);
  const [chosen, setChosen] = useState('');
  // Agent ids by principal id, from the agents read so far.
  const [names, setNames] = useState<Record<string, string>>({});
  const agentsRead = useRead<{ principals: unknown[] }>(
    sendFor === null ? null : '/api/principals?with_counts=true',
    (body) => lists(body, 'principals'),
    (data) => data && setNames((known) => ({ ...known, ...Object.fromEntries(workingAgents(data.principals).map((a) => [a.id, a.agent_id])) })),
  );
  const agents = agentsRead.data ? workingAgents(agentsRead.data.principals) : [];
  const openSend = (id: string | null) => {
    setChosen('');
    setSendFor(id);
    // Already open for another item: read again for this one.
    if (id !== null && sendFor !== null) void agentsRead.again();
  };

  // `done` gives null for an answer that does not say what happened. `unsure` is
  // said then, and when the answer is lost: the words stay.
  const post = async (
    path: string,
    body: unknown,
    done: (d: Record<string, unknown>) => string | null,
    onSuccess?: () => void,
    unsure = 'Could not confirm that this was done. Check the list before you try again.',
  ) => {
    if (busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    setError('');
    setNotice('');
    try {
      const res = await fetch(path, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
      if (!res.ok) {
        setError(await errorText(res));
      } else {
        const parsed: unknown = await res.json().catch(() => null);
        const said = typeof parsed === 'object' && parsed !== null && !Array.isArray(parsed) ? done(parsed as Record<string, unknown>) : null;
        if (said === null) {
          setError(unsure);
          return;
        }
        setNotice(said);
        onSuccess?.();
      }
    } catch {
      setError(unsure);
    } finally {
      busyRef.current = false;
      setBusy(false);
      await Promise.all([load(), readiness.again()]);
    }
  };

  const ingestSummary = (d: Record<string, unknown>, label: string) => {
    if (typeof d.created !== 'number' || typeof d.duplicates !== 'number') return null;
    const created = d.created;
    const dupes = d.duplicates;
    const cards = typeof d.cards === 'number' ? d.cards : 0;
    const held = typeof d.held_by_cap === 'number' ? d.held_by_cap : 0;
    const parts = [`${created} new`, `${dupes} duplicate${dupes === 1 ? '' : 's'}`];
    if (cards > 0) parts.push(`${cards} sent to inbox`);
    if (held > 0) parts.push(`${held} held (inbox full)`);
    return `${label}: ${parts.join(', ')}.`;
  };

  const submitIngest = async (e: React.FormEvent) => {
    e.preventDefault();
    if (busyRef.current) return;
    const built =
      formMode === 'json'
        ? parseSnapshotJson(rawJson)
        : buildIngestPayload({
            repo,
            pr_number: prNumber,
            head_sha: headSha,
            branch,
            mergeable,
            check_name: checkName,
            check_conclusion: checkConclusion,
            comment_kind: commentKind,
            author_login: authorLogin,
            comment_body: commentBody,
          });
    if (!built.ok) {
      setError(built.error);
      setNotice('');
      return;
    }
    await post(
      '/api/pr-feedback/ingest',
      built.payload,
      (d) => ingestSummary(d, 'Snapshot added'),
      // Only the words of the form that was sent are cleared.
      () => {
        if (formMode === 'json') {
          setRawJson('');
          return;
        }
        setCheckName('');
        setCheckConclusion('');
        setAuthorLogin('');
        setCommentBody('');
      },
      notConfirmed,
    );
  };

  const submitFetch = async (e: React.FormEvent) => {
    e.preventDefault();
    if (busyRef.current) return;
    const built = buildFetchPayload({
      repo,
      pr_number: prNumber,
      session_id: fetchSessionId || activeSessionId || '',
      manifest_id: manifestId,
    });
    if (!built.ok) {
      setError(built.error);
      setNotice('');
      return;
    }
    await post(
      '/api/pr-feedback/fetch',
      built.payload,
      (d) => {
        const summary = ingestSummary(d, 'Fetched from GitHub');
        return summary && [summary, unreadText(d.unread), NOT_READ].filter(Boolean).join(' ');
      },
      undefined,
      notConfirmed,
    );
  };

  const decide = (it: Item, body: Record<string, unknown>, done: (d: Record<string, unknown>) => string | null) =>
    post(`/api/pr-feedback/items/${encodeURIComponent(it.id)}/decide`, body, done);

  const approve = (it: Item) =>
    decide(it, { decision: 'request_approval', action: action[it.id] ?? ACTIONS[0].value }, () =>
      'Approval requested. Approve it in the approvals list with its code, then press Confirm here.',
    );
  const confirm = (it: Item) =>
    // The gateway says what confirming this action did.
    decide(it, { decision: 'confirm', approval_id: it.approval_id }, (d) => (typeof d.note === 'string' ? d.note : null));
  const dismiss = (it: Item) => decide(it, { decision: 'dismiss' }, () => 'Dismissed.');
  const toOwner = (it: Item) =>
    post(`/api/pr-feedback/items/${encodeURIComponent(it.id)}/route`, { to: 'owner' }, () => 'Sent to your inbox.');

  const toAgent = (it: Item) => {
    const agent = agents.find((a) => a.id === chosen);
    if (!agent) return;
    return post(
      `/api/pr-feedback/items/${encodeURIComponent(it.id)}/route`,
      { to: 'agent', principal_id: agent.id },
      (d) => {
        if (d.status === 'open') return `Sent to agent ${agent.agent_id}. It is open in the agent’s inbox.`;
        if (d.status === 'held') return `Sent to agent ${agent.agent_id}. It is held: that agent’s inbox is full.`;
        return null;
      },
      () => openSend(null),
      'Could not confirm that it was sent: it may have been. Look at the list before trying again.',
    );
  };
  const withWhom = (route: string) => {
    if (route === 'owner') return 'you';
    const id = route.slice('agent:'.length);
    return `agent ${names[id] ?? id.slice(0, 8)}`;
  };

  const total = items.length;
  const closed = (it: Item) => it.status === 'dismissed' || it.status === 'approved';

  return (
    <div className="card" style={{ marginBottom: 20 }}>
      <div className="card-header">
        <h3 className="card-title">PR feedback ({read.data ? total : 'not known'})</h3>
        <div className="control-group">
          <button
            className="btn sm"
            type="button"
            onClick={() => setFormOpen((open) => !open)}
            aria-expanded={formOpen}
          >
            {formOpen ? 'Hide add form' : 'Add or fetch PR'}
          </button>
          <button className="btn sm" type="button" onClick={() => void load()} disabled={busy}>
            Refresh
          </button>
        </div>
      </div>
      <p style={{ marginTop: 0 }}>
        Failed checks, merge conflicts and review comments on pull requests. Each goes to the agent working on that
        branch, or to you. Comments come from outside this computer, so they are untrusted: they are shown cleaned and
        never followed as instructions. Nothing here pushes, merges or posts.
      </p>
      {formOpen && (
        <div
          style={{
            border: '1px solid var(--border)',
            borderRadius: 8,
            padding: 12,
            marginBottom: 12,
            background: 'var(--bg-surface-subtle)',
          }}
        >
          <div className="control-group" style={{ marginBottom: 10 }}>
            <button
              className={`btn sm${formMode === 'form' ? ' primary' : ''}`}
              type="button"
              onClick={() => setFormMode('form')}
              disabled={busy}
            >
              Add snapshot
            </button>
            <button
              className={`btn sm${formMode === 'json' ? ' primary' : ''}`}
              type="button"
              onClick={() => setFormMode('json')}
              disabled={busy}
            >
              Paste JSON
            </button>
            <button
              className={`btn sm${formMode === 'fetch' ? ' primary' : ''}`}
              type="button"
              onClick={() => setFormMode('fetch')}
              disabled={busy}
            >
              Fetch from GitHub
            </button>
          </div>
          {formMode === 'form' && (
            <form onSubmit={(e) => void submitIngest(e)} style={{ display: 'grid', gap: 8 }}>
              <div className="control-group" style={{ flexWrap: 'wrap' }}>
                <input
                  className="text-input"
                  value={repo}
                  onChange={(e) => setRepo(e.target.value)}
                  aria-label="Repository"
                  placeholder="Repository (owner/name)"
                  disabled={busy}
                  style={{ minWidth: 200 }}
                />
                <input
                  className="text-input"
                  value={prNumber}
                  onChange={(e) => setPrNumber(e.target.value)}
                  aria-label="Pull request number"
                  placeholder="PR number"
                  inputMode="numeric"
                  disabled={busy}
                  style={{ maxWidth: 110 }}
                />
                <input
                  className="text-input mono"
                  value={headSha}
                  onChange={(e) => setHeadSha(e.target.value)}
                  aria-label="Latest commit of the pull request (full id)"
                  placeholder="Latest commit of the pull request (full id)"
                  disabled={busy}
                  style={{ minWidth: 260, flex: 1 }}
                />
              </div>
              <div className="control-group" style={{ flexWrap: 'wrap' }}>
                <input
                  className="text-input"
                  value={branch}
                  onChange={(e) => setBranch(e.target.value)}
                  aria-label="Branch"
                  placeholder="Branch (optional, links to agent worktree)"
                  disabled={busy}
                  style={{ minWidth: 220 }}
                />
                <select
                  className="select-pill"
                  value={mergeable}
                  onChange={(e) => setMergeable(e.target.value)}
                  aria-label="Merge state"
                  disabled={busy}
                >
                  <option value="">Merge state (optional)</option>
                  {MERGEABLE_STATES.map((m) => (
                    <option key={m.value} value={m.value}>
                      {m.label}
                    </option>
                  ))}
                </select>
              </div>
              <div className="control-group" style={{ flexWrap: 'wrap' }}>
                <input
                  className="text-input"
                  value={checkName}
                  onChange={(e) => setCheckName(e.target.value)}
                  aria-label="Check name"
                  placeholder="Check name (optional)"
                  disabled={busy}
                  style={{ minWidth: 200 }}
                />
                <select
                  className="select-pill"
                  value={checkConclusion}
                  onChange={(e) => setCheckConclusion(e.target.value)}
                  aria-label="Check result"
                  disabled={busy}
                >
                  <option value="">(none)</option>
                  {CHECK_CONCLUSIONS.map((c) => (
                    <option key={c.value} value={c.value}>
                      {c.label}
                    </option>
                  ))}
                </select>
              </div>
              <div className="control-group" style={{ flexWrap: 'wrap' }}>
                <select
                  className="select-pill"
                  value={commentKind}
                  onChange={(e) => setCommentKind(e.target.value)}
                  aria-label="Comment kind"
                  disabled={busy}
                >
                  {COMMENT_KINDS.map((k) => (
                    <option key={k.value} value={k.value}>
                      {k.label}
                    </option>
                  ))}
                </select>
                <input
                  className="text-input"
                  value={authorLogin}
                  onChange={(e) => setAuthorLogin(e.target.value)}
                  aria-label="Author login"
                  placeholder="Author login (optional)"
                  disabled={busy}
                  style={{ maxWidth: 180 }}
                />
              </div>
              <textarea
                className="text-input"
                rows={3}
                value={commentBody}
                onChange={(e) => setCommentBody(e.target.value)}
                aria-label="Comment text"
                placeholder="Review or PR comment text (optional, stored cleaned and untrusted)"
                disabled={busy}
              />
              <div>
                <button className="btn sm primary" type="submit" disabled={busy}>
                  {busy ? 'Sending…' : 'Add PR feedback'}
                </button>
              </div>
            </form>
          )}
          {formMode === 'json' && (
            <form onSubmit={(e) => void submitIngest(e)} style={{ display: 'grid', gap: 8 }}>
              <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                Paste a snapshot JSON object with <code>repo</code>, <code>pr_number</code>, and <code>head_sha</code>{' '}
                (plus optional <code>branch</code>, <code>mergeable</code>, <code>check_runs</code>,{' '}
                <code>comments</code>, or <code>local_git</code>).
              </div>
              <textarea
                className="text-input mono"
                rows={6}
                value={rawJson}
                onChange={(e) => setRawJson(e.target.value)}
                aria-label="Snapshot JSON"
                placeholder='{"repo":"owner/name","pr_number":1,"head_sha":"...","comments":[{"kind":"review","author_login":"reviewer","body":"..."}]}'
                disabled={busy}
              />
              <div>
                <button className="btn sm primary" type="submit" disabled={busy}>
                  {busy ? 'Sending…' : 'Submit JSON snapshot'}
                </button>
              </div>
            </form>
          )}
          {formMode === 'fetch' && (
            <form onSubmit={(e) => void submitFetch(e)} style={{ display: 'grid', gap: 8 }}>
              <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                Reads the PR, checks, comments, and review texts from GitHub through your approved network entry for{' '}
                <code>api.github.com</code>. Refused while Local Only or Airplane Mode is active. {NOT_READ}
              </div>
              <div className="control-group" style={{ flexWrap: 'wrap' }}>
                <input
                  className="text-input"
                  value={repo}
                  onChange={(e) => setRepo(e.target.value)}
                  aria-label="Repository"
                  placeholder="Repository (owner/name)"
                  disabled={busy}
                  style={{ minWidth: 200 }}
                />
                <input
                  className="text-input"
                  value={prNumber}
                  onChange={(e) => setPrNumber(e.target.value)}
                  aria-label="Pull request number"
                  placeholder="PR number"
                  inputMode="numeric"
                  disabled={busy}
                  style={{ maxWidth: 110 }}
                />
              </div>
              <div className="control-group" style={{ flexWrap: 'wrap' }}>
                <input
                  className="text-input"
                  value={fetchSessionId}
                  onChange={(e) => setFetchSessionId(e.target.value)}
                  aria-label="Chat session ID"
                  placeholder={activeSessionId ? `Chat session ID (default: ${activeSessionId})` : 'Chat session ID'}
                  disabled={busy}
                  style={{ minWidth: 220 }}
                />
                <input
                  className="text-input"
                  value={manifestId}
                  onChange={(e) => setManifestId(e.target.value)}
                  aria-label="Approved network entry for api.github.com (its ID)"
                  placeholder="Network entry for api.github.com (its ID)"
                  disabled={busy}
                  style={{ minWidth: 220 }}
                />
              </div>
              <div>
                <button className="btn sm primary" type="submit" disabled={busy}>
                  {busy ? 'Fetching…' : 'Fetch from GitHub'}
                </button>
              </div>
            </form>
          )}
        </div>
      )}
      <div
        style={{
          border: '1px solid var(--border)',
          borderRadius: 8,
          padding: 12,
          marginBottom: 12,
          background: 'var(--bg-surface-subtle)',
        }}
      >
        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
          <button
            className="btn sm"
            type="button"
            onClick={() => setGateOpen((open) => !open)}
            aria-expanded={gateOpen}
          >
            Merge readiness check (advisory)
          </button>
          <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
            Advisory check only — nothing is merged or pushed.
          </span>
        </div>
        {gateOpen && (
          <div style={{ display: 'grid', gap: 8, marginTop: 10, fontSize: 12 }}>
            <div style={{ color: 'var(--text-secondary)' }}>
              From the items and the last fetch TOOL has stored. Nothing is asked of GitHub here.
            </div>
            {readNote([['merge readiness', readiness]], Boolean(readiness.data))}
            {!readiness.data && !readiness.problem && <div>Reading merge readiness…</div>}
            {readiness.data?.prs.length === 0 && <div>No pull request is stored yet.</div>}
            {!readiness.problem &&
              readiness.data?.prs.map((pr) => (
                <div key={`${pr.repo}#${pr.pr_number}`}>
                  <strong>
                    {pr.repo} #{pr.pr_number} · {pr.ready ? 'Ready (advisory only)' : 'Not ready (advisory only)'}
                  </strong>
                  <div>Latest commit TOOL knows: {pr.head_sha.slice(0, 12)}</div>
                  {pr.fetched_at ? (
                    <>
                      <div>As of the last fetch, {new Date(pr.fetched_at).toLocaleString()}:</div>
                      <ul style={{ margin: 0, paddingLeft: 18 }}>
                        {(pr.as_of ?? []).map((line) => (
                          <li key={line}>{line}</li>
                        ))}
                      </ul>
                    </>
                  ) : (
                    <div>Last fetch from GitHub: not known</div>
                  )}
                  <div>Why it is not ready:</div>
                  <ul style={{ margin: 0, paddingLeft: 18 }}>
                    {pr.reasons.map((reason) => (
                      <li key={reason}>{reason}</li>
                    ))}
                  </ul>
                </div>
              ))}
            {readiness.data?.more && <div>Only the 50 most recently updated pull requests are shown.</div>}
          </div>
        )}
      </div>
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
      {/* Always there, so a success is announced when it comes. */}
      <div role="status">{notice && <div>{notice}</div>}</div>
      {readNote([['PR feedback', read]], Boolean(read.data))}
      {!read.data && !read.problem && <p>Reading PR feedback…</p>}
      {read.data && total === 0 && (
        <p>No PR feedback yet. Use &ldquo;Add or fetch PR&rdquo; above to add a snapshot or fetch a pull request from GitHub.</p>
      )}
      {items.map((it) => (
        <div key={it.id} style={{ borderTop: '1px solid var(--border)', padding: '8px 0' }}>
          <div style={{ display: 'flex', justifyContent: 'space-between', gap: 8, flexWrap: 'wrap' }}>
            <strong>
              {it.repo} #{it.pr_number} · {CLASS_LABEL[it.class] ?? it.class}
            </strong>
            <span>
              {agentProgress(it) ?? STATUS_LABEL[it.status] ?? it.status}
              {it.outdated ? ' · older commit' : ''}
            </span>
          </div>
          <div style={{ fontSize: 12 }}>
            {it.author_login ? `From ${it.author_login} (${it.author_assoc}, not trusted)` : 'From a check or git'} · commit{' '}
            {it.head_sha.slice(0, 12)} · sent to {withWhom(it.route_to)} · sorted by{' '}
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
                    aria-label="What to do"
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
                  <button
                    className="btn sm"
                    disabled={busy}
                    aria-expanded={sendFor === it.id}
                    onClick={() => openSend(sendFor === it.id ? null : it.id)}
                  >
                    Send to an agent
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
          {sendFor === it.id && !closed(it) && it.status !== 'awaiting_approval' && (
            <div className="control-group" role="status" style={{ marginTop: 6, flexWrap: 'wrap', fontSize: 12 }}>
              {agentsRead.reading || (!agentsRead.data && !agentsRead.problem) ? (
                <span>Reading the agents…</span>
              ) : agentsRead.problem ? (
                <>
                  <span>Could not read the agents. {agentsRead.why}</span>
                  <button className="btn sm" type="button" onClick={() => void agentsRead.again()}>
                    Try again
                  </button>
                </>
              ) : agents.length === 0 ? (
                <span>No agent has a working token. Issue one on the Terminal page, under “Agent copies of the workspace”.</span>
              ) : (
                <>
                  <select aria-label="Agent" value={chosen} onChange={(e) => setChosen(e.target.value)} disabled={busy}>
                    <option value="">Choose an agent</option>
                    {agents.map((a) => (
                      <option key={a.id} value={a.id}>
                        {agentChoice(a, agents)}
                      </option>
                    ))}
                  </select>
                  <button className="btn sm" type="button" disabled={busy || !chosen} onClick={() => void toAgent(it)}>
                    Send
                  </button>
                </>
              )}
            </div>
          )}
        </div>
      ))}
    </div>
  );
}
