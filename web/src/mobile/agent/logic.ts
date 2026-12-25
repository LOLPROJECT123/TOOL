import type { Recent } from '../shell/entries';

// Pure types, normalizers, and formatting helpers for the Agent tab.
// Malformed or missing gateway values throw so the UI never fakes 0 or empty state.

export type AgentTabSegment = 'tasks' | 'background' | 'adapters';
export type TaskFilter = 'all' | 'active' | 'blocked' | 'done';

export interface StatusBadge {
  label: string;
  tone: 'neutral' | 'active' | 'ok' | 'warn' | 'danger';
}

export interface OwnerTask {
  id: string;
  title: string;
  reason: string;
  status: string;
  createdAt: string;
}

export interface AgentLifecycle {
  agentId: string;
  label: string;
  state: string;
  detail: string;
  worktree: string | null;
  unseenDone: boolean;
  updatedAt: string;
}

export interface LifecyclesResult {
  blockedCount: number | null;
  doneCount: number | null;
  agents: AgentLifecycle[];
}

export interface BgJob {
  id: string;
  sessionId: string;
  argv: string[];
  state: string;
  exitCode: number | null;
  stdout: string;
  stderr: string;
  startedAt: string;
  finishedAt: string | null;
  timeoutSecs: number | null;
  sandboxMode: string;
  actor: string;
  outcomeRecorded: boolean | null;
  reason: string;
  network: string;
  stoppedBy: string | null;
}

export interface BgJobsResult {
  commands: BgJob[];
  note: string | null;
}

export interface StopBgResult {
  command: BgJob;
  note: string | null;
}

export interface ProbeReport {
  command: string;
  started: boolean;
  exitCode: number | null;
  timedOut: boolean;
  stdout: string;
  stderr: string;
  error: string | null;
  outcomeRecorded: boolean;
  outcomeRecordError: string | null;
  note: string;
}

export interface ExternalAdapterEntry {
  id: string;
  displayName: string;
  npmPackage: string;
  binary: string;
  runnable: boolean;
  reasons: string[];
  probe: ProbeReport | null;
}

export interface SandboxTierInfo {
  tier: string;
  platform: string;
  filesystemConfined: boolean | null;
  networkIsolated: boolean | null;
  verifiedOnPlatform: boolean;
  notes: string;
}

export interface AdaptersResult {
  adapters: ExternalAdapterEntry[];
  sandboxTier: SandboxTierInfo | null;
}

export interface InboxCard {
  id: string;
  title: string;
  summary: string;
  kind: string;
  status: string;
  expiresAt: string;
}

export interface InboxSummary {
  needsYou: number;
  working: number;
  unread: number;
  openCards: InboxCard[];
}

export interface OverviewSummary {
  rosterCount: number;
  inboxCount: number;
}

const isRecord = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);

const asFiniteNumber = (v: unknown): number | null =>
  typeof v === 'number' && Number.isFinite(v) ? v : null;

const asOptionalString = (v: unknown): string | null =>
  typeof v === 'string' ? v : null;

const asOptionalBoolean = (v: unknown): boolean | null =>
  typeof v === 'boolean' ? v : null;

const HIDDEN_WHEN_IDLE = new Set(['grok fast verifier', 'muse coordinator']);

export function isVisibleAgent(agent: AgentLifecycle): boolean {
  if (agent.state !== 'idle') return true;
  return !HIDDEN_WHEN_IDLE.has(agent.label.trim().toLowerCase());
}

export function normalizeOwnerTasks(raw: unknown): OwnerTask[] {
  if (!isRecord(raw) || !Array.isArray(raw.owner_tasks)) {
    throw new Error('Could not read steps for you from the gateway.');
  }
  return raw.owner_tasks.map((item) => {
    if (!isRecord(item) || typeof item.id !== 'string' || typeof item.title !== 'string') {
      throw new Error('A step entry is missing required fields.');
    }
    return {
      id: item.id,
      title: item.title,
      reason: typeof item.reason === 'string' ? item.reason : '',
      status: typeof item.status === 'string' ? item.status : 'unknown',
      createdAt: typeof item.created_at === 'string' ? item.created_at : '',
    };
  });
}

export function normalizeLifecycles(raw: unknown): LifecyclesResult {
  if (!isRecord(raw) || !Array.isArray(raw.agents)) {
    throw new Error('Could not read agents from the gateway.');
  }
  const agents = raw.agents.map((item) => {
    if (!isRecord(item) || typeof item.agent_id !== 'string') {
      throw new Error('An agent entry is missing required fields.');
    }
    return {
      agentId: item.agent_id,
      label: typeof item.label === 'string' && item.label.trim() ? item.label : item.agent_id,
      state: typeof item.state === 'string' ? item.state : 'unknown',
      detail: typeof item.detail === 'string' ? item.detail : '',
      worktree: asOptionalString(item.worktree),
      unseenDone: item.unseen_done === true,
      updatedAt: typeof item.updated_at === 'string' ? item.updated_at : '',
    };
  });
  return {
    blockedCount: asFiniteNumber(raw.blocked_count),
    doneCount: asFiniteNumber(raw.done_count),
    agents,
  };
}

function normalizeOneBgJob(item: unknown): BgJob {
  if (!isRecord(item) || typeof item.id !== 'string' || !Array.isArray(item.argv)) {
    throw new Error('Background command entry is missing required fields.');
  }
  const argv = item.argv.filter((a): a is string => typeof a === 'string');
  return {
    id: item.id,
    sessionId: typeof item.session_id === 'string' ? item.session_id : '',
    argv,
    state: typeof item.state === 'string' ? item.state : 'unknown',
    exitCode: asFiniteNumber(item.exit_code),
    stdout: typeof item.stdout === 'string' ? item.stdout : '',
    stderr: typeof item.stderr === 'string' ? item.stderr : '',
    startedAt: typeof item.started_at === 'string' ? item.started_at : '',
    finishedAt: asOptionalString(item.finished_at),
    timeoutSecs: asFiniteNumber(item.timeout_secs),
    sandboxMode: typeof item.sandbox_mode === 'string' ? item.sandbox_mode : 'unknown',
    actor: typeof item.actor === 'string' ? item.actor : '',
    outcomeRecorded: asOptionalBoolean(item.outcome_recorded),
    reason: typeof item.reason === 'string' ? item.reason : '',
    network: typeof item.network === 'string' ? item.network : '',
    stoppedBy: asOptionalString(item.stopped_by),
  };
}

export function normalizeBgJobs(raw: unknown): BgJobsResult {
  if (!isRecord(raw) || !Array.isArray(raw.commands)) {
    throw new Error('Could not read background commands from the gateway.');
  }
  return {
    commands: raw.commands.map(normalizeOneBgJob),
    note: asOptionalString(raw.note),
  };
}

export function normalizeStopBgResult(raw: unknown): StopBgResult {
  if (!isRecord(raw) || !isRecord(raw.command)) {
    throw new Error('Could not read stop result from the gateway.');
  }
  return {
    command: normalizeOneBgJob(raw.command),
    note: asOptionalString(raw.note),
  };
}

export function describeStopBgOutcome(job: BgJob): string {
  switch (job.state) {
    case 'stopping':
      return 'Stop requested. Waiting for the command to end…';
    case 'stopped':
      return 'The command has stopped.';
    case 'exited':
      return job.exitCode !== null
        ? `The command already finished (exit code ${job.exitCode}).`
        : 'The command already finished.';
    case 'timed_out':
      return 'The command had already timed out.';
    case 'failed':
      return 'The command had already failed.';
    default:
      return `Command status is now ${statusBadgeForBgState(job.state).label}.`;
  }
}

export function hasStoppingBgJob(commands: BgJob[]): boolean {
  return commands.some((c) => c.state === 'stopping');
}

function normalizeProbe(raw: unknown): ProbeReport | null {
  if (!isRecord(raw)) return null;
  return {
    command: typeof raw.command === 'string' ? raw.command : '',
    started: raw.started === true,
    exitCode: asFiniteNumber(raw.exit_code),
    timedOut: raw.timed_out === true,
    stdout: typeof raw.stdout === 'string' ? raw.stdout : '',
    stderr: typeof raw.stderr === 'string' ? raw.stderr : '',
    error: asOptionalString(raw.error),
    outcomeRecorded: raw.outcome_recorded === true,
    outcomeRecordError: asOptionalString(raw.outcome_record_error),
    note: typeof raw.note === 'string' ? raw.note : '',
  };
}

function normalizeSandboxTier(raw: unknown): SandboxTierInfo | null {
  if (!isRecord(raw) || typeof raw.tier !== 'string') return null;
  return {
    tier: raw.tier,
    platform: typeof raw.platform === 'string' ? raw.platform : 'unknown',
    filesystemConfined: asOptionalBoolean(raw.filesystem_confined),
    networkIsolated: asOptionalBoolean(raw.network_isolated),
    verifiedOnPlatform: raw.verified_on_platform === true,
    notes: typeof raw.notes === 'string' ? raw.notes : '',
  };
}

export function formatSandboxTierName(tier: string): string {
  switch (tier.toLowerCase()) {
    case 'linux_bubblewrap':
      return 'Linux bubblewrap';
    case 'windows_appcontainer':
    case 'appcontainer':
      return 'Windows AppContainer';
    case 'macos_seatbelt':
    case 'seatbelt':
      return 'macOS Seatbelt';
    case 'none':
    case 'unconfined':
      return 'None';
    default: {
      const spaced = tier.replaceAll('_', ' ').trim();
      return spaced ? spaced.charAt(0).toUpperCase() + spaced.slice(1) : 'Unknown';
    }
  }
}

export function formatConfinedLabel(value: boolean | null): string {
  if (value === true) return 'Confined';
  if (value === false) return 'Not confined';
  return 'Not reported';
}

export function formatNetworkLabel(value: boolean | null): string {
  if (value === true) return 'Blocked';
  if (value === false) return 'Not blocked';
  return 'Not reported';
}

export function formatExitCode(state: string, exitCode: number | null): string | null {
  if (exitCode !== null) return `Exit ${exitCode}`;
  if (state === 'exited' || state === 'stopped' || state === 'timed_out' || state === 'failed') {
    return 'Exit code unknown';
  }
  return null;
}

export function normalizeAdapters(raw: unknown): AdaptersResult {
  if (!isRecord(raw) || !Array.isArray(raw.adapters)) {
    throw new Error('Could not read external agents from the gateway.');
  }
  const adapters = raw.adapters.map((entry) => {
    if (!isRecord(entry) || !isRecord(entry.adapter) || !isRecord(entry.availability)) {
      throw new Error('External agent entry is missing required fields.');
    }
    const a = entry.adapter;
    const av = entry.availability;
    if (typeof a.id !== 'string' || typeof a.display_name !== 'string') {
      throw new Error('External agent descriptor is missing required fields.');
    }
    return {
      id: a.id,
      displayName: a.display_name,
      npmPackage: typeof a.npm_package === 'string' ? a.npm_package : '',
      binary: typeof a.binary === 'string' ? a.binary : '',
      runnable: av.runnable === true,
      reasons: Array.isArray(av.reasons)
        ? av.reasons.filter((r): r is string => typeof r === 'string')
        : [],
      probe: normalizeProbe(av.probe),
    };
  });
  return {
    adapters,
    sandboxTier: normalizeSandboxTier(raw.sandbox_tier),
  };
}

export function normalizeInboxSummary(raw: unknown): InboxSummary {
  if (!isRecord(raw) || !isRecord(raw.counts)) {
    throw new Error('Could not check waiting approvals.');
  }
  const needsYou = asFiniteNumber(raw.counts.needs_you);
  const working = asFiniteNumber(raw.counts.working);
  const unread = asFiniteNumber(raw.counts.unread);
  if (needsYou === null || working === null || unread === null) {
    throw new Error('Waiting approval counts could not be read.');
  }
  const openCards: InboxCard[] = Array.isArray(raw.needs_you)
    ? raw.needs_you
        .filter(isRecord)
        .filter((c) => typeof c.id === 'string' && typeof c.title === 'string')
        .map((c) => ({
          id: c.id as string,
          title: c.title as string,
          summary: typeof c.summary === 'string' ? c.summary : '',
          kind: typeof c.kind === 'string' ? c.kind : 'card',
          status: typeof c.status === 'string' ? c.status : 'open',
          expiresAt: typeof c.expires_at === 'string' ? c.expires_at : '',
        }))
    : [];
  return { needsYou, working, unread, openCards };
}

export function normalizeOverview(raw: unknown): OverviewSummary {
  if (!isRecord(raw) || !Array.isArray(raw.roster) || !Array.isArray(raw.inbox)) {
    throw new Error('Could not read agents overview from the gateway.');
  }
  return {
    rosterCount: raw.roster.length,
    inboxCount: raw.inbox.length,
  };
}

export function statusBadgeForLifecycle(state: string): StatusBadge {
  switch (state) {
    case 'working':
      return { label: 'Working', tone: 'active' };
    case 'idle':
      return { label: 'Idle', tone: 'neutral' };
    case 'done':
      return { label: 'Done', tone: 'ok' };
    case 'blocked':
      return { label: 'Blocked', tone: 'warn' };
    default:
      return { label: 'Unknown', tone: 'neutral' };
  }
}

export function statusBadgeForOwnerTask(status: string): StatusBadge {
  switch (status) {
    case 'waiting_for_owner':
      return { label: 'Waiting for you', tone: 'warn' };
    case 'resolved':
      return { label: 'Resolved', tone: 'ok' };
    default:
      return { label: status || 'Unknown', tone: 'neutral' };
  }
}

export function statusBadgeForBgState(state: string): StatusBadge {
  switch (state) {
    case 'starting':
      return { label: 'Starting', tone: 'active' };
    case 'running':
      return { label: 'Running', tone: 'active' };
    case 'stopping':
      return { label: 'Stopping', tone: 'warn' };
    case 'exited':
      return { label: 'Exited', tone: 'ok' };
    case 'stopped':
      return { label: 'Stopped', tone: 'neutral' };
    case 'timed_out':
      return { label: 'Timed out', tone: 'danger' };
    case 'failed':
      return { label: 'Failed', tone: 'danger' };
    default:
      return { label: 'Unknown', tone: 'neutral' };
  }
}

export function isBgJobStoppable(state: string): boolean {
  return state === 'running';
}

export function filterOwnerTasks(tasks: OwnerTask[], filter: TaskFilter): OwnerTask[] {
  switch (filter) {
    case 'all':
      return tasks;
    case 'active':
      return tasks.filter((t) => t.status !== 'resolved');
    case 'blocked':
      return tasks.filter((t) => t.status === 'waiting_for_owner');
    case 'done':
      return tasks.filter((t) => t.status === 'resolved');
  }
}

export function filterLifecycles(agents: AgentLifecycle[], filter: TaskFilter): AgentLifecycle[] {
  const visible = agents.filter(isVisibleAgent);
  switch (filter) {
    case 'all':
      return visible;
    case 'active':
      return visible.filter((a) => a.state === 'working');
    case 'blocked':
      return visible.filter((a) => a.state === 'blocked');
    case 'done':
      return visible.filter((a) => a.state === 'done');
  }
}

export function formatRecents(ownerTasks: OwnerTask[], agents: AgentLifecycle[], limit = 12): Recent[] {
  const combined: Array<{ id: string; title: string; ts: number }> = [];
  for (const t of ownerTasks) {
    const ts = Date.parse(t.createdAt);
    combined.push({
      id: `task:${t.id}`,
      title: t.title,
      ts: Number.isNaN(ts) ? 0 : ts,
    });
  }
  for (const a of agents) {
    if (!isVisibleAgent(a)) continue;
    const ts = Date.parse(a.updatedAt);
    combined.push({
      id: `agent:${a.agentId}`,
      title: a.label,
      ts: Number.isNaN(ts) ? 0 : ts,
    });
  }
  combined.sort((a, b) => b.ts - a.ts);
  return combined.slice(0, Math.max(0, limit)).map(({ id, title }) => ({ id, title }));
}

export function parseRecentItemId(itemId: string | null): { kind: 'task' | 'agent'; id: string } | null {
  if (!itemId) return null;
  if (itemId.startsWith('task:') && itemId.length > 5) {
    return { kind: 'task', id: itemId.slice(5) };
  }
  if (itemId.startsWith('agent:') && itemId.length > 6) {
    return { kind: 'agent', id: itemId.slice(6) };
  }
  return null;
}

export function formatCommand(argv: string[]): string {
  return argv.length > 0 ? argv.join(' ') : '(empty command)';
}

/**
 * For a read that is also polled. `run` always reads; `poll` reads only when no
 * read is still waiting, so a slow answer is not thrown away by the next tick.
 */
export function makePollGate() {
  let waiting = 0;
  const run = async (load: () => Promise<void>) => {
    waiting += 1;
    try {
      await load();
    } finally {
      waiting -= 1;
    }
  };
  const poll = (load: () => Promise<void>) => (waiting === 0 ? run(load) : Promise.resolve());
  return { run, poll };
}

/** A Stop that did not answer with success, until the list settles it. */
export interface StopFailure {
  argv: string[];
  message: string;
  /** A list read after the failure showed the command still running. */
  stillRunning: boolean;
  /** A list can no longer tell, so there is no more polling for it. */
  cannotTell?: boolean;
}

/** One per command, until dismissed or settled. */
export type StopFailures = Record<string, StopFailure>;

export function withFailure(failures: StopFailures, id: string, failure: StopFailure): StopFailures {
  return { ...failures, [id]: failure };
}

export function withoutFailure(failures: StopFailures, id: string): StopFailures {
  if (!(id in failures)) return failures;
  const next = { ...failures };
  delete next[id];
  return next;
}

export function hasEnded(state: string): boolean {
  return state === 'stopped' || state === 'exited' || state === 'timed_out' || state === 'failed';
}

/**
 * The answer to a Stop may be all that was lost. A list read after the failure
 * settles it: an ended command drops its failure, a running one was not stopped.
 */
export function settleStopFailures(
  failures: StopFailures,
  commands: BgJob[],
): { failures: StopFailures; ended: BgJob[] } {
  let next = failures;
  const ended: BgJob[] = [];
  for (const [id, failure] of Object.entries(failures)) {
    const job = commands.find((c) => c.id === id);
    if (job && hasEnded(job.state)) {
      next = withoutFailure(next, id);
      ended.push(job);
      continue;
    }
    // The gateway forgets ended commands after a while.
    // Also a state this page has no name for.
    const cannotTell = !job || !['starting', 'running', 'stopping'].includes(job.state);
    const stillRunning = cannotTell ? failure.stillRunning : job.state === 'running';
    if (cannotTell !== Boolean(failure.cannotTell) || stillRunning !== failure.stillRunning) {
      next = withFailure(next, id, { ...failure, stillRunning, cannotTell });
    }
  }
  return { failures: next, ended };
}

/** Whether to go on reading the list for this failure. */
export const awaitsList = (f: StopFailure): boolean => !f.stillRunning && !f.cannotTell;

/** Names the command, and claims no more than is known. */
export function stopFailureText(failure: StopFailure): string {
  const command = formatCommand(failure.argv);
  return failure.stillRunning
    ? `Could not stop ${command}: ${failure.message}`
    : `Could not confirm that ${command} stopped: ${failure.message}`;
}

export type BgList =
  | { kind: 'loading' }
  | { kind: 'error'; message: string }
  | { kind: 'ready'; data: BgJobsResult; oldBecause?: string };

/** A failed read keeps the last list, marked as old. */
export function afterFailedBgRead(previous: BgList, message: string): BgList {
  return previous.kind === 'ready'
    ? { kind: 'ready', data: previous.data, oldBecause: message }
    : { kind: 'error', message };
}

export function formatTimestamp(iso: string | null): string {
  if (!iso) return 'Not available';
  const parsed = Date.parse(iso);
  if (Number.isNaN(parsed)) return iso;
  return new Date(parsed).toLocaleString();
}
