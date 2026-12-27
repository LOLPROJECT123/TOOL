import { useEffect, useRef, useState } from 'react';
import { lists, readNote, useRead } from './readOrSay';

export function FleetAndServicesView() {
  return (
    <div className="content-scroll">
      <div className="container-wide">
        <div className="card">
          <p>No other computer is linked. TOOL can&apos;t link to your other computers yet.</p>
          <p className="muted">Paired phones are listed in the Terminal tab, under Needs you; you can remove one there.</p>
        </div>
      </div>
    </div>
  );
}

export function BlackboardAndOfflineView() {
  const [editContent, setEditContent] = useState('');
  const [preflight, setPreflight] = useState<Record<string, unknown> | null>(null);

  const board = useRead<Array<Record<string, unknown>>>('/api/blackboard', Array.isArray);
  const offline = useRead<{ outbox: Array<Record<string, unknown>> }>('/api/offline/outbox', (body) => lists(body, 'outbox'));
  const load = () => {
    void board.again();
    void offline.again();
  };

  const [adding, setAdding] = useState(false);
  const [notAdded, setNotAdded] = useState('');
  // Held from the press to the answer, so a second press does not add it twice.
  const inFlight = useRef(false);

  // The person at this page wrote it: no model, and no cost to report.
  const addEdit = async () => {
    if (inFlight.current) return;
    inFlight.current = true;
    setAdding(true);
    setNotAdded('');
    const text = editContent;
    try {
      const res = await fetch('/api/blackboard/board_main/edit', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          actor_kind: 'human',
          actor_name: 'Owner',
          append_or_replace: 'append',
          content: text,
        }),
      });
      // Only what was added leaves the box: more may have been typed since.
      if (res.ok) setEditContent((now) => (now === text ? '' : now));
      else {
        const said = (await res.json().catch(() => null))?.error;
        setNotAdded(`Not added. ${typeof said === 'string' ? said : `The gateway answered ${res.status}.`}`);
      }
    } catch {
      setNotAdded('Could not confirm that it was added: look at the board before adding it again.');
    }
    inFlight.current = false;
    setAdding(false);
    load();
  };

  const runPreflight = async () => {
    const res = await fetch('/api/offline/preflight', { method: 'POST' });
    if (res.ok) setPreflight(await res.json());
    load();
  };

  const queueOffline = async () => {
    await fetch('/api/offline/outbox', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        idempotency_key: 'flight_demo_001',
        operation: 'send_message',
        payload: 'Test entry for the outbox',
      }),
    });
    load();
  };

  const reconnectFlush = async () => {
    await fetch('/api/offline/reconnect', { method: 'POST' });
    load();
  };

  const doc = board.data?.[0];
  const history = (doc?.history as Array<Record<string, unknown>>) ?? [];
  const outbox = offline.data?.outbox ?? [];

  return (
    <div className="content-scroll">
      <div className="container-wide">
        <div className="grid-2">
          <div className="card">
            <div className="card-header">
              <h3 className="card-title">Blackboard (Doc / Diagram / IDE — Phase 7)</h3>
              <button className="btn sm primary" onClick={addEdit} disabled={adding || !editContent.trim()}>
                Add to the board
              </button>
            </div>
            <div className="input-row" style={{ marginBottom: 10 }}>
              <input className="text-input mono" aria-label="Text to add to the board" placeholder="Text to add to the board" value={editContent} onChange={(e) => setEditContent(e.target.value)} />
            </div>
            {notAdded && <p role="alert">{notAdded}</p>}
            {readNote([['the board', board]], Boolean(board.data))}
            {!board.data && <p>{board.problem ? 'What is on the board is not known.' : 'Reading the board…'}</p>}
            {doc && !doc.content && history.length === 0 && <p>The board is empty.</p>}
            {doc && (Boolean(doc.content) || history.length > 0) && (
              <>
                <pre className="mono" style={{ padding: 10, borderRadius: 8, background: 'var(--bg-surface-subtle)', whiteSpace: 'pre-wrap' }}>
                  {String(doc.content)}
                </pre>
                <div className="section-label" style={{ paddingLeft: 0 }}>Version History (Per-Human / Per-Agent Attribution)</div>
                {history.map((h, i) => (
                  <div className="kv-row" key={i}>
                    <span>v{String(h.version)} · {String(h.actor_name)} ({String(h.actor_kind)})</span>
                    <span className="kv-val">
                      {typeof h.model_id === 'string' ? h.model_id : h.actor_kind === 'human' ? 'human' : 'model not known'} ·{' '}
                      {typeof h.est_cost_usd === 'number' ? `$${h.est_cost_usd.toFixed(4)}` : 'cost not known'}
                    </span>
                  </div>
                ))}
              </>
            )}
          </div>

          <div className="card">
            <div className="card-header">
              <h3 className="card-title">Idempotent Outbox (Phase 8)</h3>
              <div className="control-group">
                <button className="btn sm" onClick={runPreflight}>1-Tap Pre-Flight</button>
                <button className="btn sm" onClick={queueOffline}>Queue test item</button>
                <button className="btn sm primary" onClick={reconnectFlush}>Reconnect Flush</button>
              </div>
            </div>
            {preflight && (
              <div className="badge local" style={{ marginBottom: 10 }}>
                Pre-Flight ran · {String(preflight.cached_sessions_count)} chats counted
              </div>
            )}
            {readNote([['the outbox', offline]], Boolean(offline.data))}
            <table className="data-table">
              <thead>
                <tr><th>Idempotency Key</th><th>State</th><th>Executions</th></tr>
              </thead>
              <tbody>
                {!offline.data ? (
                  <tr><td colSpan={3}>{offline.problem ? 'What is in the outbox is not known.' : 'Reading the outbox…'}</td></tr>
                ) : outbox.length === 0 ? (
                  <tr><td colSpan={3} style={{ color: 'var(--text-muted)' }}>Outbox empty. Click &quot;Queue test item&quot; then &quot;Reconnect Flush&quot; to test exactly-once replay. Nothing is sent.</td></tr>
                ) : (
                  outbox.map((item, i) => (
                    <tr key={i}>
                      <td className="mono">{String(item.idempotency_key)}</td>
                      <td><span className={`badge ${item.state === 'executed' ? 'local' : 'warn'}`}>{String(item.state)}</span></td>
                      <td className="mono">{String(item.executions)}</td>
                    </tr>
                  ))
                )}
              </tbody>
            </table>
          </div>
        </div>
      </div>
    </div>
  );
}

export function PackagesAndAuditView() {
  const [audit, setAudit] = useState<Record<string, unknown> | null>(null);
  const [auditError, setAuditError] = useState('');

  useEffect(() => {
    fetch('/api/hardening/audit')
      .then((r) => {
        if (!r.ok) throw new Error(String(r.status));
        return r.json();
      })
      .then(setAudit)
      .catch(() => setAuditError('The security audit could not be loaded.'));
  }, []);

  const checks = (audit?.checks as Array<Record<string, unknown>>) ?? [];
  const failed = checks.some((c) => c.status === 'failed');
  // The total is never taken on its own: every row has to say it passed too.
  const allPassed = audit?.passed === true && checks.length > 0 && checks.every((c) => c.status === 'passed');

  return (
    <div className="content-scroll">
      <div className="container-wide">
        <div className="card">
          <div className="card-header">
            <h3 className="card-title">Security Audit Command</h3>
            <span className={`badge ${allPassed ? 'local' : 'warn'}`}>
              {allPassed ? 'ALL CHECKS PASSED' : failed ? 'A CHECK FAILED' : 'NOT ALL CHECKED'}
            </span>
          </div>
          {auditError && <p role="alert">{auditError}</p>}
          {checks.map((c, i) => (
            <div className="kv-row" key={i} style={{ padding: '6px 0', gap: 8 }}>
              <span>
                {String(c.check)}
                <span style={{ display: 'block', fontSize: 12, color: 'var(--text-muted)' }}>{String(c.detail)}</span>
              </span>
              <span className={`badge ${c.status === 'passed' ? 'local' : 'warn'}`}>
                {c.status === 'passed' ? 'PASS' : c.status === 'failed' ? 'FAIL' : 'Not checked'}
              </span>
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}
