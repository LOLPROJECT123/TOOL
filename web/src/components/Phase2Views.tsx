import { useRef, useState } from 'react';
import { OFFERED, ONLY_HERE, choiceName, levelName, type Level } from './privacyLevel';
import { BOT_STOP_FAILED, isStoppedReply, Run, TEAM_LOST, TEAM_STOPPED } from '../stops';
import { StrategistRunCard } from './StrategistRunCard';

interface RouteDecision {
  id: string;
  task_type: string;
  mode: string;
  privacy_class: string;
  chosen_provider: string;
  chosen_model: string;
  tier: string;
  strategy: string;
  est_cost_usd: number;
  est_tokens: number;
  escalation_path: string[];
  speculative_gate: { enabled: boolean; mode: string; reason: string };
  reason: string;
  /** What picked the task type: step_role, keywords or decision_lane (#28). */
  classified_by?: string;
}

const CLASSIFIED_BY: Record<string, string> = {
  step_role: 'the step role you gave',
  keywords: 'built-in word rules',
  decision_lane: 'your local decision helper',
};

interface TeamParticipant {
  id: string;
  display_name: string;
  provider: string;
  model_id: string;
  role: string;
  muted: boolean;
}

interface TeamResult {
  id: string;
  task: string;
  strategy: string;
  privacy_class: string;
  status: string;
  admission: {
    admitted: boolean;
    action: string;
    est_team_memory_gb: number;
    est_token_multiplier_vs_solo: number;
    note: string;
  };
  turns: Array<{
    seq: number;
    round: string;
    display_name: string;
    role: string;
    provider: string;
    model_id: string;
    residency: string;
    content: string;
    tokens_in: number;
    tokens_out: number;
    cost_usd: number;
  }>;
  decision_log: Array<{
    id: string;
    question: string;
    options: string[];
    chosen: string;
    rationale: string;
    dissent: string[];
    decided_by: string;
  }>;
  final_answer: string;
  total_tokens: number;
  total_cost_usd: number;
  matched_solo_baseline_tokens: number;
  token_multiplier_vs_solo: number;
}

export function TeamsAndRouterView() {
  // Auto-Router state
  const [routePrompt, setRoutePrompt] = useState(
    'Design a system architecture and migration strategy for our multi-region SQLite sync.'
  );
  const [routeMode, setRouteMode] = useState('Auto');
  const [routePrivacy, setRoutePrivacy] = useState<Level>('local_only');
  const [routeDecision, setRouteDecision] = useState<RouteDecision | null>(null);
  const [routing, setRouting] = useState(false);

  // Cross-provider team builder state
  const [teamTask, setTeamTask] = useState(
    'Design a rate-limited cache with deterministic eviction and privacy receipts.'
  );
  const [teamStrategy, setTeamStrategy] = useState('proposer_critic_revise');
  const [teamPrivacy, setTeamPrivacy] = useState<Level>('local_only');
  const [steering, setSteering] = useState('');
  const [participants, setParticipants] = useState<TeamParticipant[]>([
    {
      id: 'p_local_impl',
      display_name: 'Local Qwen3-4B',
      provider: 'local_builtin',
      model_id: 'qwen3-4b-local',
      role: 'implementer',
      muted: false,
    },
    {
      id: 'p_claude_critic',
      display_name: 'Claude Sonnet',
      provider: 'claude',
      model_id: 'claude-sonnet-4-20250514',
      role: 'critic',
      // Paid: on the team only once the owner unmutes it.
      muted: true,
    },
    {
      id: 'p_gemini_plan',
      display_name: 'Gemini 2.5 Flash',
      provider: 'gemini',
      model_id: 'gemini-3.5-flash-lite',
      role: 'planner',
      muted: true,
    },
  ]);
  const [teamResult, setTeamResult] = useState<TeamResult | null>(null);
  const [teamError, setTeamError] = useState<string | null>(null);
  const [runningTeam, setRunningTeam] = useState(false);
  const [stopping, setStopping] = useState(false);
  // What a Stop did, or why it could not be confirmed.
  const [stopNote, setStopNote] = useState<{ text: string; failed?: boolean } | null>(null);
  // The team run a Stop would end.
  const running = useRef<Run | null>(null);
  const taskRef = useRef<HTMLInputElement>(null);

  const runRouter = async (overridePrompt?: string) => {
    setRouting(true);
    try {
      const p = overridePrompt ?? routePrompt;
      if (overridePrompt) setRoutePrompt(overridePrompt);
      const res = await fetch('/api/router/decide', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          prompt: p,
          mode: routeMode,
          privacy_class: routePrivacy,
        }),
      });
      if (res.ok) setRouteDecision(await res.json());
    } finally {
      setRouting(false);
    }
  };

  const toggleMute = (id: string) => {
    setParticipants((prev) =>
      prev.map((p) => (p.id === id ? { ...p, muted: !p.muted } : p))
    );
  };

  const changeRole = (id: string, role: string) => {
    setParticipants((prev) => prev.map((p) => (p.id === id ? { ...p, role } : p)));
  };

  const addLocalParticipant = () => {
    const idx = participants.length + 1;
    setParticipants((prev) => [
      ...prev,
      {
        id: `p_local_${idx}`,
        display_name: `Local Helper #${idx}`,
        provider: 'local_builtin',
        model_id: 'qwen3-8b-local',
        role: 'verifier',
        muted: false,
      },
    ]);
  };

  // A run needs at least one participant who is not muted.
  const nobody = participants.every((p) => p.muted);
  const paidOnTeam = participants.some((p) => !p.muted && p.provider !== 'local_builtin');

  const release = () => {
    running.current = null;
    setRunningTeam(false);
    setStopping(false);
  };

  const stop = async () => {
    const run = running.current;
    if (!run) return;
    setStopNote(null);
    taskRef.current?.focus();
    const result = await run.stop(() => setStopping(true));
    if (result === null || running.current !== run) return;
    if (result === 'stopped') {
      release();
      setStopNote({ text: TEAM_STOPPED });
      return;
    }
    setStopping(false);
    if (result === 'failed') setStopNote({ text: BOT_STOP_FAILED, failed: true });
  };

  const runTeam = async () => {
    const run = new Run();
    running.current = run;
    setRunningTeam(true);
    setTeamError(null);
    // An earlier result is not shown as if it were this run's.
    setTeamResult(null);
    setStopNote(null);
    try {
      const res = await fetch('/api/teams/run', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', ...run.headers() },
        body: JSON.stringify({
          task: teamTask,
          strategy: teamStrategy,
          privacy_class: teamPrivacy,
          max_budget_usd: 2.0,
          max_rounds: 2,
          participants,
          human_steering: steering.trim() || null,
        }),
      });
      const data = await res.json();
      // Already stopped: nothing that comes now is shown.
      if (run.over) return;
      if (isStoppedReply(res.status, data)) {
        setStopNote({ text: TEAM_STOPPED });
      } else if (!data || (res.ok && !data.admission)) {
        // An answer with nothing in it says no more than a lost one.
        setTeamError(TEAM_LOST);
      } else if (!res.ok) {
        setTeamError(data.error || 'Team run blocked');
      } else {
        setTeamResult(data);
      }
    } catch {
      if (!run.over) setTeamError(TEAM_LOST);
    } finally {
      run.finish();
      if (running.current === run) {
        release();
        // The run is over: "could not confirm the stop" is no longer the news.
        setStopNote((note) => (note?.failed ? null : note));
      }
    }
  };

  return (
    <div className="content-scroll">
      <div className="container-wide">
        <StrategistRunCard />
        <div className="card" style={{ marginBottom: 20 }}>
          <div className="card-header">
            <h2 className="card-title">Auto-Router (Route-First + Cascade-on-Doubt)</h2>
            <div className="control-group">
              <button
                className="btn sm"
                onClick={() => runRouter('Extract invoice_id, date, and total as JSON from this receipt.')}
              >
                Test Extraction (Cheap Tier)
              </button>
              <button
                className="btn sm"
                onClick={() => runRouter('Design a system architecture and migration strategy for our database.')}
              >
                Test Planning (Strong Tier)
              </button>
            </div>
          </div>
          <div className="input-row">
            <input
              id="router-prompt-input"
              className="text-input"
              value={routePrompt}
              onChange={(e) => setRoutePrompt(e.target.value)}
              placeholder="Enter any prompt to inspect task classification, chosen tier, cost, and reason…"
            />
            <select
              className="select-pill"
              value={routeMode}
              onChange={(e) => setRouteMode(e.target.value)}
            >
              <option value="Auto">Auto</option>
              <option value="Low">Low</option>
              <option value="Medium">Medium</option>
              <option value="High">High</option>
              <option value="Max">Max</option>
            </select>
            <select
              className="select-pill"
              value={routePrivacy}
              onChange={(e) => setRoutePrivacy(e.target.value as Level)}
            >
              {OFFERED.map((level) => (
                <option key={level} value={level}>{choiceName(level, 'API Allowed')}</option>
              ))}
            </select>
            <button id="router-decide-btn" className="btn primary" onClick={() => runRouter()} disabled={routing}>
              {routing ? 'Routing…' : 'Explain Route'}
            </button>
          </div>

          {routePrivacy === 'local_only' && <p className="muted-sm">{ONLY_HERE} The lock is in Settings, Privacy.</p>}
          {routeDecision && (
            <div style={{ marginTop: 14, paddingTop: 12, borderTop: '1px solid var(--border)' }}>
              <div className="control-group" style={{ marginBottom: 8 }}>
                <span className="badge local">Task: {routeDecision.task_type}</span>
                <span className="badge">Tier: {routeDecision.tier}</span>
                <span className="badge">
                  Model: {routeDecision.chosen_provider}:{routeDecision.chosen_model}
                </span>
                <span className="badge">Strategy: {routeDecision.strategy}</span>
                <span className="mono">Est. ${routeDecision.est_cost_usd.toFixed(5)}</span>
              </div>
              <p style={{ margin: '0 0 6px', fontSize: 13.5 }}>{routeDecision.reason}</p>
              {routeDecision.classified_by && (
                <p style={{ margin: '0 0 6px', fontSize: 12.5, color: 'var(--text-muted)' }}>
                  Task type picked by {CLASSIFIED_BY[routeDecision.classified_by] || routeDecision.classified_by}.
                </p>
              )}
              <p style={{ margin: 0, fontSize: 12.5, color: 'var(--text-muted)' }}>
                Speculative gate: {routeDecision.speculative_gate.reason} · Escalation path:{' '}
                {routeDecision.escalation_path.join(' -> ')}
              </p>
            </div>
          )}
        </div>

        <div className="card">
          <div className="card-header">
            <h2 className="card-title">Cross-Provider Model Team Builder (Local + Claude + Gemini)</h2>
            <div className="control-group">
              <button className="btn sm" onClick={addLocalParticipant}>
                + Add Local Helper
              </button>
              <select
                className="select-pill"
                value={teamStrategy}
                onChange={(e) => setTeamStrategy(e.target.value)}
              >
                <option value="proposer_critic_revise">Proposer-Critic-Revise (Blind R1)</option>
                <option value="role_specialization">Role Specialization</option>
                <option value="vote">Vote / Self-Consistency</option>
                <option value="verifier_in_the_loop">Verifier-in-the-Loop</option>
                <option value="cascade">Cascade</option>
              </select>
              <select
                className="select-pill"
                value={teamPrivacy}
                onChange={(e) => setTeamPrivacy(e.target.value as Level)}
              >
                {OFFERED.map((level) => (
                  <option key={level} value={level}>{choiceName(level, 'API Allowed (Mixed Team)')}</option>
                ))}
              </select>
            </div>
          </div>

          {teamPrivacy === 'local_only' && <p className="muted-sm">{ONLY_HERE} The lock is in Settings, Privacy.</p>}
          <div className="input-row" style={{ marginBottom: 10 }}>
            <input
              ref={taskRef}
              id="team-task-input"
              className="text-input"
              value={teamTask}
              onChange={(e) => setTeamTask(e.target.value)}
              placeholder="Project task for the team…"
            />
            <input
              className="text-input"
              style={{ maxWidth: 260 }}
              value={steering}
              onChange={(e) => setSteering(e.target.value)}
              placeholder="Optional human steer/constraint…"
            />
            {runningTeam ? (
              <button
                key="stop"
                type="button"
                className="btn"
                disabled={stopping}
                style={{ minHeight: 44, minWidth: 44 }}
                // The second click of a double click on Run lands here.
                onClick={(e) => {
                  if (e.detail < 2) void stop();
                }}
              >
                {stopping ? 'Stopping…' : 'Stop'}
              </button>
            ) : (
              <button key="run" id="run-team-btn" className="btn primary" onClick={runTeam} disabled={nobody} aria-describedby={nobody ? 'team-nobody' : undefined}>
                Run Team Project
              </button>
            )}
          </div>
          {!runningTeam && paidOnTeam && teamPrivacy !== 'api_ok' && (
            <p style={{ margin: '0 0 10px', fontSize: 13 }}>
              A paid participant is on the team while the level is {levelName(teamPrivacy)}, so the team cannot run. To use it, choose
              API Allowed (Mixed Team).
            </p>
          )}
          {!runningTeam && nobody && (
            <p id="team-nobody" style={{ margin: '0 0 10px', fontSize: 13 }}>
              No one is on the team. Add a local helper, or unmute a participant, to run it.
            </p>
          )}
          <div role="status" aria-live="polite" style={{ marginBottom: 10, overflowWrap: 'anywhere' }}>
            {runningTeam && (stopping ? 'Stopping…' : 'Running Team…')}
            {stopNote && (
              <span style={stopNote.failed ? { color: 'var(--danger-text)' } : undefined}> {stopNote.text}</span>
            )}
          </div>

          <table className="data-table" style={{ marginBottom: 14 }}>
            <thead>
              <tr>
                <th>Participant</th>
                <th>Provider / Model</th>
                <th>Role</th>
                <th>Status</th>
              </tr>
            </thead>
            <tbody>
              {participants.map((p) => (
                <tr key={p.id}>
                  <td>{p.display_name}</td>
                  <td className="mono">{p.provider}:{p.model_id}</td>
                  <td>
                    <select
                      className="select-pill"
                      value={p.role}
                      onChange={(e) => changeRole(p.id, e.target.value)}
                    >
                      <option value="planner">planner</option>
                      <option value="implementer">implementer</option>
                      <option value="critic">critic</option>
                      <option value="verifier">verifier</option>
                      <option value="researcher">researcher</option>
                      <option value="aggregator">aggregator</option>
                    </select>
                  </td>
                  <td>
                    <button className="btn sm" onClick={() => toggleMute(p.id)}>
                      {p.muted ? 'Muted (Unmute)' : 'Active (Mute)'}
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>

          {teamError && (
            <div className="badge warn" role="alert" style={{ marginBottom: 12, whiteSpace: 'normal' }}>
              {teamError}
            </div>
          )}

          {teamResult && (
            <div style={{ borderTop: '1px solid var(--border)', paddingTop: 14 }}>
              <div className="control-group" style={{ marginBottom: 10 }}>
                <span className="badge local">Admission: {teamResult.admission.action}</span>
                <span className="mono">
                  {teamResult.total_tokens} tok ({teamResult.token_multiplier_vs_solo}x solo baseline) · $
                  {teamResult.total_cost_usd.toFixed(5)}
                </span>
              </div>
              <p style={{ fontSize: 13, color: 'var(--text-secondary)', marginTop: 0 }}>
                {teamResult.admission.note}
              </p>

              <div className="grid-2">
                <div>
                  <h3 className="card-title" style={{ marginBottom: 8 }}>Conversation &amp; Challenge Thread</h3>
                  {teamResult.turns.map((t) => (
                    <div
                      key={t.seq}
                      style={{
                        padding: '10px 12px',
                        border: '1px solid var(--border)',
                        borderRadius: 8,
                        marginBottom: 8,
                        background: 'var(--bg-surface-subtle)',
                      }}
                    >
                      <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 12, marginBottom: 4 }}>
                        <strong>
                          #{t.seq} {t.display_name} ({t.role})
                        </strong>
                        <span className="mono">{t.round} · {t.residency}</span>
                      </div>
                      <div style={{ fontSize: 13, whiteSpace: 'pre-wrap' }}>{t.content}</div>
                    </div>
                  ))}
                </div>

                <div>
                  <h3 className="card-title" style={{ marginBottom: 8 }}>Structured Decision Log</h3>
                  {teamResult.decision_log.map((d) => (
                    <div
                      key={d.id}
                      style={{
                        padding: '12px',
                        border: '1px solid var(--border)',
                        borderRadius: 8,
                        background: 'var(--bg-surface-subtle)',
                      }}
                    >
                      <div style={{ fontSize: 13.5, fontWeight: 600, marginBottom: 6 }}>{d.chosen}</div>
                      <div style={{ fontSize: 12.5, color: 'var(--text-secondary)', marginBottom: 6 }}>
                        {d.rationale}
                      </div>
                      <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
                        Options: {d.options.join(' | ')}
                      </div>
                      {d.dissent.length > 0 && (
                        <div style={{ fontSize: 12, marginTop: 6, color: 'var(--warn-text)' }}>
                          Recorded dissent: {d.dissent.join(' ; ')}
                        </div>
                      )}
                    </div>
                  ))}
                </div>
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
