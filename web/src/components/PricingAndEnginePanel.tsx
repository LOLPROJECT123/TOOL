import React, { useEffect, useRef, useState } from 'react';
import { lists, readNote, readOnce, useRead, type Problem } from './readOrSay';
import { SpendSettingsPanel } from './SpendSettingsPanel';
import { UsageReportCard } from './usage-report/UsageReportCard';
import { PlanUsageCard } from './plan-usage/PlanUsageCard';
import { DecidePanel } from './DecidePanel';

interface PricingModel {
  model_id: string;
  name: string;
  provider_hint: string;
  input_per_m: number;
  output_per_m: number;
  /** null when the provider does not list a cache price. */
  cache_read_per_m: number | null;
  cache_write_per_m: number | null;
  reasoning_per_m: number;
  context_length: number;
  source: string;
}

interface BudgetEntry {
  provider: string;
  /** null when the spending ledger could not be read. */
  spent_usd: number | null;
  /** null when the cap setting is invalid (paid calls refused). */
  cap_usd: number | null;
  remaining_usd: number | null;
  /** ok | cap_reached | off | refusing */
  state?: string;
  note?: string;
  /** Calls whose price is not certain: more may have been spent than shown. */
  price_uncertain_calls?: number | null;
}

interface RunLimits {
  max_usd: number;
  max_steps: number;
}

interface Catalog {
  total_models: number;
  models: PricingModel[];
  source?: string;
  last_synced_at?: string | null;
  /** Not from the gateway: the filter these rows answer. */
  for?: string;
}

interface Caps {
  budgets: BudgetEntry[];
  run_limits?: RunLimits | null;
  run_limits_error?: string | null;
}

export const PricingAndEnginePanel: React.FC = () => {
  const [syncError, setSyncError] = useState('');
  // The last good list stays after a failed read, and is then marked as older.
  const [catalog, setCatalog] = useState<{ data: Catalog | null; problem: Problem | null; why: string; reading: boolean }>(
    { data: null, problem: null, why: '', reading: false },
  );
  const [query, setQuery] = useState('');
  const [syncing, setSyncing] = useState(false);
  const caps = useRead<Caps>('/api/usage/budgets', (body) => lists(body, 'budgets'));
  // Only the answer to the newest read of the list counts.
  const newest = useRef(0);
  const asked = useRef('');

  const loadCatalog = async (q = asked.current) => {
    asked.current = q;
    const mine = ++newest.current;
    setCatalog((c) => ({ ...c, reading: true }));
    const { data, problem, why } = await readOnce<Catalog>(
      `/api/pricing/catalog?limit=40&q=${encodeURIComponent(q)}`,
      (body) => lists(body, 'models') && typeof (body as Catalog).total_models === 'number',
    );
    if (mine !== newest.current) return;
    setCatalog((c) => ({ data: problem === 'failed' ? c.data : data && { ...data, for: q }, problem, why, reading: false }));
  };

  useEffect(() => {
    loadCatalog('');
  }, []);

  const { data: listed, ...catalogState } = catalog;
  const totalModels = listed ? listed.total_models : null;
  const models = listed?.models ?? [];
  const priceSource: Partial<Catalog> = listed ?? {};
  const budgets = caps.data?.budgets ?? [];
  const runLimits = caps.data?.run_limits ?? null;
  const runLimitsError = caps.data?.run_limits_error ?? null;

  const handleSync = async () => {
    setSyncing(true);
    try {
      setSyncError('');
      const res = await fetch('/api/pricing/sync', { method: 'POST' }).catch(() => null);
      if (!res?.ok) {
        // The gateway says why when a privacy setting is the reason.
        const why = res?.status === 403 && (await res.json().catch(() => null))?.error;
        setSyncError(typeof why === 'string' ? why : 'Prices could not be updated.');
      }
      await loadCatalog(query);
    } finally {
      setSyncing(false);
    }
  };

  const priceOrigin =
    priceSource.source === 'builtin_official_offline'
      ? 'Prices built into TOOL.'
      : priceSource.source === 'openrouter_live_catalog' && priceSource.last_synced_at
        ? `Updated from OpenRouter on ${priceSource.last_synced_at.slice(0, 10)}. Entries it does not list are built into TOOL.`
        : 'Where these prices come from is not known.';

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 16, marginBottom: 16 }}>
      {/* Provider Budget Caps */}
      <div className="card">
        <div className="card-header">
          <h3 className="card-title">Paid provider spending caps</h3>
        </div>
        <div className="kv-list">
          {budgets.map((b) => (
            <React.Fragment key={b.provider}>
            <div className="kv-row" title={b.note || ''}>
              <span style={{ textTransform: 'capitalize', fontWeight: 600 }}>{b.provider}</span>
              <span className="mono">
                {b.spent_usd != null ? `$${b.spent_usd.toFixed(4)}` : 'spend unknown'}{' '}
                {b.cap_usd != null ? `/ $${b.cap_usd.toFixed(2)} cap` : '/ cap setting invalid'}
                {b.state && b.state !== 'ok' ? ` · ${b.state === 'off' ? 'paid calls off' : b.state === 'cap_reached' ? 'cap reached' : 'refusing paid calls'}` : ''}
              </span>
            </div>
            {(b.price_uncertain_calls ?? 0) > 0 && b.note && <p className="muted-sm" style={{ margin: 0 }}>{b.note}</p>}
            </React.Fragment>
          ))}
        </div>
        {/* Not an empty card, which would read as no caps. */}
        {!caps.data && (
          <p style={{ margin: 0, fontSize: 13 }}>{caps.problem ? 'Caps and spending are not known.' : 'Reading the caps…'}</p>
        )}
        {readNote([['the spending caps', caps]], Boolean(caps.data))}
        <p style={{ margin: '10px 0 0', fontSize: 12, color: 'var(--text-secondary)' }}>
          Spent includes calls still running and calls that failed after sending. Every paid provider is capped
          ($5 unless HARNESS_BUDGET_CAP_&lt;PROVIDER&gt; is set; 0 turns paid calls off).
          {runLimits
            ? ` Each run (one reply, cascade, team or benchmark cell) is limited to $${runLimits.max_usd.toFixed(2)} and ${runLimits.max_steps} model calls.`
            : ''}
          {runLimitsError ? ` ${runLimitsError}` : ''}
        </p>
      </div>

      <UsageReportCard />
      <PlanUsageCard />

      {/* Price list */}
      <div className="card">
        <div className="card-header" style={{ flexWrap: 'wrap', gap: 10 }}>
          <div>
            <h3 className="card-title">Price list{totalModels === null ? '' : ` (${totalModels} models)`}</h3>
            <p style={{ margin: '4px 0 0', fontSize: 12.5, color: 'var(--text-secondary)' }}>
              {totalModels === null ? 'The price list is not loaded.' : priceOrigin}
            </p>
            <p role="status" style={{ margin: '4px 0 0', fontSize: 12.5, color: 'var(--text-secondary)' }}>
              {syncError}
            </p>
          </div>
          <div style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
            <input
              type="text"
              className="text-input"
              placeholder="Filter (e.g. claude, gemini, deepseek, mimo, minimax, bedrock, basalt)..."
              value={query}
              onChange={(e) => {
                setQuery(e.target.value);
                loadCatalog(e.target.value);
              }}
              style={{ width: 280 }}
            />
            <button type="button" className="btn sm" onClick={handleSync} disabled={syncing}>
              {syncing ? 'Syncing…' : 'Sync Live Rates'}
            </button>
          </div>
        </div>

        {readNote([['the price list', { ...catalogState, data: listed, again: () => loadCatalog() }]], Boolean(listed))}
        {catalog.problem === 'failed' && listed && listed.for !== query && (
          <p style={{ fontSize: 12 }}>The rows shown are from the filter before{listed.for ? `: "${listed.for}"` : ', which was empty'}.</p>
        )}

        <div style={{ maxHeight: 320, overflowY: 'auto' }}>
          <table className="data-table">
            <thead>
              <tr>
                <th>Model ID</th>
                <th>Provider</th>
                <th>Input $/1M</th>
                <th>Cache Read $/1M</th>
                <th>Output $/1M</th>
                <th>Reasoning $/1M</th>
                <th>Context</th>
              </tr>
            </thead>
            <tbody>
              {models.map((m) => (
                <tr key={m.model_id}>
                  <td className="mono">{m.model_id}</td>
                  <td>{m.provider_hint}</td>
                  <td className="mono">${m.input_per_m.toFixed(3)}</td>
                  <td className="mono">{m.cache_read_per_m != null ? `$${m.cache_read_per_m.toFixed(3)}` : 'not listed'}</td>
                  <td className="mono">${m.output_per_m.toFixed(3)}</td>
                  <td className="mono">${m.reasoning_per_m.toFixed(3)}</td>
                  <td className="mono">{Math.round(m.context_length / 1024)}K</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </div>
      <SpendSettingsPanel />
      <DecidePanel />
      <div className="card">
        <div className="card-header">
          <h3 className="card-title">Models to download</h3>
        </div>
        <p style={{ margin: 0, fontSize: 13, color: 'var(--text-secondary)' }}>
          TOOL does not have a list of models to download yet. Models TOOL found on this computer are in the model picker.
        </p>
      </div>
    </div>
  );
};
