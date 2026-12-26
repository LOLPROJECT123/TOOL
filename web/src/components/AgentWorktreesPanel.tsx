import { type FormEvent, useCallback, useEffect, useRef, useState } from 'react';
import {
  AGENT_CAPABILITIES,
  AGENT_DEFAULT_TTL_MINUTES,
  AGENT_MAX_TTL_MINUTES,
  MAX_DELEGATION_DEPTH,
  SANDBOX_MODES,
  buildIssueAgentPayload,
  needsDelegateCapWarning,
} from './agentTokenForm';

// Agent worktrees (#32). Owner-only screen.
// Issue agent tokens (#104) and give an agent its own copy of the workspace
// (a git worktree) so two agents never overwrite each other's files. From then
// on that agent's tool calls run in its copy. Device claims are shown
// read-only; agents make them.

interface AgentRow {
  id: string;
  kind: string;
  agent_id: string | null;
  session_id: string | null;
  active: boolean;
  expires_at: number;
  // #27: helpers made by another agent, and call budgets.
  parent_id?: string | null;
  max_calls?: number | null;
  used_calls?: number;
  depth_left?: number;
}

interface Worktree {
  principal_id: string;
  task_id: string;
  path: string;
  branch: string;
  created_at: number;
  removed_at: number | null;
}

interface Claim {
  device_id: string;
  principal_id: string;
  expires_at: number;
}

interface SessionOption {
  id: string;
  title?: string;
}

interface IssuedToken {
  principalId: string | null;
  token: string;
  agentId: string;
  sessionId: string;
}

const MANUAL_SESSION_VALUE = '';

async function errorText(res: Response): Promise<string> {
  try {
    const d = await res.json();
    if (d && typeof d.error === 'string') return d.error;
  } catch {
    /* not JSON */
  }
  return `Request failed (HTTP ${res.status}).`;
}

export function AgentWorktreesPanel() {
  const [agents, setAgents] = useState<AgentRow[]>([]);
  const [worktrees, setWorktrees] = useState<Worktree[]>([]);
  const [claims, setClaims] = useState<Claim[]>([]);
  const [sessions, setSessions] = useState<SessionOption[]>([]);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);

  // Issue-agent form state.
  const [agentId, setAgentId] = useState('');
  const [sessionChoice, setSessionChoice] = useState(MANUAL_SESSION_VALUE);
  const [useManualSession, setUseManualSession] = useState(false);
  const [manualSessionId, setManualSessionId] = useState('');
  const [selectedCaps, setSelectedCaps] = useState<string[]>(['tools.call']);
  const [sandboxMode, setSandboxMode] = useState('read_only');
  const [ttlMinutes, setTtlMinutes] = useState(String(AGENT_DEFAULT_TTL_MINUTES));
  const [maxCalls, setMaxCalls] = useState('');
  const [maxDepth, setMaxDepth] = useState('0');
  const [formError, setFormError] = useState('');
  const [issuing, setIssuing] = useState(false);

  // Raw token lives ONLY in component state and is cleared before re-issue,
  // on revoke of that principal, on Dismiss, and on unmount. Never persisted or logged.
  const [issuedToken, setIssuedToken] = useState<IssuedToken | null>(null);
  const [copied, setCopied] = useState(false);
  const [copyHint, setCopyHint] = useState('');
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      setIssuedToken(null);
    };
  }, []);

  const load = useCallback(async () => {
    const [p, w, s] = await Promise.all([
      fetch('/api/principals'),
      fetch('/api/worktrees/agents'),
      fetch('/api/sessions').catch(() => null),
    ]);
    if (!mountedRef.current) return;
    if (!p.ok || !w.ok) {
      setError(`Could not load agent worktrees: ${await errorText(p.ok ? w : p)}`);
      return;
    }
    const rows: AgentRow[] = await p.json();
    const d = await w.json();
    if (!mountedRef.current) return;
    setAgents(rows.filter((r) => r.kind === 'agent' && r.active));
    setWorktrees(d.worktrees ?? []);
    setClaims(d.device_claims ?? []);

    if (s && s.ok) {
      try {
        const list = (await s.json()) as unknown;
        if (!mountedRef.current) return;
        const parsed = Array.isArray(list) ? (list as SessionOption[]) : [];
        const validSessions = parsed.filter(
          (item) => item && typeof item.id === 'string' && item.id.trim().length > 0,
        );
        setSessions(validSessions);
        setSessionChoice((prev) => {
          if (validSessions.length === 0) return MANUAL_SESSION_VALUE;
          if (prev && validSessions.some((item) => item.id === prev)) return prev;
          return validSessions[0].id;
        });
      } catch {
        if (!mountedRef.current) return;
        setSessions([]);
        setSessionChoice(MANUAL_SESSION_VALUE);
      }
    } else {
      setSessions([]);
      setSessionChoice(MANUAL_SESSION_VALUE);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const toggleCap = (capId: string) => {
    setSelectedCaps((prev) => (prev.includes(capId) ? prev.filter((c) => c !== capId) : [...prev, capId]));
  };

  const showManualInput = useManualSession || sessions.length === 0;
  const effectiveSessionId = showManualInput ? manualSessionId : sessionChoice;
  const showDelegateNote = needsDelegateCapWarning(selectedCaps, maxDepth);

  const issue = async (e: FormEvent) => {
    e.preventDefault();
    setFormError('');
    setNotice('');
    setCopied(false);
    setCopyHint('');
    setIssuedToken(null);

    const built = buildIssueAgentPayload({
      agent_id: agentId,
      session_id: effectiveSessionId,
      caps: selectedCaps,
      max_sandbox_mode: sandboxMode,
      ttl_minutes: ttlMinutes,
      max_calls: maxCalls,
      max_depth: maxDepth,
    });
    if (!built.ok) {
      setFormError(built.error);
      return;
    }

    setIssuing(true);
    try {
      const res = await fetch('/api/principals/agents', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(built.payload),
      });
      if (!mountedRef.current) return;
      if (!res.ok) {
        setFormError(await errorText(res));
        return;
      }
      const body = (await res.json()) as { token?: unknown; principal?: { id?: unknown } };
      if (!mountedRef.current) return;
      if (typeof body.token !== 'string' || !body.token) {
        setFormError('Token was created, but the server did not return it.');
        return;
      }
      setIssuedToken({
        principalId: typeof body.principal?.id === 'string' ? body.principal.id : null,
        token: body.token,
        agentId: built.payload.agent_id,
        sessionId: built.payload.session_id,
      });
      setAgentId('');
      setNotice(`Issued token for ${built.payload.agent_id}.`);
      await load();
    } catch (err) {
      if (mountedRef.current) {
        setFormError(err instanceof Error ? err.message : String(err));
      }
    } finally {
      if (mountedRef.current) {
        setIssuing(false);
      }
    }
  };

  const copyToken = async () => {
    if (!issuedToken) return;
    setCopyHint('');
    if (!navigator.clipboard?.writeText) {
      setCopied(false);
      setCopyHint('Clipboard access is unavailable. Select the token above and copy it manually.');
      return;
    }
    try {
      await navigator.clipboard.writeText(issuedToken.token);
      if (mountedRef.current) {
        setCopied(true);
      }
    } catch {
      if (mountedRef.current) {
        setCopied(false);
        setCopyHint('Clipboard access is unavailable. Select the token above and copy it manually.');
      }
    }
  };

  const dismissToken = () => {
    setIssuedToken(null);
    setCopied(false);
    setCopyHint('');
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

  const live = worktrees.filter((w) => w.removed_at == null);
  const deleted = new Set(worktrees.filter((w) => w.removed_at != null).map((w) => w.principal_id));
  const byPrincipal = new Map(live.map((w) => [w.principal_id, w]));
  const name = (pid: string) => {
    const a = agents.find((x) => x.id === pid);
    return a ? `${a.agent_id} (chat ${(a.session_id ?? '').slice(0, 8)})` : `agent ${pid.slice(0, 8)}`;
  };

  const fork = (pid: string) =>
    run(
      () =>
        fetch('/api/worktrees/agents/fork', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ principal_id: pid }),
        }),
      'Copy made. This agent now works in its own copy.',
    );

  const revoke = (a: AgentRow) => {
    if (issuedToken?.principalId === a.id) {
      dismissToken();
    }
    return run(
      () => fetch(`/api/principals/${encodeURIComponent(a.id)}`, { method: 'DELETE' }),
      'Token revoked, with every helper it made.',
    );
  };

  // #27: who made this agent, how many calls it has used, when it expires.
  const details = (a: AgentRow) => {
    const parts: string[] = [];
    if (a.parent_id) parts.push(`Helper made by ${name(a.parent_id)}`);
    const used = a.used_calls ?? 0;
    parts.push(a.max_calls != null ? `Calls used: ${used} of ${a.max_calls}` : `Calls used: ${used} (no limit)`);
    parts.push(`Expires ${new Date(a.expires_at * 1000).toLocaleString()}`);
    if ((a.depth_left ?? 0) > 0) parts.push(`Can make helpers ${a.depth_left} level(s) deep`);
    return parts.join(' · ');
  };

  const remove = (w: Worktree, force: boolean) =>
    run(
      () => fetch(`/api/worktrees/agents/${encodeURIComponent(w.task_id)}${force ? '?force=true' : ''}`, { method: 'DELETE' }),
      'Copy deleted. This agent cannot run tools until you make a new copy for it (or revoke its token).',
    );

  return (
    <div className="card">
      <div className="card-header">
        <h3 className="card-title">Agent copies of the workspace ({live.length})</h3>
        <button className="btn sm" onClick={() => void load()} disabled={busy || issuing}>
          Refresh
        </button>
      </div>
      <p style={{ marginTop: 0 }}>
        Give an agent its own copy (a git worktree) so agents working at the same time do not overwrite each other. The
        workspace must be a git repository. A copy keeps agents' files apart; it does not make an agent safer on its own.
      </p>
      <p style={{ marginTop: 0 }}>
        TOOL's file tools refuse an agent's write if the file changed since that agent read it. Commands in the sandbox,
        you and other programs can still change any file. TOOL does not stop that, but it notices before an agent writes
        over it.
      </p>
      {error && <div style={{ color: 'var(--danger-text, #b42318)' }}>{error}</div>}
      {notice && <div>{notice}</div>}

      <form
        onSubmit={(e) => void issue(e)}
        style={{
          border: '1px solid var(--border)',
          borderRadius: 6,
          padding: 12,
          marginBottom: 14,
          display: 'grid',
          gap: 10,
        }}
      >
        <h4 style={{ margin: 0 }}>Issue agent token</h4>
        <div style={{ display: 'grid', gap: 8, gridTemplateColumns: 'repeat(auto-fit, minmax(220px, 1fr))' }}>
          <label style={{ display: 'grid', gap: 4, fontSize: 13 }}>
            <span>Agent name</span>
            <input
              type="text"
              value={agentId}
              onChange={(e) => setAgentId(e.target.value)}
              placeholder="e.g. code-reviewer"
              autoComplete="off"
              maxLength={64}
            />
          </label>

          <label style={{ display: 'grid', gap: 4, fontSize: 13 }}>
            <span>Chat session</span>
            <select
              value={showManualInput ? MANUAL_SESSION_VALUE : sessionChoice}
              onChange={(e) => {
                if (e.target.value === MANUAL_SESSION_VALUE) {
                  setUseManualSession(true);
                } else {
                  setUseManualSession(false);
                  setSessionChoice(e.target.value);
                }
              }}
            >
              {sessions.map((s) => (
                <option key={s.id} value={s.id}>
                  {s.title ? `${s.title} (${s.id.slice(0, 8)})` : s.id}
                </option>
              ))}
              <option value={MANUAL_SESSION_VALUE}>Enter session ID manually</option>
            </select>
          </label>

          {showManualInput && (
            <label style={{ display: 'grid', gap: 4, fontSize: 13 }}>
              <span>Session ID</span>
              <input
                type="text"
                value={manualSessionId}
                onChange={(e) => setManualSessionId(e.target.value)}
                placeholder="Paste chat session ID"
                autoComplete="off"
                maxLength={128}
              />
            </label>
          )}
        </div>

        <fieldset style={{ border: '1px solid var(--border)', borderRadius: 4, padding: '8px 10px', margin: 0 }}>
          <legend style={{ fontSize: 13, padding: '0 4px' }}>Permissions</legend>
          <div style={{ display: 'grid', gap: 6, gridTemplateColumns: 'repeat(auto-fit, minmax(240px, 1fr))' }}>
            {AGENT_CAPABILITIES.map((cap) => (
              <label key={cap.id} style={{ display: 'flex', gap: 8, alignItems: 'flex-start', fontSize: 13 }}>
                <input
                  type="checkbox"
                  checked={selectedCaps.includes(cap.id)}
                  onChange={() => toggleCap(cap.id)}
                  style={{ marginTop: 2 }}
                />
                <span>
                  <strong>{cap.label}</strong>
                  <span style={{ display: 'block', fontSize: 12, opacity: 0.8 }}>{cap.description}</span>
                </span>
              </label>
            ))}
          </div>
        </fieldset>

        <div style={{ display: 'grid', gap: 8, gridTemplateColumns: 'repeat(auto-fit, minmax(170px, 1fr))' }}>
          <label style={{ display: 'grid', gap: 4, fontSize: 13 }}>
            <span>Sandbox limit</span>
            <select value={sandboxMode} onChange={(e) => setSandboxMode(e.target.value)}>
              {SANDBOX_MODES.map((m) => (
                <option key={m.id} value={m.id}>
                  {m.label}
                </option>
              ))}
            </select>
          </label>

          <label style={{ display: 'grid', gap: 4, fontSize: 13 }}>
            <span>Lifetime (minutes)</span>
            <input
              type="number"
              min={1}
              max={AGENT_MAX_TTL_MINUTES}
              step={1}
              value={ttlMinutes}
              onChange={(e) => setTtlMinutes(e.target.value)}
            />
          </label>

          <label style={{ display: 'grid', gap: 4, fontSize: 13 }}>
            <span>Call limit (optional)</span>
            <input
              type="number"
              min={1}
              step={1}
              value={maxCalls}
              onChange={(e) => setMaxCalls(e.target.value)}
              placeholder="No limit"
            />
          </label>

          <label style={{ display: 'grid', gap: 4, fontSize: 13 }}>
            <span>Helper depth (0–{MAX_DELEGATION_DEPTH})</span>
            <input
              type="number"
              min={0}
              max={MAX_DELEGATION_DEPTH}
              step={1}
              value={maxDepth}
              onChange={(e) => setMaxDepth(e.target.value)}
            />
          </label>
        </div>

        {showDelegateNote && (
          <div style={{ fontSize: 12, color: 'var(--warn-text, #b54708)' }}>
            Note: helper depth is above 0, but "Create helper tokens" (<code>agents.delegate</code>) is not checked.
            This agent will not be able to create helpers unless you check that permission.
          </div>
        )}

        {formError && (
          <div role="alert" style={{ fontSize: 13, color: 'var(--danger-text, #b42318)' }}>
            {formError}
          </div>
        )}

        <div className="control-group">
          <button className="btn sm" type="submit" disabled={issuing || busy}>
            {issuing ? 'Issuing…' : 'Issue agent token'}
          </button>
        </div>
      </form>

      {issuedToken && (
        <div
          role="status"
          style={{
            border: '1px solid var(--border)',
            borderRadius: 6,
            padding: 12,
            marginBottom: 14,
            background: 'var(--bg-surface-subtle, transparent)',
          }}
        >
          <div style={{ fontWeight: 600, marginBottom: 4 }}>
            Token for {issuedToken.agentId} (session {issuedToken.sessionId})
          </div>
          <p style={{ margin: '0 0 8px', fontSize: 13 }}>
            Shown once. Copy it now and give it only to this agent.
          </p>
          <code
            style={{
              display: 'block',
              wordBreak: 'break-all',
              padding: '6px 8px',
              border: '1px solid var(--border)',
              borderRadius: 4,
              marginBottom: 8,
            }}
          >
            {issuedToken.token}
          </code>
          {copyHint && (
            <div style={{ fontSize: 12, color: 'var(--warn-text, #b54708)', marginBottom: 8 }}>{copyHint}</div>
          )}
          <div className="control-group">
            <button className="btn sm" type="button" onClick={() => void copyToken()}>
              {copied ? 'Copied' : 'Copy'}
            </button>
            <button className="btn sm" type="button" onClick={dismissToken}>
              Dismiss
            </button>
          </div>
        </div>
      )}

      {agents.length === 0 && <p>No active agent tokens yet. Issue one above to get started.</p>}
      {agents.map((a) => {
        const w = byPrincipal.get(a.id);
        return (
          <div key={a.id} style={{ borderTop: '1px solid var(--border)', padding: '8px 0' }}>
            <div style={{ display: 'flex', justifyContent: 'space-between', gap: 8, flexWrap: 'wrap' }}>
              <strong>{name(a.id)}</strong>
              <span>{w
                  ? `Own copy on branch ${w.branch}`
                  : a.parent_id
                    ? "Works in its parent's copy (or the main workspace if the parent has none)"
                    : deleted.has(a.id)
                      ? 'Copy deleted: cannot run tools until you make a new one'
                      : 'Works in the main workspace'}</span>
            </div>
            <div style={{ fontSize: 12 }}>{details(a)}</div>
            {w && <div style={{ fontSize: 12, opacity: 0.8 }}>{w.path}</div>}
            <div className="control-group" style={{ marginTop: 6 }}>
              <button className="btn sm" disabled={busy} onClick={() => void revoke(a)}>
                Revoke (and its helpers)
              </button>
              {!w && !a.parent_id && (
                <button className="btn sm" disabled={busy} onClick={() => void fork(a.id)}>
                  Make a copy for this agent
                </button>
              )}
              {w && (
                <>
                  <button className="btn sm" disabled={busy} onClick={() => void remove(w, false)}>
                    Delete copy
                  </button>
                  <button className="btn sm" disabled={busy} onClick={() => void remove(w, true)}>
                    Delete copy and its unsaved changes
                  </button>
                </>
              )}
            </div>
          </div>
        );
      })}
      {live
        .filter((w) => !agents.some((a) => a.id === w.principal_id))
        .map((w) => (
          <div key={w.task_id} style={{ borderTop: '1px solid var(--border)', padding: '8px 0' }}>
            <strong>{name(w.principal_id)}</strong> (token no longer active) · {w.branch}
            <div className="control-group" style={{ marginTop: 6 }}>
              <button className="btn sm" disabled={busy} onClick={() => void remove(w, false)}>
                Delete copy
              </button>
            </div>
          </div>
        ))}

      <h4>Devices in use ({claims.length})</h4>
      <p style={{ marginTop: 0, fontSize: 12 }}>
        Agents can reserve a device (for example a GPU) so they do not use it at the same time. This is a polite
        agreement between agents, not a lock: a program that does not ask is not stopped.
      </p>
      {claims.map((c) => (
        <div key={c.device_id}>
          {c.device_id} — {name(c.principal_id)} · until {new Date(c.expires_at * 1000).toLocaleTimeString()}
        </div>
      ))}
    </div>
  );
}
