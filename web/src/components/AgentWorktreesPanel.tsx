import { useCallback, useEffect, useState } from 'react';

// Agent worktrees (#32). Owner-only screen.
// Give an agent its own copy of the workspace (a git worktree) so two agents
// never overwrite each other's files. From then on that agent's tool calls
// run in its copy. Device claims are shown read-only; agents make them.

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
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    const [p, w] = await Promise.all([fetch('/api/principals'), fetch('/api/worktrees/agents')]);
    if (!p.ok || !w.ok) {
      setError(`Could not load agent worktrees: ${await errorText(p.ok ? w : p)}`);
      return;
    }
    const rows: AgentRow[] = await p.json();
    setAgents(rows.filter((r) => r.kind === 'agent' && r.active));
    const d = await w.json();
    setWorktrees(d.worktrees ?? []);
    setClaims(d.device_claims ?? []);
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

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

  const revoke = (a: AgentRow) =>
    run(
      () => fetch(`/api/principals/${encodeURIComponent(a.id)}`, { method: 'DELETE' }),
      'Token revoked, with every helper it made.',
    );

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
        <button className="btn sm" onClick={() => void load()} disabled={busy}>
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
      {error && <div style={{ color: 'var(--danger, #b42318)' }}>{error}</div>}
      {notice && <div>{notice}</div>}

      {agents.length === 0 && <p>No active agent tokens. Issue one first (POST /api/principals/agents).</p>}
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
