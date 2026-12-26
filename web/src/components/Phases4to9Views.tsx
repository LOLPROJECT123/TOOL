import { useEffect, useState } from 'react';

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
  const [docs, setDocs] = useState<Array<Record<string, unknown>>>([]);
  const [editContent, setEditContent] = useState('```mermaid\nflowchart LR\n  User --> Harnessd --> LocalModel\n```');
  const [offlineData, setOfflineData] = useState<Record<string, unknown> | null>(null);
  const [preflight, setPreflight] = useState<Record<string, unknown> | null>(null);

  const load = () => {
    fetch('/api/blackboard').then((r) => r.json()).then(setDocs).catch(() => {});
    fetch('/api/offline/outbox').then((r) => r.json()).then(setOfflineData).catch(() => {});
  };
  useEffect(() => {
    load();
  }, []);

  const addAgentEdit = async () => {
    await fetch('/api/blackboard/board_main/edit', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        actor_kind: 'agent',
        actor_name: 'Architect Agent',
        model_id: 'claude-sonnet-4-20250514',
        est_cost_usd: 0.0012,
        mode: 'diagram',
        append_or_replace: 'append',
        content: editContent,
      }),
    });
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

  const doc = docs[0];
  const history = (doc?.history as Array<Record<string, unknown>>) ?? [];
  const outbox = (offlineData?.outbox as Array<Record<string, unknown>>) ?? [];

  return (
    <div className="content-scroll">
      <div className="container-wide">
        <div className="grid-2">
          <div className="card">
            <div className="card-header">
              <h3 className="card-title">Blackboard (Doc / Diagram / IDE — Phase 7)</h3>
              <button className="btn sm primary" onClick={addAgentEdit}>
                + Co-Edit as Agent (Attributed)
              </button>
            </div>
            <div className="input-row" style={{ marginBottom: 10 }}>
              <input className="text-input mono" value={editContent} onChange={(e) => setEditContent(e.target.value)} />
            </div>
            {doc && (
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
            <table className="data-table">
              <thead>
                <tr><th>Idempotency Key</th><th>State</th><th>Executions</th></tr>
              </thead>
              <tbody>
                {outbox.length === 0 ? (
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
