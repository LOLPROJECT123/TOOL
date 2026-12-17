import { useEffect, useState } from 'react';

export function FleetAndServicesView() {
  const [data, setData] = useState<Record<string, unknown> | null>(null);
  const [statusMsg, setStatusMsg] = useState<string | null>(null);

  const load = () => {
    fetch('/api/fleet/overview')
      .then((r) => r.json())
      .then(setData)
      .catch(() => {});
  };
  useEffect(() => {
    load();
  }, []);

  const pairPhone = async () => {
    const res = await fetch('/api/fleet/pair', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ name: 'iPhone Companion', os: 'ios', scopes: ['chat', 'approve', 'screen'] }),
    });
    if (res.ok) {
      setStatusMsg('Paired new companion device with Ed25519 fingerprint.');
      load();
    }
  };

  const triggerBorrow = async (approved: boolean) => {
    const res = await fetch('/api/fleet/borrow', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        requester_device: 'Primary Host',
        target_node_id: 'node_mac_bridge',
        model_id: 'qwen3-4b-local',
        privacy_class: 'local_only',
        owner_explicit_approval: approved,
      }),
    });
    const out = await res.json();
    setStatusMsg(`${out.status}: ${out.reason}`);
    load();
  };

  const reclaim = async () => {
    const res = await fetch('/api/fleet/reclaim/node_mac_bridge', { method: 'POST' });
    const out = await res.json();
    setStatusMsg(out.message || 'Reclaimed');
    load();
  };

  const killSwitch = async () => {
    const res = await fetch('/api/fleet/kill-switch', { method: 'POST' });
    const out = await res.json();
    setStatusMsg(out.message);
    load();
  };

  if (!data) return <div className="content-scroll"><div className="card">Loading Fleet &amp; Services…</div></div>;
  const transports = (data.transports as Array<Record<string, unknown>>) ?? [];
  const nodes = (data.nodes as Array<Record<string, unknown>>) ?? [];
  const services = (data.services as Array<Record<string, unknown>>) ?? [];
  const devices = (data.devices as Array<Record<string, unknown>>) ?? [];

  return (
    <div className="content-scroll">
      <div className="container-wide">
        <section className="summary-banner">
          <div>
            <h2>Remote Transport, Unbounded Fleet Compute &amp; Personal Cloud Services</h2>
            <p>
              Local-first transport choice (LAN/mDNS default, Headscale, plain WireGuard, optional Tailscale) with app-level QR pairing, permission-gated idle compute borrowing, instant owner reclaim, and Jellyfin/Plex/Home Assistant services.
            </p>
          </div>
          <div className="control-group">
            <button className="btn sm primary" onClick={pairPhone}>+ Pair Phone (QR)</button>
            <button className="btn sm" onClick={killSwitch}>Kill Switch</button>
          </div>
        </section>

        {statusMsg && <div className="badge local" style={{ marginBottom: 14 }}>{statusMsg}</div>}

        <div className="grid-2">
          <div className="card">
            <div className="card-header">
              <h3 className="card-title">Transport Choices (No Hard Tailscale Lock-in)</h3>
              <span className="badge local">Mode 1</span>
            </div>
            {transports.map((t, i) => (
              <div key={i} style={{ padding: '8px 0', borderBottom: '1px solid var(--border)' }}>
                <div style={{ display: 'flex', justifyContent: 'space-between' }}>
                  <strong style={{ fontSize: 13.5 }}>{String(t.name)}</strong>
                  <span className={`badge ${t.default_recommended ? 'local' : ''}`}>{String(t.residency)}</span>
                </div>
                <div style={{ fontSize: 12.5, color: 'var(--text-secondary)', marginTop: 2 }}>{String(t.notes)}</div>
              </div>
            ))}
          </div>

          <div className="card">
            <div className="card-header">
              <h3 className="card-title">Fleet Nodes &amp; Idle Compute Borrowing</h3>
              <div className="control-group">
                <button className="btn sm" onClick={() => triggerBorrow(false)}>Borrow (No Auth → Deny)</button>
                <button className="btn sm primary" onClick={() => triggerBorrow(true)}>Borrow (Approved)</button>
                <button className="btn sm" onClick={reclaim}>Owner Reclaim</button>
              </div>
            </div>
            <table className="data-table">
              <thead>
                <tr><th>Node</th><th>OS / Backend</th><th>Idle</th><th>Borrowed Job</th></tr>
              </thead>
              <tbody>
                {nodes.map((n, i) => (
                  <tr key={i}>
                    <td>{String(n.name)}</td>
                    <td className="mono">{String(n.os)} · {String(n.backend)}</td>
                    <td><span className={`badge ${n.idle ? 'local' : ''}`}>{n.idle ? 'Idle' : 'Active'}</span></td>
                    <td className="mono">{String(n.current_borrowed_job ?? 'None')}</td>
                  </tr>
                ))}
              </tbody>
            </table>
            <div style={{ marginTop: 10, fontSize: 12.5, color: 'var(--text-muted)' }}>
              Paired devices: {devices.filter((d) => !d.revoked).length} active / {devices.length} total.
            </div>
          </div>
        </div>

        <div className="card">
          <div className="card-header">
            <h3 className="card-title">Personal Cloud Services (Jellyfin $0 Default, Plex Appendix A, Home Assistant, Immich, Pi-hole)</h3>
          </div>
          <table className="data-table">
            <thead>
              <tr><th>Service</th><th>Category</th><th>LAN URL</th><th>Notes</th></tr>
            </thead>
            <tbody>
              {services.map((s, i) => (
                <tr key={i}>
                  <td><strong>{String(s.name)}</strong></td>
                  <td><span className="badge">{String(s.category)}</span></td>
                  <td className="mono">{String(s.url_lan)}</td>
                  <td style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>{String(s.note)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  );
}

export function AgentsAndMessagingView() {
  const [agentsData, setAgentsData] = useState<Record<string, unknown> | null>(null);
  const [channels, setChannels] = useState<Array<Record<string, unknown>>>([]);
  const [playbookOut, setPlaybookOut] = useState<Record<string, unknown> | null>(null);
  const [msgText, setMsgText] = useState('@coder run unit tests');
  const [msgOut, setMsgOut] = useState<Record<string, unknown> | null>(null);

  const load = () => {
    fetch('/api/agents/overview').then((r) => r.json()).then(setAgentsData).catch(() => {});
    fetch('/api/messaging/channels').then((r) => r.json()).then(setChannels).catch(() => {});
  };
  useEffect(() => {
    load();
  }, []);

  const runPlaybook = async (playbook_id: string, target: string) => {
    const res = await fetch('/api/agents/playbooks/run', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ playbook_id, target, auto_submit_requested: true }),
    });
    if (res.ok) {
      setPlaybookOut(await res.json());
      load();
    }
  };

  const sendFlightText = async (override?: string) => {
    const res = await fetch('/api/messaging/inbound', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        channel: 'imessage',
        message_id: `ui_${Date.now()}`,
        sender_id: 'owner_phone',
        is_group: false,
        text: override ?? msgText,
      }),
    });
    if (res.ok) setMsgOut(await res.json());
  };

  const roster = (agentsData?.roster as Array<Record<string, unknown>>) ?? [];

  return (
    <div className="content-scroll">
      <div className="container-wide">
        <div className="grid-2">
          <div className="card">
            <div className="card-header">
              <h3 className="card-title">Agent Roster &amp; Guarded Playbooks (Phase 5)</h3>
              <div className="control-group">
                <button className="btn sm primary" onClick={() => runPlaybook('job_apply', 'Staff Rust Engineer')}>
                  Run Job Draft
                </button>
                <button className="btn sm" onClick={() => runPlaybook('message_respond', 'Recruiter Alex')}>
                  Draft Reply
                </button>
              </div>
            </div>
            {roster.map((a, i) => (
              <div key={i} style={{ padding: '8px 0', borderBottom: '1px solid var(--border)' }}>
                <div style={{ display: 'flex', justifyContent: 'space-between' }}>
                  <strong>{String(a.name)}</strong>
                  <span className="badge local">{String(a.model_id)} · {String(a.fleet_device)}</span>
                </div>
                <div style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>{String(a.current_task)}</div>
              </div>
            ))}
            {playbookOut && (
              <div style={{ marginTop: 12, padding: 10, borderRadius: 8, background: 'var(--bg-surface-subtle)' }}>
                <div className="control-group" style={{ marginBottom: 6 }}>
                  <span className="badge warn">{String(playbookOut.status)}</span>
                  <span className="mono">external_sent={String(playbookOut.external_action_executed)}</span>
                </div>
                <pre className="mono" style={{ margin: 0, whiteSpace: 'pre-wrap' }}>
                  {String(playbookOut.draft_artifact)}
                </pre>
              </div>
            )}
          </div>

          <div className="card">
            <div className="card-header">
              <h3 className="card-title">In-Flight Messaging Mode 2 &amp; Group Chats (Phase 6)</h3>
              <span className="badge local">iMessage / WhatsApp / Messenger</span>
            </div>
            <div className="input-row" style={{ marginBottom: 10 }}>
              <input className="text-input mono" value={msgText} onChange={(e) => setMsgText(e.target.value)} />
              <button className="btn sm primary" onClick={() => sendFlightText()}>Send Text</button>
              <button className="btn sm" onClick={() => sendFlightText('yes')}>Test Bare &quot;yes&quot;</button>
            </div>
            {msgOut && (
              <div style={{ padding: 10, borderRadius: 8, background: 'var(--bg-surface-subtle)', marginBottom: 12 }}>
                <div className="mono" style={{ fontSize: 12 }}>
                  accepted={String(msgOut.accepted)} · agent={String(msgOut.routed_agent)}
                </div>
                <div style={{ fontSize: 13, marginTop: 4 }}>{String(msgOut.reply_text)}</div>
              </div>
            )}
            {channels.map((c, i) => (
              <div key={i} style={{ padding: '6px 0', borderBottom: '1px solid var(--border)', fontSize: 12.5 }}>
                <div style={{ display: 'flex', justifyContent: 'space-between' }}>
                  <strong>{String(c.name)}</strong>
                  <span className={`badge ${c.recurring_cost_flagged ? 'warn' : 'local'}`}>
                    {c.recurring_cost_flagged ? 'Non-local / Paid line' : 'Local $0'}
                  </span>
                </div>
                <div style={{ color: 'var(--text-muted)' }}>{String(c.host_requirement)}</div>
              </div>
            ))}
          </div>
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
