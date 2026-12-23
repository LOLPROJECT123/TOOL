import { useCallback, useEffect, useState } from 'react';
import type { ScreenProps } from '../shell/entries';
import { Icon } from '../shell/icons';
import { getJson, messageOf, postJson } from '../shell/reach';
import { Sheet } from '../shell/Sheet';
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

export default function SettingsScreen(_props: ScreenProps) {
  const [localOnly, setLocalOnly] = useState<SectionState<LocalOnlyStatus>>(initial);
  const [trace, setTrace] = useState<SectionState<TraceStatus>>(initial);
  const [traceBusy, setTraceBusy] = useState(false);
  const [traceNotice, setTraceNotice] = useState<string | null>(null);
  const [traceError, setTraceError] = useState<string | null>(null);

  const [principals, setPrincipals] = useState<SectionState<PrincipalItem[]>>(initial);
  const [principalsOpen, setPrincipalsOpen] = useState(false);

  const [spend, setSpend] = useState<SectionState<SpendSummary>>(initial);
  const [version, setVersion] = useState<SectionState<VersionInfo>>(initial);
  const [health, setHealth] = useState<SectionState<HealthInfo>>(initial);

  const refreshLocalOnly = useCallback(async () => {
    setLocalOnly((s) => ({ ...s, loading: true, error: null }));
    try {
      const raw = await getJson<unknown>('/api/settings/local-only', 'Could not read Local Only setting');
      const parsed = normalizeLocalOnly(raw);
      if (!parsed) throw new Error('Local Only response could not be read.');
      setLocalOnly({ loading: false, data: parsed, error: null });
    } catch (e) {
      setLocalOnly({ loading: false, data: null, error: messageOf(e, 'Could not read Local Only setting.') });
    }
  }, []);

  const refreshTrace = useCallback(async () => {
    setTrace((s) => ({ ...s, loading: true, error: null }));
    try {
      const raw = await getJson<unknown>('/api/trace/status', 'Could not read timing status');
      const parsed = normalizeTraceStatus(raw);
      if (!parsed) throw new Error('Timing status could not be read.');
      setTrace({ loading: false, data: parsed, error: null });
    } catch (e) {
      setTrace({ loading: false, data: null, error: messageOf(e, 'Could not read timing status.') });
    }
  }, []);

  const refreshPrincipals = useCallback(async () => {
    setPrincipals((s) => ({ ...s, loading: true, error: null }));
    try {
      const raw = await getJson<unknown>('/api/principals', 'Could not read paired devices and agents');
      const parsed = normalizePrincipals(raw);
      if (!parsed) throw new Error('Paired devices list could not be read.');
      setPrincipals({ loading: false, data: parsed, error: null });
    } catch (e) {
      setPrincipals({ loading: false, data: null, error: messageOf(e, 'Could not read paired devices and agents.') });
    }
  }, []);

  const refreshPrivacy = useCallback(async () => {
    setTraceNotice(null);
    setTraceError(null);
    await Promise.all([refreshLocalOnly(), refreshTrace(), refreshPrincipals()]);
  }, [refreshLocalOnly, refreshTrace, refreshPrincipals]);

  const refreshSpend = useCallback(async () => {
    setSpend((s) => ({ ...s, loading: true, error: null }));
    const [summaryRes, budgetsRes] = await Promise.allSettled([
      getJson<unknown>('/api/spend/summary', 'Could not read spend summary'),
      getJson<unknown>('/api/usage/budgets', 'Could not read usage budgets'),
    ]);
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
    setVersion((s) => ({ ...s, loading: true, error: null }));
    setHealth((s) => ({ ...s, loading: true, error: null }));
    const [verRes, healthRes] = await Promise.allSettled([
      getJson<unknown>('/api/version', 'Could not read gateway version'),
      getJson<unknown>('/api/health', 'Could not read gateway health'),
    ]);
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
    let active = true;
    const read = async () => {
      const [localRes, traceRes, principalsRes, summaryRes, budgetsRes, verRes, healthRes] = await Promise.allSettled([
        getJson<unknown>('/api/settings/local-only', 'Could not read Local Only setting'),
        getJson<unknown>('/api/trace/status', 'Could not read timing status'),
        getJson<unknown>('/api/principals', 'Could not read paired devices and agents'),
        getJson<unknown>('/api/spend/summary', 'Could not read spend summary'),
        getJson<unknown>('/api/usage/budgets', 'Could not read usage budgets'),
        getJson<unknown>('/api/version', 'Could not read gateway version'),
        getJson<unknown>('/api/health', 'Could not read gateway health'),
      ]);
      if (!active) return;

      if (localRes.status === 'fulfilled') {
        const parsed = normalizeLocalOnly(localRes.value);
        setLocalOnly(parsed ? { loading: false, data: parsed, error: null } : { loading: false, data: null, error: 'Local Only response could not be read.' });
      } else {
        setLocalOnly({ loading: false, data: null, error: messageOf(localRes.reason, 'Could not read Local Only setting.') });
      }

      if (traceRes.status === 'fulfilled') {
        const parsed = normalizeTraceStatus(traceRes.value);
        setTrace(parsed ? { loading: false, data: parsed, error: null } : { loading: false, data: null, error: 'Timing status could not be read.' });
      } else {
        setTrace({ loading: false, data: null, error: messageOf(traceRes.reason, 'Could not read timing status.') });
      }

      if (principalsRes.status === 'fulfilled') {
        const parsed = normalizePrincipals(principalsRes.value);
        setPrincipals(parsed ? { loading: false, data: parsed, error: null } : { loading: false, data: null, error: 'Paired devices list could not be read.' });
      } else {
        setPrincipals({ loading: false, data: null, error: messageOf(principalsRes.reason, 'Could not read paired devices and agents.') });
      }

      const parsedSummary = summaryRes.status === 'fulfilled' ? normalizeSpendSummary(summaryRes.value) : null;
      const parsedBudgets = budgetsRes.status === 'fulfilled' ? normalizeSpendSummary(budgetsRes.value) : null;
      const merged = mergeBudgetSummary(parsedSummary, parsedBudgets);
      if (merged) {
        setSpend({ loading: false, data: merged, error: null });
      } else {
        const reason =
          summaryRes.status === 'rejected'
            ? messageOf(summaryRes.reason, 'Spend summary could not be read.')
            : budgetsRes.status === 'rejected'
              ? messageOf(budgetsRes.reason, 'Usage budgets could not be read.')
              : 'Spend and budget data could not be read.';
        setSpend({ loading: false, data: null, error: reason });
      }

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
    };
    void read();
    return () => {
      active = false;
    };
  }, []);

  const toggleTrace = async () => {
    const current = trace.data;
    if (!current || traceBusy) return;
    const nextEnabled = !current.enabled;
    setTraceBusy(true);
    setTraceNotice('Saving…');
    setTraceError(null);
    try {
      const raw = await getJson<unknown>('/api/trace/enabled', 'Could not update Record timing', postJson({ enabled: nextEnabled }, 'PUT'));
      const enabled = (raw as { enabled?: unknown } | null)?.enabled;
      if (typeof enabled !== 'boolean') throw new Error('Updated timing status could not be read.');
      setTrace({ loading: false, data: { ...current, enabled }, error: null });
      setTraceNotice(enabled ? 'Record timing is on.' : 'Record timing is off.');
    } catch (e) {
      setTraceNotice(null);
      setTraceError(messageOf(e, 'Could not update Record timing.'));
      // Re-read from gateway after any failed change so the screen stays honest.
      await refreshTrace();
    } finally {
      setTraceBusy(false);
    }
  };

  const principalSummary = principals.data ? summarizePrincipals(principals.data) : null;
  const localBadge = localOnlyStateLabel(localOnly.data, localOnly.loading);
  const traceBadge = traceStateLabel(trace.data, trace.loading, traceBusy);

  return (
    <div className="ms-root">
      {/* Privacy & Security */}
      <section className="ms-section" aria-labelledby="ms-sec-privacy">
        <div className="ms-section-head">
          <h2 id="ms-sec-privacy" className="ms-section-title">
            Privacy &amp; Security
          </h2>
          <button type="button" className="ms-inline-btn" onClick={() => void refreshPrivacy()}>
            Refresh
          </button>
        </div>
        <div className="ms-group">
          <div className="ms-item">
            <div className="ms-item-main">
              <span className="ms-item-label">Local Only lock</span>
              <span className="ms-item-sub">
                {localOnly.loading
                  ? 'Reading…'
                  : localOnly.error || !localOnly.data
                    ? (localOnly.error ?? 'Status could not be read.')
                    : localOnly.data.lockedByEnv
                      ? `Locked on by ${localOnly.data.envVar ?? 'environment'}.`
                      : localOnly.data.enabled
                        ? 'Blocks all third-party and paid API calls.'
                        : 'Third-party API calls are allowed when configured.'}
              </span>
              <span className="ms-item-sub">Change it on Home, under the privacy button.</span>
            </div>
            <span
              className={`ms-badge ${
                localOnly.data?.enabled ? 'ms-badge-ok' : localOnly.error || !localOnly.data ? 'ms-badge-warn' : ''
              }`}
            >
              {localBadge}
            </span>
          </div>

          <div className="ms-item">
            <div className="ms-item-main">
              <span className="ms-item-label">Record timing</span>
              <span className="ms-item-sub">
                {trace.loading
                  ? 'Reading…'
                  : trace.error || !trace.data
                    ? (trace.error ?? 'Status could not be read.')
                    : formatTraceSummary(trace.data)}
              </span>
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
              <span className="ms-item-sub">
                {principals.loading
                  ? 'Reading…'
                  : principals.error || !principalSummary
                    ? (principals.error ?? 'Unreadable')
                    : `${principalSummary.devices} devices, ${principalSummary.browsers} browsers, ${principalSummary.agents} agents`}
              </span>
            </div>
            <span className="ms-item-right">
              <span className="ms-item-value">
                {principals.loading ? 'Reading…' : principalSummary ? `${principalSummary.active} active` : 'Unknown'}
              </span>
              <Icon path={CHEVRON_RIGHT} size={18} />
            </span>
          </button>
        </div>
      </section>

      {/* Spend & Budgets */}
      <section className="ms-section" aria-labelledby="ms-sec-spend">
        <div className="ms-section-head">
          <h2 id="ms-sec-spend" className="ms-section-title">
            Spend &amp; Budgets
          </h2>
          <button type="button" className="ms-inline-btn" onClick={() => void refreshSpend()}>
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
              <span className="ms-item-error">{spend.error ?? 'Spend summary could not be read.'}</span>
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
                <span className="ms-item-error">{spend.data.runLimitsError}</span>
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

      {/* About */}
      <section className="ms-section" aria-labelledby="ms-sec-about">
        <div className="ms-section-head">
          <h2 id="ms-sec-about" className="ms-section-title">
            About
          </h2>
          <button type="button" className="ms-inline-btn" onClick={() => void refreshAbout()}>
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
            </div>
            <span className={`ms-badge ${health.data?.ok ? 'ms-badge-ok' : health.error || !health.data ? 'ms-badge-warn' : ''}`}>
              {health.loading ? 'Reading…' : health.data ? health.data.status : 'Unknown'}
            </span>
          </div>
          <div className="ms-item">
            <span className="ms-item-label">Telemetry</span>
            <span className="ms-item-value">
              {health.loading
                ? 'Reading…'
                : health.data && health.data.telemetry !== null
                  ? health.data.telemetry
                    ? 'On'
                    : 'Off'
                  : 'Unknown'}
            </span>
          </div>
        </div>
      </section>

      {/* Paired Devices & Agents Sheet */}
      {principalsOpen && (
        <Sheet title="Paired devices & agents" onClose={() => setPrincipalsOpen(false)}>
          <div className="m-scroll">
            <div className="ms-section-head" style={{ padding: '0 0 0.5rem' }}>
              <span className="ms-item-sub">Read-only list. Tokens are never displayed here.</span>
              <button type="button" className="ms-inline-btn" onClick={() => void refreshPrincipals()}>
                Refresh
              </button>
            </div>
            {principals.loading ? (
              <p>Reading…</p>
            ) : principals.error || !principals.data ? (
              <p className="m-problem">{principals.error ?? 'Paired devices list could not be read.'}</p>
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
    </div>
  );
}
