import { useCallback, useEffect, useRef, useState } from 'react';
import { budgetLine, budgetProblem, money, startLabel } from './evalBudget';
import { levelNow } from './privacyLevel';

// Eval arena (#42). Owner-only screen.
// Runs the built-in task set against one model twice, changing one setting,
// and shows only what was measured. Model replies are untrusted text and are
// always rendered as plain text.

interface Estimate {
  tasks: number;
  trials: number;
  max_calls: number;
  max_tokens: number;
  token_cap: number;
  may_stop_early: boolean;
  paid: boolean;
  max_usd: number | null;
  endpoint_kind: string;
}

interface ArmSummary {
  arm: string;
  trials: number;
  solved: number;
  graded: number;
  not_graded: number;
  errors: number;
  declined?: number;
  stopped: number;
  malformed: number;
  solve_rate: number | null;
  total_tokens: number;
  tokens_per_task: number | null;
  usage_not_reported: number;
  upper_bound: boolean;
  cost_upper_bound: boolean;
  median_ms: number | null;
  total_cost_usd: number;
  cost_per_solved_usd: number | null;
  cache_hit_rate: number | null;
}

interface TrialRow {
  trial: number;
  outcome: string;
  reason: string;
  excerpt: string;
}

interface Cell {
  solved: number;
  graded: number;
  changed_between_trials: boolean;
  first_difference: { first_trial: number; first_excerpt: string; other_trial: number; other_excerpt: string } | null;
  trials: TrialRow[];
}

interface Results {
  arms: ArmSummary[];
  cost_note: string | null;
  unreadable: number;
  comparison: {
    sentence: string;
    tasks: number;
    pass_to_fail?: number;
    fail_to_pass?: number;
    errors?: [number, number];
    not_graded?: [number, number];
  };
  skill_overhead_tokens: number | null;
  per_task: { task_id: string; category: string | null; prompt: string | null; a: Cell; b: Cell }[];
}

interface Run {
  id: string;
  measured: boolean;
  status?: string;
  message?: string | null;
  created_at: string;
  done_trials?: number;
  total_trials?: number;
  tokens_used?: number;
  budget_usd?: number | null;
  spent_usd?: number | null;
  budget_unknown?: boolean;
  provider: string | null;
  model_id: string | null;
  changed?: string;
  results?: Results;
  provenance?: Record<string, unknown>;
}

interface ProviderChoice {
  id: string;
  label: string;
  local: boolean;
}

interface AbArmTotals {
  matched_tasks: number;
  solved: number;
  solve_rate: number;
  total_tokens: number;
  total_cost_usd: number;
  cost_per_success_usd: number | null;
}

/** The measured part of an answer; absent when there is no pair to measure. */
interface AbFigures {
  matched_tasks: number;
  arm_a: AbArmTotals;
  arm_b: AbArmTotals;
  overall_token_savings_pct: number | null;
  token_savings_pct_ci_95: [number, number] | null;
  solve_diff_ci_95: [number, number];
  eval_digest: string;
  paid: boolean | null;
  upper_bound: boolean;
}

interface AbEfficiencyReport extends Partial<AbFigures> {
  verdict: 'reproduced' | 'refuted' | 'inconclusive' | 'insufficient_tasks' | 'cant_compare' | 'no_verdict';
  reason?: string;
  differs: { setting: string; a: unknown; b: unknown }[];
  left_out_tasks?: number;
}

const VERDICT_LABEL: Record<AbEfficiencyReport['verdict'], string> = {
  reproduced: 'Reproduced',
  refuted: 'Refuted',
  inconclusive: 'Inconclusive',
  insufficient_tasks: 'Insufficient tasks (< 20)',
  cant_compare: "Can't compare",
  no_verdict: 'No verdict',
};

const CHANGED: Record<string, string> = {
  strategy: 'Strategy',
  temperature: 'Temperature',
  max_tokens: 'Max output tokens',
  skill: 'Skill',
  adapter: 'LoRA adapter',
  tool_prompt: "TOOL's own instructions",
  model: 'Model',
};

/** A stored setting of an arm, as the page says it. */
function settingValue(setting: string, value: unknown): string {
  if (value === null) return 'off';
  if (value === undefined) return 'not recorded';
  if (typeof value === 'boolean') return value ? 'on' : 'off';
  if (setting === 'strategy') return STRATEGIES.find(([v]) => v === value)?.[1] ?? String(value);
  // A stored 0.2 reads back with the noise of a shorter number type.
  return typeof value === 'number' ? String(Number(value.toPrecision(6))) : String(value);
}

/** What one arm had of the settings in which the two differ. */
const armHad = (report: AbEfficiencyReport, arm: 'a' | 'b') =>
  report.differs.map((d) => `${CHANGED[d.setting] ?? d.setting}: ${settingValue(d.setting, d[arm])}`).join(', ');

/** A cost of a claim check, with the words a run's own table uses. */
function claimCost(report: AbEfficiencyReport, arm: AbArmTotals): string {
  if (arm.cost_per_success_usd == null) return 'None solved';
  if (report.paid == null) return 'not recorded';
  if (!report.paid) return '$0 API cost';
  return report.upper_bound ? `${money(arm.cost_per_success_usd)} (upper bound)` : money(arm.cost_per_success_usd);
}

function isFiniteNumber(v: unknown): v is number {
  return typeof v === 'number' && Number.isFinite(v);
}

function isNumberPair(v: unknown): v is [number, number] {
  return Array.isArray(v) && v.length === 2 && isFiniteNumber(v[0]) && isFiniteNumber(v[1]);
}

function isAbArmTotals(v: unknown): v is AbArmTotals {
  if (!v || typeof v !== 'object') return false;
  const o = v as Record<string, unknown>;
  return (
    isFiniteNumber(o.matched_tasks) &&
    isFiniteNumber(o.solved) &&
    isFiniteNumber(o.solve_rate) &&
    isFiniteNumber(o.total_tokens) &&
    isFiniteNumber(o.total_cost_usd) &&
    (o.cost_per_success_usd === null || isFiniteNumber(o.cost_per_success_usd))
  );
}

function isAbEfficiencyReport(raw: unknown): raw is AbEfficiencyReport {
  if (!raw || typeof raw !== 'object') return false;
  const o = raw as Record<string, unknown>;
  if (typeof o.verdict !== 'string' || !(o.verdict in VERDICT_LABEL) || !Array.isArray(o.differs)) return false;
  if (o.arm_a === undefined) return o.verdict === 'cant_compare' || o.verdict === 'no_verdict';
  return (
    isFiniteNumber(o.matched_tasks) &&
    isAbArmTotals(o.arm_a) &&
    isAbArmTotals(o.arm_b) &&
    (o.overall_token_savings_pct === null || isFiniteNumber(o.overall_token_savings_pct)) &&
    (o.token_savings_pct_ci_95 === null || isNumberPair(o.token_savings_pct_ci_95)) &&
    isNumberPair(o.solve_diff_ci_95) &&
    typeof o.eval_digest === 'string' &&
    (o.paid === null || typeof o.paid === 'boolean') &&
    typeof o.upper_bound === 'boolean'
  );
}

type Change = 'strategy' | 'temperature' | 'max_tokens' | 'skill' | 'adapter' | 'tool_prompt';

/** Which arms carried TOOL's own instructions, or null where a run does not
 *  record its arms. Runs from before the setting always sent them. */
function instructionsLine(provenance: Record<string, unknown> | undefined): string | null {
  const arms = provenance?.arms;
  if (!Array.isArray(arms) || arms.length !== 2) return null;
  const [a, b] = arms.map((x) => (x as { settings?: { tool_prompt?: unknown } } | null)?.settings?.tool_prompt);
  if (a === undefined && b === undefined) {
    return "TOOL's own instructions: on in both arms. This run is from before they could be switched off.";
  }
  return `TOOL's own instructions: ${settingValue('tool_prompt', a)} in A, ${settingValue('tool_prompt', b)} in B.`;
}

const LOCAL_ENGINES: Record<string, string> = {
  ollama: 'Ollama',
  llamacpp: 'llama.cpp',
  lmstudio: 'LM Studio',
  vllm: 'vLLM',
  basalt: 'Basalt',
  magnitude: 'Magnitude',
};

const STATUS: Record<string, string> = {
  running: 'Running',
  done: 'Finished',
  cancelled: 'Cancelled',
  stopped_token_limit: 'Stopped at the token limit',
  stopped_spend: 'Stopped by a spending limit',
  stopped_budget: 'Stopped: the budget was reached',
  stopped_privacy: 'Stopped by your privacy setting',
  stopped_integrity: 'Stopped: a model file failed its check',
  stopped_changed: 'Stopped: a skill or adapter changed',
  stopped_errors: 'Stopped: 5 trials in a row failed',
  failed: 'Failed',
  interrupted: 'Interrupted',
};

const OUTCOME: Record<string, string> = {
  passed: 'Passed',
  failed: 'Failed',
  not_graded: 'Not graded',
  error: 'Error',
  declined: 'Declined by the provider',
  stopped: 'Stopped',
};

const STRATEGIES = [
  ['solo', 'One answer'],
  ['vote', 'Three answers, majority wins'],
  ['debate', 'Answer, critique, revise'],
  ['cascade', 'One answer, retry if the format is wrong'],
];

const percent = (x: number | null) => (x == null ? 'not reported' : `${Math.round(x * 100)}%`);
/** Marks a figure that holds reservations for calls whose usage was not reported. */
const bounded = (a: ArmSummary, shown: string) =>
  a.upper_bound ? `${shown} (upper bound: ${a.usage_not_reported} trials did not report usage)` : shown;
const boundedCost = (a: ArmSummary, shown: string) => (a.cost_upper_bound ? bounded(a, shown) : shown);

interface TableArm {
  arm: string;
  setting_recorded: boolean;
  setting: string | number | null;
  solved: number;
  graded: number;
  cost_per_solved_usd: number | null;
  cost_upper_bound: boolean;
  usage_not_reported: number;
  median_ms: number | null;
}

interface TableRun {
  id: string;
  created_at: string;
  status: string;
  provider: string | null;
  model_id: string | null;
  changed: string | null;
  suite: string | null;
  suite_version: number | null;
  suite_hash: string | null;
  grader_version: string | number | null;
  paid: boolean | null;
  unreadable: number;
  arms: TableArm[];
}

/** What an arm was set to, for the one setting its run changes. */
function armSetting(run: TableRun, a: TableArm): string {
  if (!run.changed || !a.setting_recorded) return 'setting not recorded';
  return `${CHANGED[run.changed] ?? run.changed}: ${settingValue(run.changed, a.setting)}`;
}

function tableCost(run: TableRun, a: TableArm): string {
  if (a.cost_per_solved_usd == null) return 'None solved';
  if (run.paid == null) return 'not recorded';
  const shown = run.paid ? money(a.cost_per_solved_usd) : '$0 API cost';
  return a.cost_upper_bound ? `${shown} (upper bound: ${a.usage_not_reported} trials did not report usage)` : shown;
}

/** Runs that may be compared: the same task set and grader version. A run
 *  that records neither in full stands alone. Newest group first. */
function comparable(runs: TableRun[]): { key: string; title: string; runs: TableRun[] }[] {
  const groups = new Map<string, { key: string; title: string; runs: TableRun[] }>();
  for (const r of runs) {
    const known = r.suite != null && r.suite_version != null && r.suite_hash != null && r.grader_version != null;
    const key = known ? JSON.stringify([r.suite, r.suite_version, r.suite_hash, r.grader_version]) : r.id;
    const title = known
      ? `Task set ${r.suite}, version ${r.suite_version} (${String(r.suite_hash).slice(0, 8)}), grader version ${r.grader_version}`
      : 'Task set or grader version not recorded: not comparable with any other run';
    const group = groups.get(key);
    if (group) group.runs.push(r);
    else groups.set(key, { key, title, runs: [r] });
  }
  return [...groups.values()];
}

async function getJson<T>(url: string, init?: RequestInit): Promise<T> {
  const res = await fetch(url, init);
  const body = await res.json().catch(() => null);
  if (!res.ok) throw new Error(body?.error ?? `The gateway answered ${res.status}.`);
  return body as T;
}

/** Whether an address is one of another computer. A blank one is this computer's default. */
function elsewhere(address: string): boolean {
  if (!address) return false;
  try {
    const host = new URL(address.includes('://') ? address : `http://${address}`).hostname.toLowerCase();
    return !(host === 'localhost' || host.endsWith('.localhost') || host.startsWith('127.') || host === '[::1]' || host === '0.0.0.0');
  } catch {
    // The gateway says what is wrong with it.
    return false;
  }
}

const post = (body: unknown): RequestInit => ({
  method: 'POST',
  headers: { 'Content-Type': 'application/json' },
  body: JSON.stringify(body),
});

const pre = { whiteSpace: 'pre-wrap', wordBreak: 'break-word', maxHeight: 200, overflow: 'auto', margin: 0 } as const;
const row = { display: 'flex', gap: 12, flexWrap: 'wrap', alignItems: 'flex-end', marginBottom: 10 } as const;
const scroll = { overflowX: 'auto' } as const;

export function EvalArenaPanel() {
  const [providers, setProviders] = useState<ProviderChoice[]>([]);
  const [localModels, setLocalModels] = useState<{ id: string; source_runtime: string }[]>([]);
  const [skills, setSkills] = useState<string[]>([]);
  const [adapters, setAdapters] = useState<string[]>([]);

  const [provider, setProvider] = useState('');
  const [model, setModel] = useState('');
  const [endpoint, setEndpoint] = useState('');
  const [allowSend, setAllowSend] = useState(false);
  // The address said to be on another computer of the owner's. Another address asks again.
  const [ownServer, setOwnServer] = useState<string | null>(null);
  const [heldNote, setHeldNote] = useState<string | null>(null);
  const [change, setChange] = useState<Change>('strategy');
  const [strategy, setStrategy] = useState('solo');
  const [temperature, setTemperature] = useState('0.2');
  const [maxTokens, setMaxTokens] = useState('1024');
  const [bValue, setBValue] = useState('vote');
  const [trials, setTrials] = useState('3');
  const [tokenCap, setTokenCap] = useState('250000');

  const [estimate, setEstimate] = useState<Estimate | null>(null);
  // Typed by the owner for this run; never filled in.
  const [budget, setBudget] = useState('');
  const [run, setRun] = useState<Run | null>(null);
  // null until they have been read.
  const [runs, setRuns] = useState<Run[] | null>(null);
  const [runsLost, setRunsLost] = useState(false);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);

  // Typed by the owner; a figure someone else claims is not filled in.
  const [claimedSavingsPct, setClaimedSavingsPct] = useState('');
  const [maxDropPp, setMaxDropPp] = useState('5');
  const [claimReportState, setClaimReportState] = useState<{ runId: string; report: AbEfficiencyReport } | null>(null);
  const [claimErrorState, setClaimErrorState] = useState<{ runId: string; message: string } | null>(null);
  const [claimBusy, setClaimBusy] = useState(false);
  const claimSeqRef = useRef(0);
  const claimAbortRef = useRef<AbortController | null>(null);

  const cancelClaim = useCallback(() => {
    claimSeqRef.current += 1;
    claimAbortRef.current?.abort();
    claimAbortRef.current = null;
  }, []);

  useEffect(() => () => cancelClaim(), [cancelClaim]);

  const fail = useCallback((e: unknown) => setError(e instanceof Error ? e.message : String(e)), []);

  // The table over stored runs. null until it has been read.
  const [table, setTable] = useState<{ runs: TableRun[]; more: boolean } | null>(null);
  const [tableLost, setTableLost] = useState(false);

  const loadTable = useCallback(async () => {
    try {
      const t = await getJson<{ runs: TableRun[]; more: boolean }>('/api/benchmark/table');
      if (!Array.isArray(t?.runs)) throw new Error('The gateway sent no table.');
      setTable(t);
      setTableLost(false);
    } catch {
      setTableLost(true);
    }
  }, []);

  const loadRuns = useCallback(async () => {
    // Read with the list, so that a run that has just ended is in both.
    void loadTable();
    try {
      const list = await getJson<Run[]>('/api/benchmark/runs');
      if (!Array.isArray(list)) throw new Error('The gateway sent no list of runs.');
      setRuns(list);
      setRunsLost(false);
    } catch (e) {
      setRunsLost(true);
      throw e;
    }
  }, [loadTable]);

  const show = useCallback(
    async (id: string) => {
      cancelClaim();
      setClaimBusy(false);
      setRun(await getJson<Run>(`/api/benchmark/runs/${encodeURIComponent(id)}`));
    },
    [cancelClaim],
  );

  useEffect(() => {
    void (async () => {
      try {
        const d = await getJson<{
          runtimes?: { id: string; status: string }[];
          local_models?: { id: string; source_runtime: string }[];
          api_providers?: { provider: string; display_name: string; configured: boolean }[];
        }>('/api/discovery');
        // Engines found running come first; the others can be used by address.
        const found = new Set((d.runtimes ?? []).filter((r) => r.status === 'running').map((r) => r.id));
        const local = Object.entries(LOCAL_ENGINES)
          .map(([id, name]) => ({ id, label: `${name} (${found.has(id) ? 'detected' : 'not detected'})`, local: true }))
          .sort((x, y) => Number(found.has(y.id)) - Number(found.has(x.id)));
        const cloud = (d.api_providers ?? [])
          .filter((p) => p.configured)
          .map((p) => ({ id: p.provider, label: p.display_name, local: false }));
        setProviders([...local, ...cloud, { id: 'openai_compat', label: 'Custom OpenAI-compatible server', local: false }]);
        setLocalModels(d.local_models ?? []);
      } catch (e) {
        fail(e);
      }
      try {
        const s = await getJson<{ skills: { name: string; active_version_id: string | null }[] }>('/api/skill-packs');
        setSkills(s.skills.filter((x) => x.active_version_id).map((x) => x.name));
        const a = await getJson<{ adapters: { name: string; blocked: boolean; problem: string | null }[] }>('/api/lora-adapters');
        setAdapters(a.adapters.filter((x) => !x.blocked && !x.problem).map((x) => x.name));
      } catch (e) {
        fail(e);
      }
      try {
        await loadRuns();
        // Pick up a run that is still going.
        const going = (await getJson<Run[]>('/api/benchmark/runs')).find((r) => r.status === 'running');
        if (going) await show(going.id);
      } catch (e) {
        fail(e);
      }
    })();
  }, [fail, loadRuns, show]);

  const running = run?.status === 'running';
  const runId = run?.id;
  const claimReport = claimReportState && claimReportState.runId === runId ? claimReportState.report : null;
  const claimError = claimErrorState && claimErrorState.runId === runId ? claimErrorState.message : '';

  const checkClaim = async (id: string) => {
    cancelClaim();
    const seq = claimSeqRef.current;
    const controller = new AbortController();
    claimAbortRef.current = controller;
    setClaimBusy(true);
    setClaimErrorState(null);
    setClaimReportState(null);
    try {
      const qs = new URLSearchParams({
        claimed_savings_pct: claimedSavingsPct,
        max_drop_pp: maxDropPp,
      });
      const raw = await getJson<unknown>(
        `/api/benchmark/runs/${encodeURIComponent(id)}/ab-efficiency?${qs.toString()}`,
        { signal: controller.signal },
      );
      if (seq !== claimSeqRef.current) return;
      if (!isAbEfficiencyReport(raw)) {
        throw new Error('The gateway returned an invalid A/B efficiency report.');
      }
      setClaimReportState({ runId: id, report: raw });
    } catch (e) {
      if (seq !== claimSeqRef.current || (e instanceof DOMException && e.name === 'AbortError')) return;
      setClaimErrorState({ runId: id, message: e instanceof Error ? e.message : String(e) });
    } finally {
      if (seq === claimSeqRef.current) {
        claimAbortRef.current = null;
        setClaimBusy(false);
      }
    }
  };

  useEffect(() => {
    if (!running || !runId) return;
    const timer = setInterval(() => {
      void (async () => {
        try {
          const s = await getJson<Run>(`/api/benchmark/runs/${encodeURIComponent(runId)}/status`);
          if (s.status === 'running') setRun((r) => (r ? { ...r, ...s } : r));
          else {
            await show(runId);
            await loadRuns();
          }
        } catch (e) {
          fail(e);
        }
      })();
    }, 1500);
    return () => clearInterval(timer);
  }, [running, runId, show, loadRuns, fail]);

  const local = providers.find((p) => p.id === provider)?.local ?? false;
  const takesAddress = local || provider === 'openai_compat';
  const otherComputer = local && elsewhere(endpoint.trim());
  const onMyComputers = otherComputer && ownServer === endpoint.trim();

  const request = () => {
    const a: Record<string, unknown> = { strategy, temperature: Number(temperature), max_tokens: Number(maxTokens) };
    const value = change === 'temperature' || change === 'max_tokens' ? Number(bValue) : bValue;
    return {
      provider,
      model_id: model.trim(),
      endpoint: takesAddress && endpoint.trim() ? endpoint.trim() : null,
      privacy_class: !local && allowSend ? 'api_ok' : onMyComputers ? 'self_hosted' : 'local_only',
      // The one comparison with a fixed direction: A, the baseline, goes without.
      a: change === 'tool_prompt' ? { ...a, tool_prompt: 'off' } : a,
      b: { ...a, [change]: change === 'tool_prompt' ? 'on' : value },
      trials: Number(trials),
      token_cap: Number(tokenCap) || null,
    };
  };

  /** The request as it is sent: it stays on this computer while a switch is not known. */
  const held = async () => {
    const asked = request();
    const { level, note } = await levelNow(String(asked.privacy_class));
    setHeldNote(note);
    return { ...asked, privacy_class: level };
  };

  // Any change to the form makes the shown estimate stale.
  const edit =
    <T,>(set: (v: T) => void) =>
    (v: T) => {
      setEstimate(null);
      setBudget('');
      set(v);
    };

  const act = async (work: () => Promise<void>) => {
    setBusy(true);
    setError('');
    try {
      await work();
    } catch (e) {
      fail(e);
    } finally {
      setBusy(false);
    }
  };

  const pickChange = (c: Change) => {
    setEstimate(null);
    setBudget('');
    setChange(c);
    setBValue({ strategy: 'vote', temperature: '0.8', max_tokens: '2048', skill: skills[0] ?? '', adapter: adapters[0] ?? '', tool_prompt: 'on' }[c]);
  };

  const options = (list: string[], empty: string) => (
    <>
      <option value="">{empty}</option>
      {list.map((n) => (
        <option key={n} value={n}>
          {n}
        </option>
      ))}
    </>
  );

  // Why a paid run cannot start yet. A run that costs nothing needs no budget.
  const blocked = estimate?.paid ? budgetProblem(budget) : null;

  const bField = () => {
    const props = { className: 'text-input', value: bValue };
    // Nothing to choose: the two arms are without and with.
    if (change === 'tool_prompt') return <input className="text-input" readOnly value="On (A runs without them)" />;
    if (change === 'strategy')
      return (
        <select {...props} onChange={(e) => edit(setBValue)(e.target.value)}>
          {STRATEGIES.map(([v, label]) => (
            <option key={v} value={v}>
              {label}
            </option>
          ))}
        </select>
      );
    if (change === 'skill' || change === 'adapter')
      return (
        <select {...props} onChange={(e) => edit(setBValue)(e.target.value)}>
          {change === 'skill' ? options(skills, 'Choose an approved skill') : options(adapters, 'Choose a registered adapter')}
        </select>
      );
    return <input {...props} type="number" step={change === 'temperature' ? 0.1 : 1} onChange={(e) => edit(setBValue)(e.target.value)} />;
  };

  const labelled = (label: string, control: React.ReactNode) => (
    <label style={{ display: 'flex', flexDirection: 'column', gap: 4, minWidth: 180, flex: 1 }}>
      <span>{label}</span>
      {control}
    </label>
  );

  const metric = (label: string, of: (a: ArmSummary) => string) => (
    <tr>
      <th scope="row">{label}</th>
      {run?.results?.arms.map((a) => (
        <td key={a.arm} className="mono">
          {of(a)}
        </td>
      ))}
    </tr>
  );

  const cell = (c: Cell) => (
    <>
      <div>
        {c.solved}/{c.graded} passed{c.changed_between_trials && ' · changed between trials'}
      </div>
      <details>
        <summary>Trials</summary>
        {c.trials.map((t) => (
          <div key={t.trial}>
            {t.trial}. {OUTCOME[t.outcome] ?? t.outcome}
            {t.reason && `: ${t.reason}`}
            {t.excerpt && <pre style={pre}>{t.excerpt}</pre>}
          </div>
        ))}
      </details>
      {c.first_difference && (
        <details>
          <summary>First difference</summary>
          <div style={row}>
            <div style={{ flex: 1, minWidth: 160 }}>
              Trial {c.first_difference.first_trial}
              <pre style={pre}>{c.first_difference.first_excerpt}</pre>
            </div>
            <div style={{ flex: 1, minWidth: 160 }}>
              Trial {c.first_difference.other_trial}
              <pre style={pre}>{c.first_difference.other_excerpt}</pre>
            </div>
          </div>
        </details>
      )}
    </>
  );

  return (
    <div className="content-scroll">
      <div className="container-wide">
        <section className="summary-banner">
          <div>
            <h2>Eval arena</h2>
            <p>
              Runs 25 short built-in tasks against one model twice (A and B), changing one setting, and shows what was
              measured: tasks solved, tokens, time and cost. No AI judges the answers.
            </p>
          </div>
        </section>

        {error && (
          <div className="card" role="alert">
            <strong>Problem:</strong> {error}
          </div>
        )}

        <form
          className="card"
          onSubmit={(e) => {
            e.preventDefault();
            void act(async () => setEstimate(await getJson<Estimate>('/api/benchmark/estimate', post(await held()))));
          }}
        >
          <h3 className="card-title">Set up a comparison</h3>
          <div style={row}>
            {labelled(
              'Provider',
              <select className="text-input" required value={provider} onChange={(e) => edit(setProvider)(e.target.value)}>
                <option value="">Choose a provider</option>
                {providers.map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.label}
                  </option>
                ))}
              </select>,
            )}
            {labelled(
              'Model id',
              <>
                <input
                  className="text-input"
                  required
                  list="eval-models"
                  value={model}
                  onChange={(e) => edit(setModel)(e.target.value)}
                />
                <datalist id="eval-models">
                  {localModels
                    .filter((m) => m.source_runtime === provider)
                    .map((m) => (
                      <option key={m.id} value={m.id} />
                    ))}
                </datalist>
              </>,
            )}
            {takesAddress &&
              labelled(
                provider === 'openai_compat' ? 'Server address' : 'Server address (blank = default)',
                <input
                  className="text-input"
                  required={provider === 'openai_compat'}
                  placeholder="http://127.0.0.1:8080/v1"
                  value={endpoint}
                  onChange={(e) => edit(setEndpoint)(e.target.value)}
                />,
              )}
          </div>
          {otherComputer && (
            <label style={{ display: 'block', marginBottom: 10 }}>
              <input
                type="checkbox"
                checked={onMyComputers}
                onChange={(e) => edit(setOwnServer)(e.target.checked ? endpoint.trim() : null)}
              />{' '}
              This server is on another of my computers
            </label>
          )}
          {provider && !local && (
            <label style={{ display: 'block', marginBottom: 10 }}>
              <input type="checkbox" checked={allowSend} onChange={(e) => edit(setAllowSend)(e.target.checked)} /> Allow
              this run to send the test prompts to this provider. Local Only or Airplane Mode, when on, still blocks it.
            </label>
          )}
          <div style={row}>
            {labelled(
              'What B changes',
              <select className="text-input" value={change} onChange={(e) => pickChange(e.target.value as Change)}>
                <option value="strategy">Strategy</option>
                <option value="temperature">Temperature</option>
                <option value="max_tokens">Max output tokens</option>
                <option value="skill">A skill (off in A, on in B)</option>
                <option value="adapter">A LoRA adapter (off in A, on in B)</option>
                <option value="tool_prompt">With and without TOOL's own instructions (without in A)</option>
              </select>,
            )}
            {labelled('B value', bField())}
          </div>
          <div style={row}>
            {labelled(
              'Strategy (A, and B unless B changes it)',
              <select
                className="text-input"
                value={strategy}
                onChange={(e) => edit(setStrategy)(e.target.value)}
              >
                {STRATEGIES.map(([v, label]) => (
                  <option key={v} value={v}>
                    {label}
                  </option>
                ))}
              </select>,
            )}
            {labelled(
              'Temperature (A)',
              <input className="text-input" type="number" step={0.1} min={0} max={2} value={temperature} onChange={(e) => edit(setTemperature)(e.target.value)} />,
            )}
            {labelled(
              'Max output tokens (A)',
              <input className="text-input" type="number" min={512} max={4096} value={maxTokens} onChange={(e) => edit(setMaxTokens)(e.target.value)} />,
            )}
            {labelled(
              'Trials per task',
              <select className="text-input" value={trials} onChange={(e) => edit(setTrials)(e.target.value)}>
                {['1', '2', '3', '4', '5'].map((n) => (
                  <option key={n}>{n}</option>
                ))}
              </select>,
            )}
            {labelled(
              'Token limit (at most 250000)',
              <input className="text-input" type="number" min={1} max={250000} value={tokenCap} onChange={(e) => edit(setTokenCap)(e.target.value)} />,
            )}
          </div>
          <button className="btn" type="submit" disabled={busy || running}>
            Check cost first
          </button>
          <div role="status">{heldNote && <p className="muted-sm">{heldNote}</p>}</div>

          {estimate && (
            <div style={{ marginTop: 12 }}>
              <div role="status">
                <p>
                  Up to {estimate.max_calls} calls and {estimate.max_tokens.toLocaleString()} tokens.{' '}
                  {!estimate.paid
                    ? '$0 API cost.'
                    : estimate.max_usd == null
                      ? 'Price unknown: add a price in Settings, or the run will stop at its first call.'
                      : `At most ${money(estimate.max_usd)}.`}
                  {estimate.may_stop_early && ` It may stop early at the ${estimate.token_cap.toLocaleString()} token limit.`}
                </p>
                {!estimate.paid && (
                  <p>No budget is needed. TOOL can't see if a server of yours passes requests on to a paid service.</p>
                )}
              </div>
              {estimate.paid && (
                <>
                  <div style={row}>
                    {labelled(
                      'Budget for the whole run (US dollars)',
                      <input
                        className="text-input"
                        // Not a number field: that hands over nothing for what it cannot read.
                        type="text"
                        inputMode="decimal"
                        value={budget}
                        onChange={(e) => setBudget(e.target.value)}
                        // Enter would check the cost again, not start.
                        onKeyDown={(e) => {
                          if (e.key === 'Enter') e.preventDefault();
                        }}
                      />,
                    )}
                    <span>Highest estimate: {estimate.max_usd == null ? 'not known' : money(estimate.max_usd)}</span>
                  </div>
                  {!blocked && estimate.max_usd != null && Number(budget) < estimate.max_usd && (
                    <p>The budget is below the highest estimate, so the run may stop before it finishes.</p>
                  )}
                </>
              )}
              <button
                className="btn primary"
                type="button"
                disabled={busy || running || blocked !== null}
                onClick={() =>
                  void act(async () => {
                    const asked = await held();
                    const started = await getJson<{ run_id: string }>(
                      '/api/benchmark/run',
                      post(estimate.paid ? { ...asked, budget_usd: Number(budget) } : asked),
                    );
                    setEstimate(null);
                    setBudget('');
                    await show(started.run_id);
                    await loadRuns();
                  })
                }
              >
                {blocked ?? (estimate.paid ? startLabel(budget) : 'Start run')}
              </button>
            </div>
          )}
        </form>

        {run && (
          <div className="card">
            <div className="card-header">
              <h3 className="card-title">
                {run.provider}: {run.model_id}
              </h3>
              <span className="badge">{run.measured ? (STATUS[run.status ?? ''] ?? run.status) : 'Not measured (older version)'}</span>
            </div>
            {run.message && <p>{run.message}</p>}
            {run.measured && <p>{budgetLine(run)}</p>}
            {running && (
              <div role="status">
                <progress max={run.total_trials} value={run.done_trials} style={{ width: '100%' }} aria-label="Run progress" />
                <p>
                  {run.done_trials} of {run.total_trials} trials · {run.tokens_used?.toLocaleString()} tokens used
                </p>
                <button
                  className="btn"
                  onClick={() =>
                    void act(async () => {
                      await getJson(`/api/benchmark/runs/${encodeURIComponent(run.id)}/cancel`, { method: 'POST' });
                    })
                  }
                >
                  Cancel
                </button>
              </div>
            )}

            {run.results && (
              <>
                <p role="status">
                  <strong>{run.results.comparison.sentence}</strong>
                  {run.results.comparison.tasks > 0 &&
                    ` Tasks that went from pass to fail: ${run.results.comparison.pass_to_fail}; from fail to pass: ${run.results.comparison.fail_to_pass}.`}
                </p>
                {run.results.comparison.errors && run.results.comparison.not_graded && (
                  <p>
                    Errors: A {run.results.comparison.errors[0]}, B {run.results.comparison.errors[1]}. Not graded: A{' '}
                    {run.results.comparison.not_graded[0]}, B {run.results.comparison.not_graded[1]}.
                  </p>
                )}
                {run.results.unreadable > 0 && <p>{run.results.unreadable} trials could not be read.</p>}
                {run.results.cost_note && <p>{run.results.cost_note}</p>}
                <p>Grader version: {String(run.provenance?.grader_version ?? 'not recorded')}.</p>
                <p>
                  B changes: {run.changed}. {run.results.arms[0].trials} and {run.results.arms[1].trials} trials ran.
                </p>
                {instructionsLine(run.provenance) && <p>{instructionsLine(run.provenance)}</p>}
                <div style={scroll}>
                  <table className="data-table">
                    <thead>
                      <tr>
                        <th>Measure</th>
                        <th>A (baseline)</th>
                        <th>B</th>
                      </tr>
                    </thead>
                    <tbody>
                      {metric('Solved / graded', (a) => `${a.solved} / ${a.graded} (${a.solve_rate == null ? 'none graded' : percent(a.solve_rate)})`)}
                      {metric('Not graded', (a) => String(a.not_graded))}
                      {metric('Errors', (a) => String(a.errors))}
                      {metric('Declined by the provider', (a) => String(a.declined ?? 0))}
                      {metric('Malformed tool calls', (a) => String(a.malformed))}
                      {metric('Tokens per task (one trial)', (a) => (a.tokens_per_task == null ? 'none' : bounded(a, Math.round(a.tokens_per_task).toString())))}
                      {metric('Total tokens', (a) => bounded(a, String(a.total_tokens)))}
                      {metric('Median time per trial (errored trials and code grading included)', (a) => (a.median_ms == null ? 'none' : `${Math.round(a.median_ms)} ms`))}
                      {metric('Total cost', (a) => boundedCost(a, run.provenance?.endpoint_kind === 'third_party' ? money(a.total_cost_usd) : '$0 API cost'))}
                      {metric('Cost per solved task (one trial)', (a) =>
                        a.cost_per_solved_usd == null
                          ? 'none solved'
                          : boundedCost(a, run.provenance?.endpoint_kind === 'third_party' ? money(a.cost_per_solved_usd) : '$0 API cost'),
                      )}
                      {metric('Cache hit rate', (a) => percent(a.cache_hit_rate))}
                    </tbody>
                  </table>
                </div>
                <p>
                  Fixed overhead tokens (instructions, skill text):{' '}
                  {run.results.skill_overhead_tokens == null
                    ? 'not reported'
                    : `the skill added ${Math.round(run.results.skill_overhead_tokens)} reported input tokens per call`}
                </p>

                <div style={scroll}>
                  <table className="data-table">
                    <thead>
                      <tr>
                        <th>Task</th>
                        <th>A</th>
                        <th>B</th>
                      </tr>
                    </thead>
                    <tbody>
                      {run.results.per_task.map((t) => (
                        <tr key={t.task_id}>
                          <th scope="row">
                            {t.task_id} ({t.category ?? 'unknown'})
                            <details>
                              <summary>Prompt</summary>
                              <pre style={pre}>{t.prompt ?? 'This task has changed since the run, so its text is not shown.'}</pre>
                            </details>
                          </th>
                          <td>{cell(t.a)}</td>
                          <td>{cell(t.b)}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
                <details>
                  <summary>Where these numbers came from</summary>
                  <pre style={pre}>{JSON.stringify(run.provenance, null, 2)}</pre>
                </details>

                <section style={{ marginTop: 16, paddingTop: 12, borderTop: '1px solid var(--border, #333)' }}>
                  <h4 style={{ margin: '0 0 8px' }}>Claim check (A/B efficiency)</h4>
                  <p>
                    Checks a claimed token saving of arm B against arm A, the baseline. A verdict needs two arms that
                    differ only in TOOL's own instructions: A without them, B with them.
                  </p>
                  <div style={row}>
                    {labelled(
                      'Claimed savings %',
                      <input
                        className="text-input"
                        type="number"
                        step="any"
                        min="0"
                        max="100"
                        value={claimedSavingsPct}
                        onChange={(e) => setClaimedSavingsPct(e.target.value)}
                      />,
                    )}
                    {labelled(
                      'Max solve drop (pp)',
                      <input
                        className="text-input"
                        type="number"
                        step="any"
                        min="0"
                        max="100"
                        value={maxDropPp}
                        onChange={(e) => setMaxDropPp(e.target.value)}
                      />,
                    )}
                    <button
                      className="btn"
                      type="button"
                      disabled={claimBusy || !claimedSavingsPct.trim()}
                      onClick={() => void checkClaim(run.id)}
                    >
                      {claimBusy ? 'Checking…' : 'Check claim'}
                    </button>
                  </div>
                  {claimError && (
                    <p role="alert">
                      <strong>Claim check problem:</strong> {claimError}
                    </p>
                  )}
                  {claimReport && (
                    <div role="status">
                      <p>
                        <strong>Verdict:</strong> {VERDICT_LABEL[claimReport.verdict]}
                        {claimReport.matched_tasks != null && ` (${claimReport.matched_tasks} matched tasks)`}
                      </p>
                      {claimReport.reason && <p>{claimReport.reason}</p>}
                      <p>
                        {claimReport.differs.length
                          ? `A (baseline): ${armHad(claimReport, 'a')}. B: ${armHad(claimReport, 'b')}.`
                          : 'A (baseline) and B have the same settings.'}
                      </p>
                      {!!claimReport.left_out_tasks && (
                        <p>
                          Tasks left out of both arms: {claimReport.left_out_tasks}. A trial of theirs was not graded,
                          ended in an error or is missing. Their tokens and cost are not in these figures.
                        </p>
                      )}
                      {claimReport.arm_a && claimReport.arm_b && (
                        <>
                          <p>
                            <strong>Tokens:</strong> A {claimReport.arm_a.total_tokens} · B{' '}
                            {claimReport.arm_b.total_tokens}
                            {claimReport.upper_bound && ' (upper bounds: usage was not reported for some calls)'}
                          </p>
                          {claimReport.overall_token_savings_pct != null && (
                            <p>
                              <strong>Token savings of B against A:</strong>{' '}
                              {claimReport.overall_token_savings_pct.toFixed(1)}%
                              {claimReport.token_savings_pct_ci_95 &&
                                ` (95% CI: [${claimReport.token_savings_pct_ci_95[0].toFixed(1)}%, ${claimReport.token_savings_pct_ci_95[1].toFixed(1)}%])`}
                            </p>
                          )}
                          <p>
                            <strong>Cost per solved task:</strong> A {claimCost(claimReport, claimReport.arm_a)} · B{' '}
                            {claimCost(claimReport, claimReport.arm_b)}
                          </p>
                          <p className="mono">
                            <strong>Digest:</strong> {claimReport.eval_digest?.slice(0, 16)}
                          </p>
                        </>
                      )}
                    </div>
                  )}
                </section>
              </>
            )}
          </div>
        )}

        <div className="card">
          <h3 className="card-title">Limits of this test</h3>
          <p>25 short tasks: useful for spotting big changes, not a ranking of models.</p>
          <p>
            Claims made elsewhere that have not been reproduced here: a 57% figure for MiniMax and an 87% figure for
            HarnessMM. Not reproduced yet.
          </p>
        </div>

        <div className="card">
          <h3 className="card-title">Earlier runs</h3>
          <div role="status">
            {runsLost && (
              <p>
                Earlier runs could not be read.{runs && ' What is shown is from the last time it was read.'}{' '}
                <button type="button" className="btn sm" onClick={() => { setError(''); void loadRuns().catch(fail); }}>Try again</button>
              </p>
            )}
            {!runs && !runsLost && <p>Reading earlier runs…</p>}
          </div>
          {runs && runs.length === 0 && <p>No runs yet.</p>}
          <ul style={{ listStyle: 'none', padding: 0 }}>
            {(runs ?? []).map((r) => (
              <li key={r.id} style={row}>
                <span style={{ flex: 1 }}>
                  {new Date(r.created_at).toLocaleString()} · {r.provider}: {r.model_id} ·{' '}
                  {r.measured ? (STATUS[r.status ?? ''] ?? r.status) : 'Not measured (older version)'}
                </span>
                {r.measured && (
                  <button className="btn sm" onClick={() => void act(() => show(r.id))}>
                    Show
                  </button>
                )}
              </li>
            ))}
          </ul>
        </div>

        <div className="card">
          <h3 className="card-title">Stored runs side by side</h3>
          <p>
            Runs can only be compared when they used the same task set and grader version, so they are grouped by these.
            No winner is named across runs.
          </p>
          <div role="status">
            {tableLost && (
              <p>
                This table was not read.{table && ' What is shown is from the last time it was read.'}{' '}
                <button type="button" className="btn sm" onClick={() => void loadTable()}>Read again</button>
              </p>
            )}
            {!table && !tableLost && <p>Reading the table…</p>}
          </div>
          {table && table.runs.length === 0 && <p>No finished runs yet.</p>}
          {table?.more && <p>Only the newest {table.runs.length} runs are shown. There are more.</p>}
          {comparable(table?.runs ?? []).map((group) => (
            <section key={group.key}>
              <h4 style={{ margin: '12px 0 8px' }}>{group.title}</h4>
              <div style={scroll}>
                <table className="data-table">
                  <thead>
                    <tr>
                      <th>Run</th>
                      <th>Model</th>
                      <th>Arm and setting</th>
                      <th>Solved / graded</th>
                      <th>Cost per solved task (one trial)</th>
                      <th>Median time per trial</th>
                    </tr>
                  </thead>
                  <tbody>
                    {group.runs.flatMap((r) =>
                      r.arms.map((a) => (
                        <tr key={`${r.id} ${a.arm}`}>
                          <td>
                            {new Date(r.created_at).toLocaleString()} · {STATUS[r.status] ?? r.status}
                            {r.status !== 'done' && ' · Partial results'}
                            {r.unreadable > 0 && ` · ${r.unreadable} trials could not be read`}
                          </td>
                          <td>
                            {r.provider ?? 'not recorded'}: {r.model_id ?? 'not recorded'}
                          </td>
                          <td>
                            {a.arm} · {armSetting(r, a)}
                          </td>
                          <td className="mono">
                            {a.solved} / {a.graded}
                          </td>
                          <td className="mono">{tableCost(r, a)}</td>
                          <td className="mono">{a.median_ms == null ? 'none' : `${Math.round(a.median_ms)} ms`}</td>
                        </tr>
                      )),
                    )}
                  </tbody>
                </table>
              </div>
            </section>
          ))}
        </div>
      </div>
    </div>
  );
}
