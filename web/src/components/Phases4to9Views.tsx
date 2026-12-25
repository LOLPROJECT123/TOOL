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
        payload: 'Queued while in airplane mode — execute exactly once on reconnect',
        set_airplane_mode: true,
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
                    <span className="kv-val">{String(h.model_id ?? 'human')} · ${Number(h.est_cost_usd ?? 0).toFixed(4)}</span>
                  </div>
                ))}
              </>
            )}
          </div>

          <div className="card">
            <div className="card-header">
              <h3 className="card-title">Offline Mode 3 &amp; Idempotent Outbox (Phase 8)</h3>
              <div className="control-group">
                <button className="btn sm" onClick={runPreflight}>1-Tap Pre-Flight</button>
                <button className="btn sm" onClick={queueOffline}>Queue Offline</button>
                <button className="btn sm primary" onClick={reconnectFlush}>Reconnect Flush</button>
              </div>
            </div>
            {preflight && (
              <div className="badge local" style={{ marginBottom: 10 }}>
                Pre-Flight Ready · {String(preflight.cached_sessions_count)} cached ({String(preflight.cached_size_mb)} MB) · {String(preflight.offline_fallback_label)}
              </div>
            )}
            <table className="data-table">
              <thead>
                <tr><th>Idempotency Key</th><th>State</th><th>Executions</th></tr>
              </thead>
              <tbody>
                {outbox.length === 0 ? (
                  <tr><td colSpan={3} style={{ color: 'var(--text-muted)' }}>Outbox empty. Click &quot;Queue Offline&quot; then &quot;Reconnect Flush&quot; to test exactly-once replay.</td></tr>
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
  const [pkgs, setPkgs] = useState<Array<Record<string, unknown>>>([]);
  const [audit, setAudit] = useState<Record<string, unknown> | null>(null);

  useEffect(() => {
    fetch('/api/packages').then((r) => r.json()).then(setPkgs).catch(() => {});
    fetch('/api/hardening/audit').then((r) => r.json()).then(setAudit).catch(() => {});
  }, []);

  const checks = (audit?.checks as Array<Record<string, unknown>>) ?? [];
  const matrix = (audit?.platform_matrix as Array<Record<string, unknown>>) ?? [];

  return (
    <div className="content-scroll">
      <div className="container-wide">
        <div className="card" style={{ marginBottom: 20 }}>
          <div className="card-header">
            <h3 className="card-title">Modular Tool Packages — Code &amp; Weights License Gate (Phase 9)</h3>
            <span className="badge local">Apache-2.0 / MIT Allowlist</span>
          </div>
          <table className="data-table">
            <thead>
              <tr><th>Package</th><th>Category</th><th>Code / Weights License</th><th>Status</th></tr>
            </thead>
            <tbody>
              {pkgs.map((p, i) => (
                <tr key={i}>
                  <td><strong>{String(p.name)}</strong><div style={{ fontSize: 12, color: 'var(--text-muted)' }}>{String(p.notes)}</div></td>
                  <td><span className="badge">{String(p.category)}</span></td>
                  <td className="mono">{String(p.code_license)} / {String(p.weights_license)}</td>
                  <td><span className={`badge ${p.license_approved ? 'local' : 'warn'}`}>{String(p.status)}</span></td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>

        <div className="grid-2">
          <div className="card">
            <div className="card-header">
              <h3 className="card-title">Security Audit Command</h3>
              <span className={`badge ${audit?.passed ? 'local' : 'warn'}`}>{audit?.passed ? 'ALL CHECKS PASSED' : 'REVIEW'}</span>
            </div>
            {checks.map((c, i) => (
              <div className="kv-row" key={i} style={{ padding: '6px 0' }}>
                <span>{String(c.check)}</span>
                <span className={`badge ${c.passed ? 'local' : 'warn'}`}>{c.passed ? 'PASS' : 'FAIL'}</span>
              </div>
            ))}
          </div>

          <div className="card">
            <div className="card-header">
              <h3 className="card-title">6-Platform Parity Matrix (No Silent Mobile Drops)</h3>
            </div>
            <table className="data-table">
              <thead>
                <tr><th>Platform</th><th>Role</th><th>Fallback / Notes</th></tr>
              </thead>
              <tbody>
                {matrix.map((m, i) => (
                  <tr key={i}>
                    <td><strong>{String(m.platform)}</strong></td>
                    <td className="mono">{String(m.role)}</td>
                    <td style={{ fontSize: 12, color: 'var(--text-secondary)' }}>{String(m.mobile_or_platform_fallback)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      </div>
    </div>
  );
}
