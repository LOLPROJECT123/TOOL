import React, { useEffect, useState } from 'react';
import { CatalogV2Panel } from './CatalogV2Panel';
import { SpendSettingsPanel } from './SpendSettingsPanel';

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
}

interface RunLimits {
  max_usd: number;
  max_steps: number;
}

export const PricingAndEnginePanel: React.FC = () => {
  const [totalModels, setTotalModels] = useState(0);
  const [models, setModels] = useState<PricingModel[]>([]);
  const [query, setQuery] = useState('');
  const [budgets, setBudgets] = useState<BudgetEntry[]>([]);
  const [runLimits, setRunLimits] = useState<RunLimits | null>(null);
  const [runLimitsError, setRunLimitsError] = useState<string | null>(null);
  const [optimizations, setOptimizations] = useState<Record<string, boolean>>({});
  const [syncing, setSyncing] = useState(false);

  const loadCatalog = async (q = query) => {
    try {
      const res = await fetch(`/api/pricing/catalog?limit=40&q=${encodeURIComponent(q)}`);
      if (res.ok) {
        const d = await res.json();
        setTotalModels(d.total_models || 0);
        setModels(d.models || []);
      }
    } catch {
      // ignore offline
    }
  };

  const loadBudgetsAndEngine = async () => {
    try {
      const [bRes, eRes] = await Promise.all([
        fetch('/api/usage/budgets'),
        fetch('/api/harness/engine'),
      ]);
      if (bRes.ok) {
        const bd = await bRes.json();
        setBudgets(bd.budgets || []);
        setRunLimits(bd.run_limits || null);
        setRunLimitsError(bd.run_limits_error || null);
      }
      if (eRes.ok) {
        const ed = await eRes.json();
        setOptimizations(ed.optimizations || {});
      }
    } catch {
      // ignore
    }
  };

  useEffect(() => {
    loadCatalog('');
    loadBudgetsAndEngine();
  }, []);

  const handleSync = async () => {
    setSyncing(true);
    try {
      await fetch('/api/pricing/sync', { method: 'POST' });
      await loadCatalog(query);
    } finally {
      setSyncing(false);
    }
  };

  const optNames = Object.keys(optimizations).filter((k) => optimizations[k]);

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 16, marginBottom: 16 }}>
      {/* Provider Budget Caps & Active Optimizations */}
      <div className="grid-2">
        <div className="card">
          <div className="card-header">
            <h3 className="card-title">Paid provider spending caps</h3>
          </div>
          <div className="kv-list">
            {budgets.map((b) => (
              <div className="kv-row" key={b.provider} title={b.note || ''}>
                <span style={{ textTransform: 'capitalize', fontWeight: 600 }}>{b.provider}</span>
                <span className="mono">
                  {b.spent_usd != null ? `$${b.spent_usd.toFixed(4)}` : 'spend unknown'}{' '}
                  {b.cap_usd != null ? `/ $${b.cap_usd.toFixed(2)} cap` : '/ cap setting invalid'}
                  {b.state && b.state !== 'ok' ? ` · ${b.state === 'off' ? 'paid calls off' : b.state === 'cap_reached' ? 'cap reached' : 'refusing paid calls'}` : ''}
                </span>
              </div>
            ))}
          </div>
          <p style={{ margin: '10px 0 0', fontSize: 12, color: 'var(--text-secondary)' }}>
            Spent includes calls still running and calls that failed after sending. Every paid provider is capped
            ($5 unless HARNESS_BUDGET_CAP_&lt;PROVIDER&gt; is set; 0 turns paid calls off).
            {runLimits
              ? ` Each run (one reply, cascade, team or benchmark cell) is limited to $${runLimits.max_usd.toFixed(2)} and ${runLimits.max_steps} model calls.`
              : ''}
            {runLimitsError ? ` ${runLimitsError}` : ''}
          </p>
        </div>

        <div className="card">
          <div className="card-header">
            <h3 className="card-title">Active Harness Engine Optimizations</h3>
            <span className="badge local">{optNames.length} Active</span>
          </div>
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6, maxHeight: 135, overflowY: 'auto' }}>
            {optNames.map((name) => (
              <span key={name} className="badge" style={{ fontSize: 11 }}>
                ✓ {name.replace(/_/g, ' ')}
              </span>
            ))}
          </div>
        </div>
      </div>

      {/* Live 470+ Model Pricing Catalog */}
      <div className="card">
        <div className="card-header" style={{ flexWrap: 'wrap', gap: 10 }}>
          <div>
            <h3 className="card-title">Live Global Model Pricing Catalog ({totalModels} Models Tracked)</h3>
            <p style={{ margin: '4px 0 0', fontSize: 12.5, color: 'var(--text-secondary)' }}>
              Tracks Input, Output, Cache Read, Cache Write &amp; Reasoning $/1M across Claude, Gemini, DeepSeek, MiMo, MiniMax, Qwen, AWS Bedrock, Azure Foundry, Databricks, OpenAI, OpenCode, OpenRouter, Basalt, Magnitude &amp; Ollama.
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
      <CatalogV2Panel />
    </div>
  );
};
