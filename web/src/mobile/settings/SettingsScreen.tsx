import { useCallback, useEffect, useRef, useState } from 'react';
import type { ScreenProps } from '../shell/entries';
import { Icon } from '../shell/icons';
import { getJson, messageOf, postJson } from '../shell/reach';
import { Sheet } from '../shell/Sheet';
import { LOCK_RULES, LOCK_WORDS } from '../../components/privacyLevel';
import { AirplaneSwitch } from '../../components/AirplaneSwitch';
import { OwnCommandsCard } from '../../components/OwnCommandsCard';
import { onShownAgain } from '../../components/shownAgain';
import { MemoryNotes } from './memory/MemoryNotes';
import {
  formatCount,
  formatTimestamp,
  formatTraceSummary,
  formatUsd,
  localOnlyStateLabel,
  mergeBudgetSummary,
  normalizeHealth,
  normalizeLocalOnly,
  normalizePrincipals,
  normalizeSpendSummary,
  normalizeTraceStatus,
  normalizeVersion,
  summarizePrincipals,
  traceStateLabel,
  type HealthInfo,
  type LocalOnlyStatus,
  type PrincipalItem,
  type SpendSummary,
  type TraceStatus,
  type VersionInfo,
} from './logic';
import './settings.css';

const CHEVRON_RIGHT = 'M9 18l6-6-6-6';

interface SectionState<T> {
  loading: boolean;
  data: T | null;
  error: string | null;
}

const initial = <T,>(): SectionState<T> => ({ loading: true, data: null, error: null });

export default function SettingsScreen({ itemId }: ScreenProps) {
  const [localOnly, setLocalOnly] = useState<SectionState<LocalOnlyStatus>>(initial);
  const [trace, setTrace] = useState<SectionState<TraceStatus>>(initial);
  const [traceBusy, setTraceBusy] = useState(false);
  const [traceNotice, setTraceNotice] = useState<string | null>(null);
  const [traceError, setTraceError] = useState<string | null>(null);

  const [principals, setPrincipals] = useState<SectionState<PrincipalItem[]>>(initial);
  const [principalsOpen, setPrincipalsOpen] = useState(false);
  const [ownCommandsOpen, setOwnCommandsOpen] = useState(false);
  // `/memory` comes in with the notes already asked for.
  const [memoryOpen, setMemoryOpen] = useState(itemId === 'memory');
  const commandsRef = useRef<HTMLDivElement>(null);
  /** Said in the sheet while a save is on its way, and on the screen after leaving one. */
  const [commandsNote, setCommandsNote] = useState<'saving' | 'left' | null>(null);

  // The card does not say when its save ends, so its button is looked at.
  useEffect(() => {
    if (commandsNote !== 'saving') return;
    const timer = window.setInterval(() => {
      const form = commandsRef.current?.querySelector('form');
      if (!form?.querySelector<HTMLButtonElement>('button[type="submit"]')?.disabled) setCommandsNote(null);
    }, 300);
    return () => window.clearInterval(timer);
  }, [commandsNote]);

  // The card's form says what is in it: a Save button that is off is saving.
  const closeCommands = () => {
    const form = commandsRef.current?.querySelector('form');
    const saving = form?.querySelector<HTMLButtonElement>('button[type="submit"]')?.disabled;
    if (saving && commandsNote !== 'saving') return setCommandsNote('saving');
    const written = [...(form?.querySelectorAll<HTMLInputElement>('input, textarea') ?? [])].some((f) => f.value.trim());
    if (!saving && written && !window.confirm('Close without saving? What you wrote is lost.')) return;
    setCommandsNote(saving ? 'left' : null);
    setOwnCommandsOpen(false);
  };

  const [spend, setSpend] = useState<SectionState<SpendSummary>>(initial);
  const [version, setVersion] = useState<SectionState<VersionInfo>>(initial);
  const [health, setHealth] = useState<SectionState<HealthInfo>>(initial);

  const mountedRef = useRef(true);
  const localOnlySeqRef = useRef(0);
  const traceSeqRef = useRef(0);
  const principalsSeqRef = useRef(0);
  const spendSeqRef = useRef(0);
  const aboutSeqRef = useRef(0);
  const traceBusyRef = useRef(false);

  const refreshLocalOnly = useCallback(async () => {
    const seq = ++localOnlySeqRef.current;
    setLocalOnly((s) => ({ ...s, loading: true, error: null }));
    try {
      const raw = await getJson<unknown>('/api/settings/local-only', 'Could not read Local Only setting');
      const parsed = normalizeLocalOnly(raw);
      if (!parsed) throw new Error('Local Only response could not be read.');
      if (!mountedRef.current || seq !== localOnlySeqRef.current) return;
      setLocalOnly({ loading: false, data: parsed, error: null });
    } catch (e) {
      if (!mountedRef.current || seq !== localOnlySeqRef.current) return;
      setLocalOnly({ loading: false, data: null, error: messageOf(e, 'Could not read Local Only setting.') });
    }
  }, []);

  const refreshTrace = useCallback(async (allowWhileBusy = false) => {
    if (!allowWhileBusy && traceBusyRef.current) return;
    const seq = ++traceSeqRef.current;
    setTrace((s) => ({ ...s, loading: true, error: null }));
    try {
      const raw = await getJson<unknown>('/api/trace/status', 'Could not read timing status');
      const parsed = normalizeTraceStatus(raw);
      if (!parsed) throw new Error('Timing status could not be read.');
      if (!mountedRef.current || seq !== traceSeqRef.current) return;
      setTrace({ loading: false, data: parsed, error: null });
    } catch (e) {
      if (!mountedRef.current || seq !== traceSeqRef.current) return;
      setTrace({ loading: false, data: null, error: messageOf(e, 'Could not read timing status.') });
    }
  }, []);

  const refreshPrincipals = useCallback(async () => {
    const seq = ++principalsSeqRef.current;
    setPrincipals((s) => ({ ...s, loading: true, error: null }));
    try {
      const raw = await getJson<unknown>('/api/principals', 'Could not read paired devices and agents');
      const parsed = normalizePrincipals(raw);
      if (!parsed) throw new Error('Paired devices list could not be read.');
      if (!mountedRef.current || seq !== principalsSeqRef.current) return;
      setPrincipals({ loading: false, data: parsed, error: null });
    } catch (e) {
      if (!mountedRef.current || seq !== principalsSeqRef.current) return;
      setPrincipals({ loading: false, data: null, error: messageOf(e, 'Could not read paired devices and agents.') });
    }
  }, []);

  const refreshPrivacy = useCallback(async () => {
    if (!traceBusyRef.current) {
      setTraceNotice(null);
      setTraceError(null);
    }
    await Promise.all([refreshLocalOnly(), refreshTrace(), refreshPrincipals()]);
  }, [refreshLocalOnly, refreshTrace, refreshPrincipals]);

  const refreshSpend = useCallback(async () => {
    const seq = ++spendSeqRef.current;
    setSpend((s) => ({ ...s, loading: true, error: null }));
    const [summaryRes, budgetsRes] = await Promise.allSettled([
      getJson<unknown>('/api/spend/summary', 'Could not read spend summary'),
      getJson<unknown>('/api/usage/budgets', 'Could not read usage budgets'),
    ]);
    if (!mountedRef.current || seq !== spendSeqRef.current) return;
    const parsedSummary = summaryRes.status === 'fulfilled' ? normalizeSpendSummary(summaryRes.value) : null;
    const parsedBudgets = budgetsRes.status === 'fulfilled' ? normalizeSpendSummary(budgetsRes.value) : null;
    const merged = mergeBudgetSummary(parsedSummary, parsedBudgets);
    if (merged) {
      setSpend({ loading: false, data: merged, error: null });
      return;
    }
    const reason =
      summaryRes.status === 'rejected'
        ? messageOf(summaryRes.reason, 'Spend summary could not be read.')
        : budgetsRes.status === 'rejected'
          ? messageOf(budgetsRes.reason, 'Usage budgets could not be read.')
          : 'Spend and budget data could not be read.';
    setSpend({ loading: false, data: null, error: reason });
  }, []);

  const refreshAbout = useCallback(async () => {
    const seq = ++aboutSeqRef.current;
    setVersion((s) => ({ ...s, loading: true, error: null }));
    setHealth((s) => ({ ...s, loading: true, error: null }));
    const [verRes, healthRes] = await Promise.allSettled([
      getJson<unknown>('/api/version', 'Could not read gateway version'),
      getJson<unknown>('/api/health', 'Could not read gateway health'),
    ]);
    if (!mountedRef.current || seq !== aboutSeqRef.current) return;
    if (verRes.status === 'fulfilled') {
      const parsed = normalizeVersion(verRes.value);
      setVersion(parsed ? { loading: false, data: parsed, error: null } : { loading: false, data: null, error: 'Version could not be read.' });
    } else {
      setVersion({ loading: false, data: null, error: messageOf(verRes.reason, 'Could not read gateway version.') });
    }
    if (healthRes.status === 'fulfilled') {
      const parsed = normalizeHealth(healthRes.value);
      setHealth(parsed ? { loading: false, data: parsed, error: null } : { loading: false, data: null, error: 'Health status could not be read.' });
    } else {
      setHealth({ loading: false, data: null, error: messageOf(healthRes.reason, 'Could not read gateway health.') });
    }
  }, []);

  useEffect(() => {
    let cancelled = false;
    mountedRef.current = true;
    void Promise.resolve().then(() => {
      if (cancelled || !mountedRef.current) return;
      void refreshLocalOnly();
      void refreshTrace();
      void refreshPrincipals();
      void refreshSpend();
      void refreshAbout();
    });
    // Coming back to the screen: the switches may have been turned meanwhile.
    const stopLooking = onShownAgain(() => void refreshLocalOnly());
    return () => {
      stopLooking();
      cancelled = true;
      mountedRef.current = false;
      localOnlySeqRef.current += 1;
      traceSeqRef.current += 1;
      principalsSeqRef.current += 1;
      spendSeqRef.current += 1;
      aboutSeqRef.current += 1;
    };
  }, [refreshLocalOnly, refreshTrace, refreshPrincipals, refreshSpend, refreshAbout]);

  const toggleTrace = async () => {
    const current = trace.data;
    if (!current || traceBusyRef.current) return;
    const nextEnabled = !current.enabled;
    traceBusyRef.current = true;
    traceSeqRef.current += 1;
    setTraceBusy(true);
    setTraceNotice('Saving…');
    setTraceError(null);
    try {
      const raw = await getJson<unknown>('/api/trace/enabled', 'Could not update Record timing', postJson({ enabled: nextEnabled }, 'PUT'));
      traceSeqRef.current += 1;
      if (!mountedRef.current) return;
      const enabled = (raw as { enabled?: unknown } | null)?.enabled;
      if (typeof enabled !== 'boolean') throw new Error('Updated timing status could not be read.');
      setTrace({ loading: false, data: { ...current, enabled }, error: null });
      setTraceNotice(enabled ? 'Record timing is on.' : 'Record timing is off.');
    } catch (e) {
      traceSeqRef.current += 1;
      if (!mountedRef.current) return;
      setTraceNotice(null);
      setTraceError(messageOf(e, 'Could not update Record timing.'));
      // Re-read from gateway after any failed change so the screen stays honest.
      await refreshTrace(true);
    } finally {
      traceBusyRef.current = false;
      if (mountedRef.current) setTraceBusy(false);
    }
  };

  const principalSummary = principals.data ? summarizePrincipals(principals.data) : null;
  // After a failed read the older answer is not shown as current.
  const localData = localOnly.error ? null : localOnly.data;
  const localBadge = localOnlyStateLabel(localData, localOnly.loading);
  // Off only where this read says so.
  const airplaneSeen = localOnly.loading ? 'loading' : localData?.airplane === true ? 'on' : localData?.airplane === false ? 'off' : 'unreadable';
  const traceBadge = traceStateLabel(trace.data, trace.loading, traceBusy);

  return (
    <div className="ms-root">
      {/* Privacy & Security */}
      <section className="ms-section" aria-labelledby="ms-sec-privacy">
        <div className="ms-section-head">
          <h2 id="ms-sec-privacy" className="ms-section-title">
            Privacy &amp; Security
          </h2>
          <button type="button" className="ms-inline-btn" aria-label="Refresh Privacy & Security" onClick={() => void refreshPrivacy()}>
            Refresh
          </button>
        </div>
        <div className="ms-group">
          <div className="ms-item">
            <div className="ms-item-main">
              <span className="ms-item-label">Local Only lock</span>
              {localOnly.loading ? (
                <span className="ms-item-sub">{LOCK_WORDS.loading}</span>
              ) : !localData ? (
                <span role="alert" className="ms-item-error">
                  {localOnly.error ?? LOCK_WORDS.unreadable}
                </span>
              ) : (
                <span className="ms-item-sub">
                  {localData.lockedByEnv
                    ? `Locked on by ${localData.envVar ?? 'environment'}.`
                    : localData.enabled
                      ? LOCK_RULES
                      : localData.airplane === true
                        ? 'The lock is off. Airplane Mode is on, so TOOL itself sends nothing off this computer.'
                        : localData.airplane === false
                          ? "The lock is off. Each chat's own level decides where its messages go; bots may use online models."
                          : 'The lock is off. TOOL could not tell whether Airplane Mode is on, so it is treated as on.'}
                </span>
              )}
              <span className="ms-item-sub">Change it on Home, under the privacy button.</span>
            </div>
            <span
              role="status"
              className={`ms-badge ${localData?.enabled ? 'ms-badge-ok' : !localData ? 'ms-badge-warn' : ''}`}
            >
              {localBadge}
            </span>
          </div>

          <AirplaneSwitch
            className="ms-item"
            bodyClass="ms-item-main"
            seen={airplaneSeen}
            failed={airplaneSeen === 'unreadable'}
            onChanged={() => void refreshLocalOnly()}
          />

          <div className="ms-item">
            <div className="ms-item-main">
              <span className="ms-item-label">Record timing</span>
              {trace.loading ? (
                <span className="ms-item-sub">Reading…</span>
              ) : trace.error ? (
                <span role="alert" className="ms-item-error">
                  {trace.error}
                </span>
              ) : (
                <span className="ms-item-sub">
                  {!trace.data ? 'Status could not be read.' : formatTraceSummary(trace.data)}
                </span>
              )}
              {traceNotice && (
                <span role="status" className="ms-item-notice">
                  {traceNotice}
                </span>
              )}
              {traceError && (
                <span role="alert" className="ms-item-error">
                  {traceError}
                </span>
              )}
            </div>
            <span className="ms-item-right">
              {trace.data ? (
                <button
                  type="button"
                  role="switch"
                  className="ms-toggle"
                  aria-label="Record timing"
                  aria-checked={trace.data.enabled}
                  disabled={traceBusy}
                  onClick={() => void toggleTrace()}
                >
                  <span className="ms-toggle-track">
                    <span className="ms-toggle-thumb" />
                  </span>
                </button>
              ) : (
                <span className="ms-badge ms-badge-warn">{traceBadge}</span>
              )}
            </span>
          </div>

          <button type="button" className="ms-item" onClick={() => setPrincipalsOpen(true)}>
            <div className="ms-item-main">
              <span className="ms-item-label">Paired devices &amp; agents</span>
              {principals.loading ? (
                <span className="ms-item-sub">Reading…</span>
              ) : principals.error ? (
                <span className="ms-item-error">
                  {principals.error}
                </span>
              ) : (
                <span className="ms-item-sub">
                  {!principalSummary
                    ? 'Unreadable'
                    : `${principalSummary.devices} devices, ${principalSummary.browsers} browsers, ${principalSummary.agents} agents`}
                </span>
              )}
            </div>
            <span className="ms-item-right">
              <span className="ms-item-value">
                {principals.loading ? 'Reading…' : principalSummary ? `${principalSummary.active} active` : 'Unknown'}
              </span>
              <Icon path={CHEVRON_RIGHT} size={18} />
            </span>
          </button>
        </div>
        {principals.error && (
          <span className="ms-sr-only" role="alert">
            {principals.error}
          </span>
        )}
      </section>

      {/* Spend & Budgets */}
      <section className="ms-section" aria-labelledby="ms-sec-spend">
        <div className="ms-section-head">
          <h2 id="ms-sec-spend" className="ms-section-title">
            Spend &amp; Budgets
          </h2>
          <button type="button" className="ms-inline-btn" aria-label="Refresh Spend & Budgets" onClick={() => void refreshSpend()}>
            Refresh
          </button>
        </div>
        <div className="ms-group">
          {spend.loading ? (
            <div className="ms-item">
              <span className="ms-item-sub">Reading spend summary…</span>
            </div>
          ) : spend.error || !spend.data ? (
            <div className="ms-item">
              <span role="alert" className="ms-item-error">{spend.error ?? 'Spend summary could not be read.'}</span>
            </div>
          ) : spend.data.budgets.length === 0 ? (
            <div className="ms-item">
              <span className="ms-item-sub">No paid provider budgets reported.</span>
            </div>
          ) : (
            spend.data.budgets.map((row) => (
              <div key={row.provider} className="ms-item ms-item-stack">
                <div className="ms-budget-head">
                  <span className="ms-item-label">{row.provider}</span>
                  <span className={`ms-badge ${row.state === 'ok' ? 'ms-badge-ok' : row.state === 'off' ? '' : 'ms-badge-warn'}`}>
                    {row.state === 'cap_reached' ? 'Cap reached' : row.state}
                  </span>
                </div>
                <div className="ms-budget-nums">
                  <span>Spent: {formatUsd(row.spentUsd)}</span>
                  <span>Cap: {formatUsd(row.capUsd)}</span>
                  <span>Left: {formatUsd(row.remainingUsd)}</span>
                </div>
                {row.note && <span className="ms-item-sub">{row.note}</span>}
              </div>
            ))
          )}
          {spend.data && (spend.data.runMaxUsd !== null || spend.data.runMaxSteps !== null || spend.data.runLimitsError) && (
            <div className="ms-item ms-item-stack">
              <span className="ms-item-label">Per-run limits</span>
              {spend.data.runLimitsError ? (
                <span role="alert" className="ms-item-error">{spend.data.runLimitsError}</span>
              ) : (
                <div className="ms-budget-nums">
                  <span>Max cost: {formatUsd(spend.data.runMaxUsd)}</span>
                  <span>Max steps: {formatCount(spend.data.runMaxSteps)}</span>
                </div>
              )}
            </div>
          )}
        </div>
        {spend.data?.spentIncludes && <p className="ms-foot-note">Includes {spend.data.spentIncludes}.</p>}
      </section>

      {/* Custom slash commands */}
      <section className="ms-section" aria-labelledby="ms-sec-commands">
        <div className="ms-section-head">
          <h2 id="ms-sec-commands" className="ms-section-title">
            Slash commands
          </h2>
        </div>
        <div className="ms-group">
          {commandsNote === 'left' && (
            <p role="status">It is not known whether your command was saved. Open Custom slash commands and look at the list.</p>
          )}
          <button
            type="button"
            className="ms-item"
            onClick={() => {
              setCommandsNote(null);
              setOwnCommandsOpen(true);
            }}
          >
            <div className="ms-item-main">
              <span className="ms-item-label">Custom slash commands</span>
              <span className="ms-item-sub">Saved prompt text triggered by /name</span>
            </div>
            <span className="ms-item-right">
              <Icon path={CHEVRON_RIGHT} size={18} />
            </span>
          </button>
        </div>
      </section>

      <section className="ms-section" aria-labelledby="ms-sec-memory">
        <div className="ms-section-head">
          <h2 id="ms-sec-memory" className="ms-section-title">
            Memory
          </h2>
        </div>
        <div className="ms-group">
          <button type="button" className="ms-item" onClick={() => setMemoryOpen(true)}>
            <div className="ms-item-main">
              <span className="ms-item-label">Memory notes</span>
              <span className="ms-item-sub">Review what the AI may remember</span>
            </div>
            <span className="ms-item-right">
              <Icon path={CHEVRON_RIGHT} size={18} />
            </span>
          </button>
        </div>
      </section>

      {/* About */}
      <section className="ms-section" aria-labelledby="ms-sec-about">
        <div className="ms-section-head">
          <h2 id="ms-sec-about" className="ms-section-title">
            About
          </h2>
          <button type="button" className="ms-inline-btn" aria-label="Refresh About" onClick={() => void refreshAbout()}>
            Refresh
          </button>
        </div>
        <div className="ms-group">
          <div className="ms-item">
            <span className="ms-item-label">Gateway</span>
            <span className="ms-item-value">
              {version.loading
                ? 'Reading…'
                : version.data
                  ? `${version.data.name} ${version.data.version}`
                  : (version.error ?? 'Unknown')}
            </span>
          </div>
          <div className="ms-item">
            <div className="ms-item-main">
              <span className="ms-item-label">Health</span>
              {health.data?.bind && <span className="ms-item-sub">Bound to {health.data.bind}</span>}
              {health.error && (
                <span role="alert" className="ms-item-error">
                  {health.error}
                </span>
              )}
            </div>
            <span className={`ms-badge ${health.data?.ok ? 'ms-badge-ok' : health.error || !health.data ? 'ms-badge-warn' : ''}`}>
              {health.loading ? 'Reading…' : health.data ? health.data.status : 'Unknown'}
            </span>
          </div>
          <div className="ms-item">
            <span className="ms-item-sub">TOOL has no telemetry.</span>
          </div>
        </div>
      </section>

      {/* Paired Devices & Agents Sheet */}
      {principalsOpen && (
        <Sheet title="Paired devices & agents" onClose={() => setPrincipalsOpen(false)}>
          <div className="m-scroll">
            <div className="ms-section-head" style={{ padding: '0 0 0.5rem' }}>
              <span className="ms-item-sub">Read-only list. Tokens are never displayed here.</span>
              <button type="button" className="ms-inline-btn" aria-label="Refresh paired devices & agents" onClick={() => void refreshPrincipals()}>
                Refresh
              </button>
            </div>
            {principals.loading ? (
              <p>Reading…</p>
            ) : principals.error || !principals.data ? (
              <p role="alert" className="m-problem">{principals.error ?? 'Paired devices list could not be read.'}</p>
            ) : principals.data.length === 0 ? (
              <p>No paired devices or agents found.</p>
            ) : (
              <ul className="ms-principal-list">
                {principals.data.map((item) => (
                  <li key={item.id} className="ms-principal-card">
                    <div className="ms-principal-top">
                      <strong>{item.displayName}</strong>
                      <span className={`ms-badge ${item.active ? 'ms-badge-ok' : 'ms-badge-warn'}`}>
                        {item.revoked ? 'Revoked' : item.active ? 'Active' : 'Expired'}
                      </span>
                    </div>
                    <span className="ms-item-sub">
                      {item.kindLabel} · ID: {item.id}
                    </span>
                    {item.scopeSummary && <span className="ms-item-sub">Access: {item.scopeSummary}</span>}
                    <span className="ms-item-sub">Expires: {formatTimestamp(item.expiresAt)}</span>
                  </li>
                ))}
              </ul>
            )}
          </div>
        </Sheet>
      )}

      {/* Custom slash commands Sheet */}
      {ownCommandsOpen && (
        <Sheet title="Custom slash commands" onClose={closeCommands}>
          <div className="m-scroll" ref={commandsRef}>
            {commandsNote === 'saving' && (
              <p role="status">Still saving. This stays open so you can see how it ends. Close again to leave anyway.</p>
            )}
            <OwnCommandsCard />
          </div>
        </Sheet>
      )}

      {memoryOpen && (
        <Sheet title="Memory notes" onClose={() => setMemoryOpen(false)}>
          <div className="m-scroll">
            <MemoryNotes />
          </div>
        </Sheet>
      )}
    </div>
  );
}
