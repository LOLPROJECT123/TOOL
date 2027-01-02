import { type FormEvent, useCallback, useEffect, useRef, useState } from 'react';
import {
  AGENT_CAPABILITIES,
  AGENT_DEFAULT_TTL_MINUTES,
  AGENT_MAX_TTL_MINUTES,
  MAX_DELEGATION_DEPTH,
  SANDBOX_MODES,
  buildIssueAgentPayload,
  needsDelegateCapWarning,
  needsDelegateDepthNote,
} from './agentTokenForm';
import { AgentApply } from './AgentApply';
import { AgentTeamMessages } from './AgentTeamMessages';
import { AgentFileClaims } from './AgentFileClaims';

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
  copied: boolean;
}

/** Whether a list has been read: not the same as the list being empty. */
type ReadState = 'loading' | 'ready' | 'failed';

// Not a possible session ID, so it cannot be one of the chats.
const MANUAL_SESSION_VALUE = '(manual)';

const TOKEN_READY = 'Token ready. Copy it now; it is shown once.';
const NO_ANSWER = 'No answer. The token may have been made; check the list and revoke it.';
const UNREADABLE = 'The answer could not be read. The token may have been made; check the list and revoke it.';
const REVOKE_NO_ANSWER = 'No answer. The token may still work; check the list.';
const NO_TOKEN = 'The server did not return the token. It may have been made; check the list and revoke it.';
const CHAT_MISSING = 'The chosen chat is no longer in the list. Choose a chat again.';
const NO_CLIPBOARD = 'Clipboard access is unavailable. Select the token above and copy it manually.';

/** The form's inputs and lists in the colours of the theme, readable in dark too. */
const FIELD = {
  background: 'var(--bg-app)',
  border: '1px solid var(--border-strong)',
  borderRadius: 4,
  padding: '4px 6px',
  minWidth: 0,
} as const;

/** Read out by screen readers, not drawn. */
const HEARD_ONLY = {
  position: 'absolute',
  width: 1,
  height: 1,
  overflow: 'hidden',
  clipPath: 'inset(50%)',
  whiteSpace: 'nowrap',
} as const;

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
  // Ended rows of every kind that TOOL's answer leaves out; null if it did not
  // say how many.
  const [endedNotShown, setEndedNotShown] = useState<number | null>(0);
  const [worktrees, setWorktrees] = useState<Worktree[]>([]);
  const [claims, setClaims] = useState<Claim[]>([]);
  const [sessions, setSessions] = useState<SessionOption[]>([]);
  const [listState, setListState] = useState<ReadState>('loading');
  const [chatsState, setChatsState] = useState<ReadState>('loading');
  const [loadError, setLoadError] = useState('');
  // The one status region: short sentences, never the token.
  const [said, setSaid] = useState('');
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);

  // Issue-agent form state.
  const [agentId, setAgentId] = useState('');
  // '' until a chat is chosen: none is chosen for you.
  const [sessionChoice, setSessionChoice] = useState('');
  const [manualSessionId, setManualSessionId] = useState('');
  const [selectedCaps, setSelectedCaps] = useState<string[]>(['tools.call']);
  const [sandboxMode, setSandboxMode] = useState('read_only');
  const [ttlMinutes, setTtlMinutes] = useState(String(AGENT_DEFAULT_TTL_MINUTES));
  const [maxCalls, setMaxCalls] = useState('');
  const [maxDepth, setMaxDepth] = useState('0');
  const [formError, setFormError] = useState('');
  const [issuing, setIssuing] = useState(false);

  // Raw token lives ONLY in component state. It is cleared by Dismiss, by a
  // confirmed revoke of that principal and on unmount, by nothing else: no new
  // token is issued while one is shown. Never persisted or logged.
  const [issuedToken, setIssuedToken] = useState<IssuedToken | null>(null);
  const [copyHint, setCopyHint] = useState('');
  const issuingRef = useRef(false);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      setIssuedToken(null);
    };
  }, []);

  // Never throws: each list says for itself that it could not be read, and
  // nothing else on the page (a shown token above all) changes.
  // Numbers the reads, so that only the newest one is shown.
  const newest = useRef(0);
  const load = useCallback(async () => {
    const mine = ++newest.current;
    const overtaken = () => !mountedRef.current || mine !== newest.current;
    const readAgents = async () => {
      try {
        const [p, w] = await Promise.all([fetch('/api/principals?with_counts=true'), fetch('/api/worktrees/agents')]);
        const refused = [p, w].some((r) => r.status === 401 || r.status === 403);
        // What may no longer be seen is taken off.
        if (refused && !overtaken()) {
          setAgents([]);
          setWorktrees([]);
          setClaims([]);
        }
        if (!p.ok || !w.ok) throw new Error(await errorText(p.ok ? w : p));
        // Every row that still works is in the answer, listed first.
        const listed = (await p.json()) as { principals: AgentRow[]; ended_not_shown: number };
        const d = await w.json();
        // An answer without its lists says nothing about what there is.
        if (![listed?.principals, d?.worktrees, d?.device_claims].every(Array.isArray)) throw new SyntaxError('not the lists');
        const active = listed.principals.filter((r) => r.kind === 'agent' && r.active);
        if (overtaken()) return;
        setAgents(active);
        setEndedNotShown(Number.isFinite(listed.ended_not_shown) ? listed.ended_not_shown : null);
        setWorktrees(d.worktrees);
        setClaims(d.device_claims);
        setLoadError('');
        setListState('ready');
      } catch (err) {
        if (overtaken()) return;
        // A TypeError or SyntaxError is a lost or unreadable answer.
        const why =
          err instanceof Error && !(err instanceof TypeError) && !(err instanceof SyntaxError)
            ? err.message
            : 'No readable answer from TOOL.';
        const text = `The list of agents could not be reloaded. ${why}`;
        setLoadError(text);
        setListState('failed');
        // Added to what an action just said, not put in its place.
        setSaid((prev) => (prev && !prev.includes(text) ? `${prev} ${text}` : text));
      }
    };

    const readChats = async () => {
      try {
        const res = await fetch('/api/sessions');
        const list: unknown = res.ok ? await res.json() : null;
        // After a refusal the chats read before are no longer shown.
        if ((res.status === 401 || res.status === 403) && !overtaken()) setSessions([]);
        if (!Array.isArray(list)) throw new Error('no list of chats');
        if (overtaken()) return;
        setSessions(
          (list as SessionOption[]).filter((item) => item && typeof item.id === 'string' && item.id.trim().length > 0),
        );
        setChatsState('ready');
      } catch {
        // The chats read before stay, and so does the choice.
        if (!overtaken()) setChatsState('failed');
      }
    };

    await Promise.all([readAgents(), readChats()]);
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const toggleCap = (capId: string) => {
    setSelectedCaps((prev) => (prev.includes(capId) ? prev.filter((c) => c !== capId) : [...prev, capId]));
  };

  // What the list and the input show is what is sent.
  const showManualInput =
    sessionChoice === MANUAL_SESSION_VALUE || (sessionChoice === '' && chatsState !== 'loading' && sessions.length === 0);
  const effectiveSessionId = showManualInput ? manualSessionId : sessionChoice;
  const chatMissing = !showManualInput && sessionChoice !== '' && !sessions.some((s) => s.id === sessionChoice);
  let chatsNote = '';
  if (chatsState === 'loading') chatsNote = 'Reading the list of chats…';
  else if (chatsState === 'failed') {
    chatsNote = sessions.length
      ? 'The list of chats could not be reloaded, so it may be out of date.'
      : 'Could not read the list of chats. You can enter a session ID.';
  } else if (sessions.length === 0) chatsNote = 'There are no chats yet. You can enter a session ID.';
  const showDelegateNote = needsDelegateCapWarning(selectedCaps, maxDepth);
  const showDepthNote = needsDelegateDepthNote(selectedCaps, maxDepth);

  const failForm = (text: string) => {
    setFormError(text);
    setSaid(text);
  };

  /** Sends one request for a token and shows what came of it. */
  const send = async (payload: { agent_id: string; session_id: string }) => {
    let res: Response;
    try {
      res = await fetch('/api/principals/agents', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload),
      });
    } catch {
      if (mountedRef.current) failForm(NO_ANSWER);
      return;
    }
    if (!mountedRef.current) return;
    if (!res.ok) {
      const text = await errorText(res);
      if (mountedRef.current) failForm(text);
      return;
    }
    let body: { token?: unknown; principal?: { id?: unknown } };
    try {
      body = await res.json();
    } catch {
      if (mountedRef.current) failForm(UNREADABLE);
      return;
    }
    if (!mountedRef.current) return;
    if (typeof body?.token !== 'string' || !body.token) {
      failForm(NO_TOKEN);
      return;
    }
    setCopyHint('');
    setIssuedToken({
      principalId: typeof body.principal?.id === 'string' ? body.principal.id : null,
      token: body.token,
      agentId: payload.agent_id,
      sessionId: payload.session_id,
      copied: false,
    });
    setSaid(TOKEN_READY);
    setAgentId('');
    setNotice(`Issued token for ${payload.agent_id}.`);
  };

  const issue = async (e: FormEvent) => {
    e.preventDefault();
    // A shown token stays until it is dismissed.
    if (issuedToken || issuingRef.current) return;
    setFormError('');
    setNotice('');
    setSaid('');

    if (!showManualInput && (sessionChoice === '' || chatMissing)) {
      failForm(chatMissing ? CHAT_MISSING : 'Choose a chat.');
      return;
    }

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
      failForm(built.error);
      return;
    }

    issuingRef.current = true;
    setIssuing(true);
    try {
      await send(built.payload);
      // Also after a refusal or a lost answer: the list shows what was made.
      if (mountedRef.current) await load();
    } finally {
      issuingRef.current = false;
      if (mountedRef.current) {
        setIssuing(false);
      }
    }
  };

  const copyToken = async () => {
    if (!issuedToken) return;
    const { token } = issuedToken;
    setCopyHint('');
    setSaid('');
    const mark = (copied: boolean) => setIssuedToken((t) => (t && t.token === token ? { ...t, copied } : t));
    try {
      // Throws as well where there is no clipboard at all.
      await navigator.clipboard.writeText(token);
      if (mountedRef.current) {
        mark(true);
        setSaid('Copied');
      }
    } catch {
      if (mountedRef.current) {
        mark(false);
        setCopyHint(NO_CLIPBOARD);
        setSaid(NO_CLIPBOARD);
      }
    }
  };

  const dismissToken = () => {
    setIssuedToken(null);
    setCopyHint('');
    setSaid('');
  };

  const run = async (what: () => Promise<Response>, done: string, confirmed?: () => void, noAnswer?: string) => {
    setBusy(true);
    setError('');
    setNotice('');
    setSaid('');
    try {
      const res = await what();
      if (!res.ok) {
        const text = await errorText(res);
        setError(text);
        setSaid(text);
      } else {
        confirmed?.();
        setNotice(done);
        setSaid(done);
      }
    } catch (e) {
      const text = noAnswer ?? (e instanceof Error ? e.message : String(e));
      setError(text);
      setSaid(text);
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

  // Two copies under one name are told apart by their branch.
  const copyName = (w: Worktree) => {
    const mine = name(w.principal_id);
    return live.filter((x) => name(x.principal_id) === mine).length > 1 ? `${mine} on ${w.branch}` : mine;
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
      // The shown token goes only once TOOL has confirmed it no longer works.
      () => setIssuedToken((t) => (t && t.principalId === a.id ? null : t)),
      REVOKE_NO_ANSWER,
    );

  // A count only of a list that was read; 0 would read as "there are none".
  const counted = (n: number) => (listState === 'ready' ? n : listState === 'loading' ? '…' : 'not known');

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
        <h3 className="card-title">Agent copies of the workspace ({counted(live.length)})</h3>
        <button
          className="btn sm"
          onClick={() => {
            setSaid('');
            // A list that could not be read is being read again.
            setListState((s) => (s === 'failed' ? 'loading' : s));
            setChatsState((s) => (s === 'failed' ? 'loading' : s));
            void load();
          }}
          disabled={busy || issuing}
        >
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
      <div role="status" style={HEARD_ONLY}>
        {said}
      </div>
      {loadError && <div style={{ color: 'var(--danger-text, #b42318)' }}>{loadError}</div>}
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
        <div style={{ display: 'grid', gap: 8, alignItems: 'start', gridTemplateColumns: 'repeat(auto-fit, minmax(220px, 1fr))' }}>
          <label style={{ display: 'grid', gap: 4, fontSize: 13 }}>
            <span>Agent name</span>
            <input
              type="text"
              style={FIELD}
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
              style={FIELD}
              value={showManualInput ? MANUAL_SESSION_VALUE : sessionChoice}
              onChange={(e) => setSessionChoice(e.target.value)}
            >
              <option value="">Choose a chat</option>
              {sessions.map((s) => (
                <option key={s.id} value={s.id}>
                  {s.title ? `${s.title} (${s.id.slice(0, 8)})` : s.id}
                </option>
              ))}
              {chatMissing && <option value={sessionChoice}>Chat {sessionChoice} (no longer in the list)</option>}
              <option value={MANUAL_SESSION_VALUE}>Enter session ID manually</option>
            </select>
            {chatsNote && <span style={{ fontSize: 12 }}>{chatsNote}</span>}
            {chatMissing && chatsState !== 'loading' && (
              <span style={{ fontSize: 12, color: 'var(--warn-text, #b54708)' }}>{CHAT_MISSING}</span>
            )}
          </label>

          {showManualInput && (
            <label style={{ display: 'grid', gap: 4, fontSize: 13 }}>
              <span>Session ID</span>
              <input
                type="text"
                style={FIELD}
                value={manualSessionId}
                onChange={(e) => {
                  // Once typed in, the input stays chosen when the chats arrive.
                  setSessionChoice(MANUAL_SESSION_VALUE);
                  setManualSessionId(e.target.value);
                }}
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

        <div style={{ display: 'grid', gap: 8, alignItems: 'start', gridTemplateColumns: 'repeat(auto-fit, minmax(170px, 1fr))' }}>
          <label style={{ display: 'grid', gap: 4, fontSize: 13 }}>
            <span>Sandbox limit</span>
            <select style={FIELD} value={sandboxMode} onChange={(e) => setSandboxMode(e.target.value)}>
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
              style={FIELD}
              value={ttlMinutes}
              onChange={(e) => setTtlMinutes(e.target.value)}
              placeholder={String(AGENT_DEFAULT_TTL_MINUTES)}
            />
            <span style={{ fontSize: 12 }}>Left empty: {AGENT_DEFAULT_TTL_MINUTES} minutes.</span>
          </label>

          <label style={{ display: 'grid', gap: 4, fontSize: 13 }}>
            <span>Call limit (optional)</span>
            <input
              type="number"
              min={1}
              step={1}
              style={FIELD}
              value={maxCalls}
              onChange={(e) => setMaxCalls(e.target.value)}
              placeholder="No limit"
            />
            <span style={{ fontSize: 12 }}>
              Counts tool calls, sandboxed commands and outside API calls, its helpers' calls included. Inbox cards,
              memory notes, device reservations and making helpers are not counted.
            </span>
          </label>

          <label style={{ display: 'grid', gap: 4, fontSize: 13 }}>
            <span>Helper depth (0–{MAX_DELEGATION_DEPTH})</span>
            <input
              type="number"
              min={0}
              max={MAX_DELEGATION_DEPTH}
              step={1}
              style={FIELD}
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

        {showDepthNote && (
          <div style={{ fontSize: 12, color: 'var(--warn-text, #b54708)' }}>
            Note: "Create helper tokens" is checked, but helper depth is 0, so this agent cannot make helpers. Raise the
            depth to allow it.
          </div>
        )}

        {formError && <div style={{ fontSize: 13, color: 'var(--danger-text, #b42318)' }}>{formError}</div>}

        {issuedToken && (
          <div id="agent-token-blocked" style={{ fontSize: 12 }}>
            To issue another token, first copy the one shown below and press Dismiss. It is shown only once.
          </div>
        )}
        {issuing && !issuedToken && (
          <div style={{ fontSize: 12 }}>
            If you leave this page now, the token may still be made. It is then in the list here; revoke it, since it
            cannot be shown again.
          </div>
        )}

        <div className="control-group">
          <button
            className="btn sm"
            type="submit"
            disabled={issuing || busy || issuedToken !== null}
            aria-describedby={issuedToken ? 'agent-token-blocked' : undefined}
          >
            {issuing ? 'Issuing…' : 'Issue agent token'}
          </button>
        </div>
      </form>

      {issuedToken && (
        // Not a live region: the token is not to be read out on its own.
        <div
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
              {issuedToken.copied ? 'Copied' : 'Copy'}
            </button>
            <button className="btn sm" type="button" onClick={dismissToken}>
              Dismiss
            </button>
          </div>
        </div>
      )}

      {agents.length === 0 && (
        <p>
          {listState === 'loading' && 'Reading the list of agent tokens…'}
          {listState === 'failed' && 'Could not read the list of agent tokens, so it is not known whether any are active.'}
          {listState === 'ready' && 'No active agent tokens yet. Issue one above to get started.'}
        </p>
      )}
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
            {w && <AgentApply key={w.task_id} taskId={w.task_id} name={copyName(w)} />}
          </div>
        );
      })}
      {listState === 'ready' && endedNotShown !== 0 && (
        <p style={{ fontSize: 12 }}>
          Every agent token that still works is shown here.{' '}
          {endedNotShown === null
            ? 'TOOL could not tell how many ended ones are not shown.'
            : `Older ended tokens, sign-ins and phones that TOOL's list leaves out: ${endedNotShown}.`}
        </p>
      )}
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
            {/* A finished agent's copy can still be applied. */}
            <AgentApply taskId={w.task_id} name={copyName(w)} />
          </div>
        ))}

      <h4>Devices in use ({counted(claims.length)})</h4>
      <p style={{ marginTop: 0, fontSize: 12 }}>
        Agents can reserve a device (for example a GPU) so they do not use it at the same time. This is a polite
        agreement between agents, not a lock: a program that does not ask is not stopped.
      </p>
      {claims.map((c) => (
        <div key={c.device_id}>
          {c.device_id} — {name(c.principal_id)} · until {new Date(c.expires_at * 1000).toLocaleTimeString()}
        </div>
      ))}

      <AgentTeamMessages sessions={sessions} chats={chatsState} />
      <AgentFileClaims />
    </div>
  );
}
