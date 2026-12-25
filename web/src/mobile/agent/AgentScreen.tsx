import { useCallback, useEffect, useRef, useState } from 'react';
import type { ScreenProps } from '../shell/entries';
import { Icon } from '../shell/icons';
import { switchLayout } from '../shell/layout';
import { getJson, messageOf, postJson } from '../shell/reach';
import { Sheet } from '../shell/Sheet';
import {
  describeStopBgOutcome,
  filterLifecycles,
  filterOwnerTasks,
  formatCommand,
  formatConfinedLabel,
  formatExitCode,
  formatNetworkLabel,
  formatSandboxTierName,
  formatTimestamp,
  hasStoppingBgJob,
  isBgJobStoppable,
  makePollGate,
  normalizeAdapters,
  normalizeBgJobs,
  normalizeInboxSummary,
  normalizeLifecycles,
  normalizeOwnerTasks,
  normalizeStopBgResult,
  parseRecentItemId,
  statusBadgeForBgState,
  statusBadgeForLifecycle,
  statusBadgeForOwnerTask,
  afterFailedBgRead,
  awaitsList,
  settleStopFailures,
  stopFailureText,
  withFailure,
  withoutFailure,
  type BgList,
  type AdaptersResult,
  type StopFailures,
  type AgentLifecycle,
  type AgentTabSegment,
  type BgJob,
  type ExternalAdapterEntry,
  type InboxSummary,
  type LifecyclesResult,
  type OwnerTask,
  type StatusBadge,
  type TaskFilter,
} from './logic';
import './agent.css';

// Circular refresh arrows (distinct from the shell's Recent clock icon).
const REFRESH_ICON =
  'M20 12a8 8 0 1 1-2.34-5.66L20 8.5M20 4v4.5h-4.5';

const STOPPING_POLL_MS = 3000;

type Loadable<T> =
  | { kind: 'loading' }
  | { kind: 'error'; message: string }
  | { kind: 'ready'; data: T };

type DetailSelection =
  | { kind: 'task'; task: OwnerTask }
  | { kind: 'agent'; agent: AgentLifecycle }
  | { kind: 'bg'; job: BgJob }
  | { kind: 'adapter'; adapter: ExternalAdapterEntry };

const SEGMENTS: Array<{ key: AgentTabSegment; label: string }> = [
  { key: 'tasks', label: 'Tasks' },
  { key: 'background', label: 'Background' },
  { key: 'adapters', label: 'External agents' },
];

const FILTERS: Array<{ key: TaskFilter; label: string }> = [
  { key: 'all', label: 'All' },
  { key: 'active', label: 'Active' },
  { key: 'blocked', label: 'Blocked' },
  { key: 'done', label: 'Done' },
];

function Badge({ badge }: { badge: StatusBadge }) {
  return (
    <span className="m-agent-badge" data-tone={badge.tone}>
      {badge.label}
    </span>
  );
}

export default function AgentScreen({ itemId }: ScreenProps) {
  const [segment, setSegment] = useState<AgentTabSegment>('tasks');
  const [filter, setFilter] = useState<TaskFilter>('all');

  const [inbox, setInbox] = useState<Loadable<InboxSummary>>({ kind: 'loading' });
  const [ownerTasks, setOwnerTasks] = useState<Loadable<OwnerTask[]>>({ kind: 'loading' });
  const [lifecycles, setLifecycles] = useState<Loadable<LifecyclesResult>>({ kind: 'loading' });
  const [bgJobs, setBgJobs] = useState<BgList>({ kind: 'loading' });
  const [adapters, setAdapters] = useState<Loadable<AdaptersResult>>({ kind: 'loading' });
  const [lastReadAt, setLastReadAt] = useState<string | null>(null);

  const [detail, setDetail] = useState<DetailSelection | null>(null);
  const [prevItemId, setPrevItemId] = useState<string | null>(itemId);
  const [dismissedItemId, setDismissedItemId] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  // Failed stops, by command id: until dismissed, stopped again, or the list
  // shows that the command ended.
  const [stopFailures, setStopFailures] = useState<StopFailures>({});
  const stopFailuresRef = useRef<StopFailures>({});

  const [confirmStop, setConfirmStop] = useState<BgJob | null>(null);
  // Busy belongs to the command, so closing and reopening the sheet keeps it.
  const [stoppingIds, setStoppingIds] = useState<Record<string, boolean>>({});

  const mountedRef = useRef(true);
  const stoppingRef = useRef<Set<string>>(new Set());
  const openStopIdRef = useRef<string | null>(null);
  const inboxSeqRef = useRef(0);
  const tasksSeqRef = useRef(0);
  const lifecyclesSeqRef = useRef(0);
  const bgJobsSeqRef = useRef(0);
  const adaptersSeqRef = useRef(0);

  if (prevItemId !== itemId) {
    setPrevItemId(itemId);
    if (itemId !== null && dismissedItemId === itemId) {
      setDismissedItemId(null);
    }
  }

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      inboxSeqRef.current += 1;
      tasksSeqRef.current += 1;
      lifecyclesSeqRef.current += 1;
      bgJobsSeqRef.current += 1;
      adaptersSeqRef.current += 1;
    };
  }, []);

  const keepStopFailures = useCallback((next: StopFailures) => {
    stopFailuresRef.current = next;
    setStopFailures(next);
  }, []);

  const markRead = useCallback(() => {
    if (mountedRef.current) setLastReadAt(new Date().toISOString());
  }, []);

  const loadInbox = useCallback(async () => {
    const seq = ++inboxSeqRef.current;
    try {
      const raw = await getJson<unknown>('/api/inbox', 'Could not check waiting approvals.');
      const data = normalizeInboxSummary(raw);
      if (mountedRef.current && inboxSeqRef.current === seq) {
        setInbox({ kind: 'ready', data });
        markRead();
      }
    } catch (e) {
      if (mountedRef.current && inboxSeqRef.current === seq) {
        setInbox({ kind: 'error', message: messageOf(e, 'Could not check waiting approvals.') });
      }
    }
  }, [markRead]);

  const loadOwnerTasks = useCallback(async () => {
    const seq = ++tasksSeqRef.current;
    try {
      const raw = await getJson<unknown>('/api/owner-tasks', 'Could not load steps for you.');
      const data = normalizeOwnerTasks(raw);
      if (mountedRef.current && tasksSeqRef.current === seq) {
        setOwnerTasks({ kind: 'ready', data });
        markRead();
      }
    } catch (e) {
      if (mountedRef.current && tasksSeqRef.current === seq) {
        setOwnerTasks({ kind: 'error', message: messageOf(e, 'Could not load steps for you.') });
      }
    }
  }, [markRead]);

  const loadLifecycles = useCallback(async () => {
    const seq = ++lifecyclesSeqRef.current;
    try {
      const raw = await getJson<unknown>('/api/agents/lifecycle', 'Could not load agents.');
      const data = normalizeLifecycles(raw);
      if (mountedRef.current && lifecyclesSeqRef.current === seq) {
        setLifecycles({ kind: 'ready', data });
        markRead();
      }
    } catch (e) {
      if (mountedRef.current && lifecyclesSeqRef.current === seq) {
        setLifecycles({ kind: 'error', message: messageOf(e, 'Could not load agents.') });
      }
    }
  }, [markRead]);

  const readBgJobs = useCallback(async () => {
    const seq = ++bgJobsSeqRef.current;
    try {
      const raw = await getJson<unknown>('/api/sandbox/bg', 'Could not load background commands.');
      const data = normalizeBgJobs(raw);
      if (mountedRef.current && bgJobsSeqRef.current === seq) {
        setBgJobs({ kind: 'ready', data });
        markRead();
        const settled = settleStopFailures(stopFailuresRef.current, data.commands);
        keepStopFailures(settled.failures);
        for (const job of settled.ended) {
          setNotice(describeStopBgOutcome(job));
          if (openStopIdRef.current === job.id) {
            openStopIdRef.current = null;
            setConfirmStop(null);
          }
        }
      }
    } catch (e) {
      if (mountedRef.current && bgJobsSeqRef.current === seq) {
        const message = messageOf(e, 'Could not load background commands.');
        setBgJobs((prev) => afterFailedBgRead(prev, message));
      }
    }
  }, [markRead, keepStopFailures]);

  const [bgGate] = useState(makePollGate);
  const loadBgJobs = useCallback(() => bgGate.run(readBgJobs), [bgGate, readBgJobs]);

  const loadAdapters = useCallback(async () => {
    const seq = ++adaptersSeqRef.current;
    try {
      const raw = await getJson<unknown>(
        '/api/agents/external/adapters',
        'Could not load external agents.',
      );
      const data = normalizeAdapters(raw);
      if (mountedRef.current && adaptersSeqRef.current === seq) {
        setAdapters({ kind: 'ready', data });
        markRead();
      }
    } catch (e) {
      if (mountedRef.current && adaptersSeqRef.current === seq) {
        setAdapters({ kind: 'error', message: messageOf(e, 'Could not load external agents.') });
      }
    }
  }, [markRead]);

  const refreshAll = useCallback(() => {
    void loadInbox();
    void loadOwnerTasks();
    void loadLifecycles();
    void loadBgJobs();
    void loadAdapters();
  }, [loadInbox, loadOwnerTasks, loadLifecycles, loadBgJobs, loadAdapters]);

  // Initial load: reuse the exact `load*` functions so every throw (including normalize*) is caught.
  useEffect(() => {
    let cancelled = false;
    queueMicrotask(() => {
      if (cancelled || !mountedRef.current) return;
      refreshAll();
    });
    return () => {
      cancelled = true;
    };
  }, [refreshAll]);

  // Poll background commands every few seconds while any command is stopping.
  const anyStopping = bgJobs.kind === 'ready' && hasStoppingBgJob(bgJobs.data.commands);
  // Also while a Stop is unsettled, so that it gets settled.
  const unsettled = Object.values(stopFailures).some(awaitsList);
  useEffect(() => {
    if (!anyStopping && !unsettled) return;
    const timer = window.setInterval(() => {
      void bgGate.poll(readBgJobs);
    }, STOPPING_POLL_MS);
    return () => window.clearInterval(timer);
  }, [anyStopping, unsettled, bgGate, readBgJobs]);

  // Derive detail/error for an incoming `itemId` from the shell's Recent sheet.
  let recentDetail: DetailSelection | null = null;
  let missingRecent: string | null = null;
  if (itemId && dismissedItemId !== itemId) {
    const parsed = parseRecentItemId(itemId);
    if (!parsed) {
      missingRecent = 'That recent item could not be opened.';
    } else if (parsed.kind === 'task' && ownerTasks.kind !== 'loading') {
      if (ownerTasks.kind === 'ready') {
        const found = ownerTasks.data.find((t) => t.id === parsed.id);
        if (found) recentDetail = { kind: 'task', task: found };
        else missingRecent = 'That step is no longer available.';
      }
    } else if (parsed.kind === 'agent' && lifecycles.kind !== 'loading') {
      if (lifecycles.kind === 'ready') {
        const found = lifecycles.data.agents.find((a) => a.agentId === parsed.id);
        if (found) recentDetail = { kind: 'agent', agent: found };
        else missingRecent = 'That agent is no longer available.';
      }
    }
  }
  const activeDetail = detail ?? recentDetail;

  const openStopSheet = (job: BgJob) => {
    openStopIdRef.current = job.id;
    setConfirmStop(job);
  };

  const closeStopSheet = () => {
    openStopIdRef.current = null;
    setConfirmStop(null);
  };

  const performStopBg = async () => {
    if (!confirmStop || stoppingRef.current.has(confirmStop.id)) return;
    const targetId = confirmStop.id;
    const targetArgv = confirmStop.argv;
    stoppingRef.current.add(targetId);
    setStoppingIds((prev) => ({ ...prev, [targetId]: true }));
    keepStopFailures(withoutFailure(stopFailuresRef.current, targetId));
    try {
      const raw = await getJson<unknown>(
        '/api/sandbox/bg/stop',
        'Could not stop the command.',
        postJson({ id: targetId }),
      );
      const { command } = normalizeStopBgResult(raw);
      if (!mountedRef.current) return;
      if (openStopIdRef.current === targetId) closeStopSheet();
      setDetail((prev) => (prev?.kind === 'bg' && prev.job.id === targetId ? null : prev));
      keepStopFailures(withoutFailure(stopFailuresRef.current, targetId));
      setNotice(describeStopBgOutcome(command));
      bgJobsSeqRef.current += 1;
      setBgJobs((prev) => {
        if (prev.kind !== 'ready') return prev;
        return {
          kind: 'ready',
          data: {
            ...prev.data,
            commands: prev.data.commands.map((c) => (c.id === command.id ? command : c)),
          },
        };
      });
      void loadBgJobs();
    } catch (err) {
      if (!mountedRef.current) return;
      const msg = messageOf(err, 'Could not stop the command.');
      const failure = { argv: targetArgv, message: msg, stillRunning: false };
      keepStopFailures(withFailure(stopFailuresRef.current, targetId, failure));
      // Only the answer may be lost: look what became of the command.
      void loadBgJobs();
    } finally {
      stoppingRef.current.delete(targetId);
      if (mountedRef.current) {
        setStoppingIds((prev) => {
          const next = { ...prev };
          delete next[targetId];
          return next;
        });
      }
    }
  };

  const stopBusy = confirmStop !== null && Boolean(stoppingIds[confirmStop.id]);

  const visibleOwnerTasks =
    ownerTasks.kind === 'ready' ? filterOwnerTasks(ownerTasks.data, filter) : [];
  const visibleAgents =
    lifecycles.kind === 'ready' ? filterLifecycles(lifecycles.data.agents, filter) : [];

  return (
    <div className="m-agent">
      <div className="m-agent-toolbar">
        <div className="m-switch m-agent-switch" role="group" aria-label="Agent view">
          {SEGMENTS.map((s) => (
            <button
              key={s.key}
              type="button"
              aria-pressed={segment === s.key}
              onClick={() => setSegment(s.key)}
            >
              {s.label}
            </button>
          ))}
        </div>
        <div className="m-agent-actions">
          <button
            type="button"
            className="m-icon"
            aria-label="Refresh"
            onClick={refreshAll}
          >
            <Icon path={REFRESH_ICON} size={20} />
          </button>
        </div>
      </div>

      <div className="m-agent-read-meta">
        <span>Agents can&apos;t be started from the phone yet.</span>
        {lastReadAt && <span>Last read {formatTimestamp(lastReadAt)}</span>}
      </div>

      {Object.entries(stopFailures).map(([id, failure]) => (
        <div key={id} className="m-agent-note">
          <span className="m-problem" role="alert">
            {stopFailureText(failure)}
          </span>{' '}
          <button
            type="button"
            className="m-text-button"
            onClick={() => keepStopFailures(withoutFailure(stopFailuresRef.current, id))}
          >
            Dismiss
          </button>
        </div>
      ))}

      {notice && (
        <div className="m-agent-note">
          <span role="status">{notice}</span>{' '}
          <button type="button" className="m-text-button" onClick={() => setNotice(null)}>
            Dismiss
          </button>
        </div>
      )}

      {missingRecent && (
        <p className="m-problem" role="alert">
          {missingRecent}
        </p>
      )}

      <section className="m-agent-inbox" aria-label="Waiting on you">
        {inbox.kind === 'loading' && <span>Checking waiting approvals…</span>}
        {inbox.kind === 'error' && (
          <span className="m-problem" role="alert">
            {inbox.message}
          </span>
        )}
        {inbox.kind === 'ready' && (
          <>
            <div className="m-agent-inbox-head">
              <span>
                <strong>{inbox.data.needsYou}</strong> waiting for you ·{' '}
                <strong>{inbox.data.working}</strong> working
              </span>
              {inbox.data.needsYou > 0 && (
                <button
                  type="button"
                  className="m-text-button"
                  onClick={() => switchLayout('full')}
                >
                  Open the full layout
                </button>
              )}
            </div>
            {inbox.data.openCards.length > 0 && (
              <span className="m-agent-inbox-preview">
                Next: {inbox.data.openCards[0].title}
              </span>
            )}
          </>
        )}
      </section>

      {segment === 'tasks' && (
        <>
          <div className="m-agent-filters" role="group" aria-label="Filter tasks">
            {FILTERS.map((f) => (
              <button
                key={f.key}
                type="button"
                className={filter === f.key ? 'm-pill m-strong' : 'm-pill'}
                aria-pressed={filter === f.key}
                onClick={() => setFilter(f.key)}
              >
                {f.label}
              </button>
            ))}
          </div>

          <section className="m-agent-section" aria-label="Steps only you can do">
            <div className="m-agent-section-head">
              <h2>Steps only you can do</h2>
              <span className="m-agent-count">Kept until TOOL restarts</span>
            </div>
            {ownerTasks.kind === 'loading' && (
              <p className="m-agent-empty">Loading steps for you…</p>
            )}
            {ownerTasks.kind === 'error' && (
              <p className="m-problem" role="alert">
                {ownerTasks.message}
              </p>
            )}
            {ownerTasks.kind === 'ready' && visibleOwnerTasks.length === 0 && (
              <p className="m-agent-empty">
                {ownerTasks.data.length === 0
                  ? 'No steps waiting for you right now.'
                  : 'No steps match this filter.'}
              </p>
            )}
            {ownerTasks.kind === 'ready' && visibleOwnerTasks.length > 0 && (
              <ul className="m-agent-list">
                {visibleOwnerTasks.map((task) => (
                  <li key={task.id} className="m-agent-card">
                    <button
                      type="button"
                      className="m-agent-row-btn"
                      onClick={() => setDetail({ kind: 'task', task })}
                    >
                      <div className="m-agent-row-top">
                        <span className="m-agent-title">{task.title}</span>
                        <Badge badge={statusBadgeForOwnerTask(task.status)} />
                      </div>
                      {task.reason && <span className="m-agent-sub">{task.reason}</span>}
                      <span className="m-agent-meta">{formatTimestamp(task.createdAt)}</span>
                    </button>
                  </li>
                ))}
              </ul>
            )}
          </section>

          <section className="m-agent-section" aria-label="Agents">
            <div className="m-agent-section-head">
              <h2>Agents</h2>
              <span className="m-agent-count">Last status reported</span>
            </div>
            {lifecycles.kind === 'loading' && <p className="m-agent-empty">Loading agents…</p>}
            {lifecycles.kind === 'error' && (
              <p className="m-problem" role="alert">
                {lifecycles.message}
              </p>
            )}
            {lifecycles.kind === 'ready' && visibleAgents.length === 0 && (
              <p className="m-agent-empty">
                {filter === 'all'
                  ? 'No active agents reported.'
                  : 'No agents match this filter.'}
              </p>
            )}
            {lifecycles.kind === 'ready' && visibleAgents.length > 0 && (
              <ul className="m-agent-list">
                {visibleAgents.map((agent) => (
                  <li key={agent.agentId} className="m-agent-card">
                    <button
                      type="button"
                      className="m-agent-row-btn"
                      onClick={() => setDetail({ kind: 'agent', agent })}
                    >
                      <div className="m-agent-row-top">
                        <span className="m-agent-title">{agent.label}</span>
                        <Badge badge={statusBadgeForLifecycle(agent.state)} />
                      </div>
                      {agent.detail && <span className="m-agent-sub">{agent.detail}</span>}
                      <span className="m-agent-meta">{formatTimestamp(agent.updatedAt)}</span>
                    </button>
                  </li>
                ))}
              </ul>
            )}
          </section>
        </>
      )}

      {segment === 'background' && (
        <section className="m-agent-section" aria-label="Background commands">
          {bgJobs.kind === 'loading' && (
            <p className="m-agent-empty">Loading background commands…</p>
          )}
          {bgJobs.kind === 'error' && (
            <p className="m-problem" role="alert">
              {bgJobs.message}
            </p>
          )}
          {bgJobs.kind === 'ready' && (
            <>
              {bgJobs.oldBecause && (
                <p className="m-problem" role="alert">
                  {bgJobs.oldBecause} This list is old.
                </p>
              )}
              {bgJobs.data.note && <p className="m-agent-note">{bgJobs.data.note}</p>}
              {bgJobs.data.commands.length === 0 ? (
                <p className="m-agent-empty">No background commands are running or recorded.</p>
              ) : (
                <ul className="m-agent-list">
                  {bgJobs.data.commands.map((job) => {
                    const exitLabel = formatExitCode(job.state, job.exitCode);
                    return (
                      <li key={job.id} className="m-agent-card">
                        <button
                          type="button"
                          className="m-agent-row-btn"
                          onClick={() => setDetail({ kind: 'bg', job })}
                        >
                          <div className="m-agent-row-top">
                            <span className="m-agent-mono">{formatCommand(job.argv)}</span>
                            <Badge badge={statusBadgeForBgState(job.state)} />
                          </div>
                          <span className="m-agent-meta">
                            Started by: {job.actor || 'Unknown'}
                            {exitLabel ? ` · ${exitLabel}` : ''}
                          </span>
                        </button>
                        {isBgJobStoppable(job.state) && (
                          <div className="m-agent-card-foot">
                            <button
                              type="button"
                              className="m-agent-danger-btn"
                              aria-label={`Stop ${formatCommand(job.argv)}`}
                              onClick={() => openStopSheet(job)}
                            >
                              Stop
                            </button>
                          </div>
                        )}
                      </li>
                    );
                  })}
                </ul>
              )}
            </>
          )}
        </section>
      )}

      {segment === 'adapters' && (
        <section className="m-agent-section" aria-label="External agents">
          {adapters.kind === 'loading' && (
            <p className="m-agent-empty">Loading external agents…</p>
          )}
          {adapters.kind === 'error' && (
            <p className="m-problem" role="alert">
              {adapters.message}
            </p>
          )}
          {adapters.kind === 'ready' && (
            <>
              {adapters.data.sandboxTier && (
                <div className="m-agent-tier">
                  <strong>
                    Sandbox: {formatSandboxTierName(adapters.data.sandboxTier.tier)}
                  </strong>
                  <span>
                    Platform: {adapters.data.sandboxTier.platform} · Files:{' '}
                    {formatConfinedLabel(adapters.data.sandboxTier.filesystemConfined)} · Network:{' '}
                    {formatNetworkLabel(adapters.data.sandboxTier.networkIsolated)}
                  </span>
                  {!adapters.data.sandboxTier.verifiedOnPlatform && (
                    <span className="m-agent-meta">
                      Not verified on this computer.
                    </span>
                  )}
                  {adapters.data.sandboxTier.notes && (
                    <span className="m-agent-meta">{adapters.data.sandboxTier.notes}</span>
                  )}
                </div>
              )}
              {adapters.data.adapters.length === 0 ? (
                <p className="m-agent-empty">No external agents are reported.</p>
              ) : (
                <ul className="m-agent-list">
                  {adapters.data.adapters.map((adapter) => (
                    <li key={adapter.id} className="m-agent-card">
                      <button
                        type="button"
                        className="m-agent-row-btn"
                        onClick={() => setDetail({ kind: 'adapter', adapter })}
                      >
                        <div className="m-agent-row-top">
                          <span className="m-agent-title">{adapter.displayName}</span>
                          <Badge
                            badge={
                              adapter.runnable
                                ? { label: 'Can run', tone: 'ok' }
                                : { label: 'Cannot run here', tone: 'warn' }
                            }
                          />
                        </div>
                        <span className="m-agent-mono">{adapter.npmPackage || adapter.binary}</span>
                        {adapter.reasons.length > 0 && (
                          <span className="m-agent-sub">{adapter.reasons[0]}</span>
                        )}
                      </button>
                    </li>
                  ))}
                </ul>
              )}
            </>
          )}
        </section>
      )}

      {confirmStop && (
        <Sheet title="Stop background command?" onClose={closeStopSheet}>
          <div className="m-scroll">
            <p>This will request stopping this command and everything it started.</p>
            <pre className="m-agent-pre">{formatCommand(confirmStop.argv)}</pre>
            {stopFailures[confirmStop.id] && (
              <p className="m-problem" role="alert">
                {stopFailureText(stopFailures[confirmStop.id])}
              </p>
            )}
            <div className="m-agent-sheet-actions">
              <button type="button" className="m-pill" onClick={closeStopSheet}>
                {stopBusy ? 'Close' : 'Keep running'}
              </button>
              <button
                type="button"
                className="m-agent-danger-btn"
                disabled={stopBusy}
                onClick={() => void performStopBg()}
              >
                {stopBusy ? 'Stopping…' : 'Stop command'}
              </button>
            </div>
          </div>
        </Sheet>
      )}

      {activeDetail && (
        <Sheet
          title={
            activeDetail.kind === 'task'
              ? activeDetail.task.title
              : activeDetail.kind === 'agent'
                ? activeDetail.agent.label
                : activeDetail.kind === 'bg'
                  ? 'Background command'
                  : activeDetail.adapter.displayName
          }
          onClose={() => {
            if (itemId && !detail) setDismissedItemId(itemId);
            setDetail(null);
          }}
        >
          <div className="m-scroll">
            {activeDetail.kind === 'task' && (
              <dl className="m-agent-dl">
                <div className="m-agent-dl-row">
                  <dt>Status</dt>
                  <dd>
                    <Badge badge={statusBadgeForOwnerTask(activeDetail.task.status)} />
                  </dd>
                </div>
                <div className="m-agent-dl-row">
                  <dt>Details</dt>
                  <dd>{activeDetail.task.reason || 'None provided'}</dd>
                </div>
                <div className="m-agent-dl-row">
                  <dt>Created</dt>
                  <dd>{formatTimestamp(activeDetail.task.createdAt)}</dd>
                </div>
                <div className="m-agent-dl-row">
                  <dt>Storage</dt>
                  <dd>Kept until TOOL restarts.</dd>
                </div>
              </dl>
            )}

            {activeDetail.kind === 'agent' && (
              <dl className="m-agent-dl">
                <div className="m-agent-dl-row">
                  <dt>Last status reported</dt>
                  <dd>
                    <Badge badge={statusBadgeForLifecycle(activeDetail.agent.state)} />
                  </dd>
                </div>
                <div className="m-agent-dl-row">
                  <dt>Details</dt>
                  <dd>{activeDetail.agent.detail || 'None reported'}</dd>
                </div>
                <div className="m-agent-dl-row">
                  <dt>Updated</dt>
                  <dd>{formatTimestamp(activeDetail.agent.updatedAt)}</dd>
                </div>
                {activeDetail.agent.worktree && (
                  <div className="m-agent-dl-row">
                    <dt>Folder</dt>
                    <dd className="m-agent-mono">{activeDetail.agent.worktree}</dd>
                  </div>
                )}
                <div className="m-agent-dl-row">
                  <dt>Agent ID</dt>
                  <dd className="m-agent-mono">{activeDetail.agent.agentId}</dd>
                </div>
              </dl>
            )}

            {activeDetail.kind === 'bg' && (
              <>
                <dl className="m-agent-dl">
                  <div className="m-agent-dl-row">
                    <dt>Status</dt>
                    <dd>
                      <Badge badge={statusBadgeForBgState(activeDetail.job.state)} />
                    </dd>
                  </div>
                  <div className="m-agent-dl-row">
                    <dt>Command</dt>
                    <dd>
                      <pre className="m-agent-pre">{formatCommand(activeDetail.job.argv)}</pre>
                    </dd>
                  </div>
                  <div className="m-agent-dl-row">
                    <dt>Started by</dt>
                    <dd>{activeDetail.job.actor || 'Unknown'}</dd>
                  </div>
                  <div className="m-agent-dl-row">
                    <dt>Sandbox mode</dt>
                    <dd>{activeDetail.job.sandboxMode}</dd>
                  </div>
                  <div className="m-agent-dl-row">
                    <dt>Started</dt>
                    <dd>{formatTimestamp(activeDetail.job.startedAt)}</dd>
                  </div>
                  {activeDetail.job.finishedAt && (
                    <div className="m-agent-dl-row">
                      <dt>Finished</dt>
                      <dd>{formatTimestamp(activeDetail.job.finishedAt)}</dd>
                    </div>
                  )}
                  {formatExitCode(activeDetail.job.state, activeDetail.job.exitCode) && (
                    <div className="m-agent-dl-row">
                      <dt>Exit code</dt>
                      <dd>
                        {activeDetail.job.exitCode !== null
                          ? activeDetail.job.exitCode
                          : 'Unknown'}
                      </dd>
                    </div>
                  )}
                  {activeDetail.job.outcomeRecorded === false && (
                    <div className="m-agent-dl-row">
                      <dt>Audit log</dt>
                      <dd className="m-problem">Outcome could not be recorded.</dd>
                    </div>
                  )}
                  {activeDetail.job.reason && (
                    <div className="m-agent-dl-row">
                      <dt>Note</dt>
                      <dd>{activeDetail.job.reason}</dd>
                    </div>
                  )}
                  {activeDetail.job.stdout && (
                    <div className="m-agent-dl-row">
                      <dt>Output</dt>
                      <dd>
                        <pre className="m-agent-pre">{activeDetail.job.stdout}</pre>
                      </dd>
                    </div>
                  )}
                  {activeDetail.job.stderr && (
                    <div className="m-agent-dl-row">
                      <dt>Error output</dt>
                      <dd>
                        <pre className="m-agent-pre">{activeDetail.job.stderr}</pre>
                      </dd>
                    </div>
                  )}
                </dl>
                {isBgJobStoppable(activeDetail.job.state) && (
                  <div className="m-agent-sheet-actions">
                    <button
                      type="button"
                      className="m-agent-danger-btn"
                      onClick={() => openStopSheet(activeDetail.job)}
                    >
                      Stop command
                    </button>
                  </div>
                )}
              </>
            )}

            {activeDetail.kind === 'adapter' && (
              <dl className="m-agent-dl">
                <div className="m-agent-dl-row">
                  <dt>Status</dt>
                  <dd>
                    <Badge
                      badge={
                        activeDetail.adapter.runnable
                          ? { label: 'Can run', tone: 'ok' }
                          : { label: 'Cannot run here', tone: 'warn' }
                      }
                    />
                  </dd>
                </div>
                <div className="m-agent-dl-row">
                  <dt>Package</dt>
                  <dd className="m-agent-mono">{activeDetail.adapter.npmPackage || 'Not specified'}</dd>
                </div>
                <div className="m-agent-dl-row">
                  <dt>Command</dt>
                  <dd className="m-agent-mono">{activeDetail.adapter.binary || 'Not specified'}</dd>
                </div>
                {activeDetail.adapter.reasons.length > 0 && (
                  <div className="m-agent-dl-row">
                    <dt>Why</dt>
                    <dd>
                      <ul className="m-agent-reasons">
                        {activeDetail.adapter.reasons.map((r, i) => (
                          <li key={i}>{r}</li>
                        ))}
                      </ul>
                    </dd>
                  </div>
                )}
                {activeDetail.adapter.probe && (
                  <div className="m-agent-dl-row">
                    <dt>Last check</dt>
                    <dd>
                      <span className="m-agent-mono">{activeDetail.adapter.probe.command}</span>
                      <p className="m-agent-sub">{activeDetail.adapter.probe.note}</p>
                    </dd>
                  </div>
                )}
              </dl>
            )}
          </div>
        </Sheet>
      )}
    </div>
  );
}
