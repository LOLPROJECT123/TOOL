import { useEffect, useRef, useState } from 'react';
import { OFFERED, ONLY_HERE, choiceName, levelName, levelNow, type Level } from './privacyLevel';
import { detectedModels } from '../mobile/home/models';
import { BOT_STOP_FAILED, isStoppedReply, Run, TEAM_LOST, TEAM_STOPPED } from '../stops';
import { CitedSearchPanel } from './CitedSearchPanel';
import { RouteCard } from './RouteCard';
import { StrategistRunCard } from './StrategistRunCard';

interface TeamParticipant {
  id: string;
  display_name: string;
  provider: string;
  model_id: string;
  endpoint?: string;
  role: string;
  muted: boolean;
}

/** A model of a server on this computer, as the gateway's last scan found it. */
interface RunningModel {
  provider: string;
  model_id: string;
  endpoint: string;
}

/** Providers that answer on the owner's own computers: nothing here is paid. */
const OWN_PROVIDERS = ['local_builtin', 'ollama', 'llamacpp', 'lmstudio', 'vllm', 'basalt', 'magnitude'];

const NONE_FOUND =
  'TOOL found no local model it can add. Start one in Ollama, LM Studio or on the Hardware & Local Models page, press Rescan, then try again.';
const ALL_ADDED = 'Every local model TOOL found is already on the team.';
const NOT_READ = 'Could not read which local models are running.';

/**
 * The local models TOOL knows a server here to have, the one it started first,
 * and whether a read failed, so that there may be more. A model file in a folder
 * is left out: nothing answers for it until it is started.
 */
async function runningModels(): Promise<{ found: RunningModel[]; failed: boolean }> {
  const read = async (url: string) => {
    try {
      const res = await fetch(url, { signal: AbortSignal.timeout(30000) });
      return res.ok ? await res.json() : null;
    } catch {
      return null;
    }
  };
  const [scan, server] = await Promise.all([read('/api/discovery'), read('/api/engine-host')]);
  const scanned = Array.isArray(scan?.local_models);
  const found: RunningModel[] = [];
  // An embedding model writes no reply.
  const replies = (name: string) => !/embed/i.test(name);
  if (server?.state === 'ready' && server.run?.model_name && server.endpoint && replies(server.run.model_name)) {
    found.push({ provider: 'llamacpp', model_id: server.run.model_name, endpoint: server.endpoint });
  }
  for (const m of scanned ? detectedModels(scan) : []) {
    // Ollama runs `cloud` names elsewhere.
    if (m.endpoint && !/[:-]cloud$/.test(m.model_id) && replies(m.model_id)) {
      found.push({ provider: m.provider, model_id: m.model_id, endpoint: m.endpoint });
    }
  }
  return { found, failed: !scanned || !server };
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
  // Cross-provider team builder state
  const [teamTask, setTeamTask] = useState(
    'Design a rate-limited cache with deterministic eviction and privacy receipts.'
  );
  const [teamStrategy, setTeamStrategy] = useState('proposer_critic_revise');
  const [teamPrivacy, setTeamPrivacy] = useState<Level>('local_only');
  const [steering, setSteering] = useState('');
  // No local model is named here: one joins only after it is found running.
  const [participants, setParticipants] = useState<TeamParticipant[]>([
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
  /** Why the last run was kept on this computer, where that was so. */
  const [heldNote, setHeldNote] = useState<string | null>(null);
  const [runningTeam, setRunningTeam] = useState(false);
  const [stopping, setStopping] = useState(false);
  // What a Stop did, or why it could not be confirmed.
  const [stopNote, setStopNote] = useState<{ text: string; failed?: boolean } | null>(null);
  // The team run a Stop would end.
  const running = useRef<Run | null>(null);
  const taskRef = useRef<HTMLInputElement>(null);

  const toggleMute = (id: string) => {
    setParticipants((prev) =>
      prev.map((p) => (p.id === id ? { ...p, muted: !p.muted } : p))
    );
  };

  const changeRole = (id: string, role: string) => {
    setParticipants((prev) => prev.map((p) => (p.id === id ? { ...p, role } : p)));
  };

  const [looking, setLooking] = useState(false);
  // What the last press did; `failed`: the models could not be read.
  const [helperNote, setHelperNote] = useState<{ text: string; failed?: boolean } | null>(null);
  const shown = useRef(true);
  useEffect(() => {
    shown.current = true;
    return () => {
      shown.current = false;
    };
  }, []);

  const reading = useRef(false);
  const addRef = useRef<HTMLButtonElement>(null);

  // Read when asked for, not on opening: the first read can start a scan.
  const addLocalParticipant = async () => {
    // The button is not disabled, so that it keeps the focus.
    if (reading.current) return;
    reading.current = true;
    setLooking(true);
    setHelperNote(null);
    const { found, failed } = await runningModels();
    reading.current = false;
    if (!shown.current) return;
    setLooking(false);
    const next = found.find((m) => !participants.some((p) => p.provider === m.provider && p.model_id === m.model_id));
    if (next) {
      setParticipants((prev) => {
        const idx = prev.length + 1;
        // Alone on the team, the helper does the work; otherwise it checks it.
        const role = prev.every((p) => p.muted) ? 'implementer' : 'verifier';
        return [...prev, { id: `p_local_${idx}`, display_name: `Local Helper #${idx}`, ...next, role, muted: false }];
      });
      setHelperNote({ text: `Added ${next.model_id} (${next.provider}).` });
    } else if (failed) {
      setHelperNote({ text: NOT_READ, failed: true });
    } else {
      setHelperNote({ text: found.length ? ALL_ADDED : NONE_FOUND });
    }
  };

  const tryAgain = () => {
    // This button goes away, so focus is given a place.
    addRef.current?.focus();
    void addLocalParticipant();
  };

  // A run needs at least one participant who is not muted.
  const nobody = participants.every((p) => p.muted);
  const paidOnTeam = participants.some((p) => !p.muted && !OWN_PROVIDERS.includes(p.provider));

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
    setHeldNote(null);
    try {
      const { level, note } = await levelNow(teamPrivacy);
      if (run.over) return;
      setHeldNote(note);
      const res = await fetch('/api/teams/run', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', ...run.headers() },
        body: JSON.stringify({
          task: teamTask,
          strategy: teamStrategy,
          privacy_class: level,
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
        <RouteCard />
        <CitedSearchPanel />

        <div className="card">
          <div className="card-header">
            <h2 className="card-title">Cross-Provider Model Team Builder (Local + Claude + Gemini)</h2>
            <div className="control-group">
              <button
                ref={addRef}
                type="button"
                className="btn sm"
                onClick={() => void addLocalParticipant()}
                aria-disabled={looking}
                style={looking ? { opacity: 0.55, cursor: 'default' } : undefined}
              >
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
          <div id="helper-note" role="status" aria-live="polite" style={{ fontSize: 13 }}>
            {looking && <p style={{ margin: '0 0 10px' }}>Looking for local models…</p>}
            {helperNote && (
              <p style={{ margin: '0 0 10px', color: helperNote.failed ? 'var(--danger-text)' : undefined }}>
                {helperNote.text}{' '}
                {helperNote.failed && (
                  <button type="button" className="btn sm" onClick={tryAgain}>
                    Try again
                  </button>
                )}
              </p>
            )}
          </div>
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

          <div role="status">{heldNote && <p className="muted-sm">{heldNote}</p>}</div>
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
