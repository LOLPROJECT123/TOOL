import React, { useEffect, useState } from 'react';
import { ProviderBalances } from './provider-balances/ProviderBalances';

// Owner-only settings for #71: utility model slots, price rows and the
// Pareto model suggestion. Agent tokens get 403 from all of these routes.

interface Slot {
  slot: string;
  provider: string;
  model_id: string;
  endpoint: string | null;
  updated_at: string;
  updated_by: string;
}

interface PriceRow {
  provider: string;
  model_pattern: string;
  match_kind: string;
  input_per_m: number;
  output_per_m: number;
  cache_read_per_m: number | null;
  cache_write_per_m: number | null;
  source: string;
  effective_from: string;
  expires_on: string;
}

interface Suggestion {
  label: string;
  provider: string;
  model_id: string;
  score: number;
  samples: number;
  mean_cost_usd: number;
  median_latency_ms: number;
  basis: string;
}

const SLOT_HELP: Record<string, string> = {
  draft: 'First try in the verified cascade. Any model; a paid one counts against your caps.',
  improve: 'Rewrites a prompt when you press Improve. Must be a local model on this computer or your network.',
  decide:
    'Answers small questions, like which kind of task a prompt is. Must be a local model on this computer or your network. If it is not sure, the app uses its built-in rules instead.',
};

const SLOT_TITLE: Record<string, string> = {
  draft: 'Draft',
  improve: 'Improve prompt',
  decide: 'Decision helper',
};

interface CalibrationBin {
  lo: number;
  hi: number;
  n: number;
  stated: number | null;
  observed: number | null;
}

interface Calibration {
  n: number;
  enough: boolean;
  min_n: number;
  brier: number | null;
  bins: CalibrationBin[];
  message: string | null;
}

const pct = (v: number) => `${Math.round(v * 100)}%`;

// How often the decision helper is right when it says it is X% sure.
// Its percentages are its own guess, so this table is how to judge them.
const DecisionCalibration: React.FC = () => {
  const [cal, setCal] = useState<Calibration | null>(null);

  useEffect(() => {
    fetch('/api/decide/calibration')
      .then((r) => (r.ok ? r.json() : null))
      .then((d) => setCal(d))
      .catch(() => setCal(null));
  }, []);

  if (!cal) return null;
  const rows = cal.bins.filter((b) => b.n > 0);
  return (
    <div style={{ marginTop: 14 }}>
      <div style={{ fontWeight: 600 }}>How sure the decision helper is, and how often it is right</div>
      <div style={{ fontSize: 12, color: 'var(--text-secondary)', margin: '4px 0' }}>
        The helper says how sure it is; that is its own guess. You mark answers right or wrong, and this table compares the two.
        Answers checked so far: {cal.n}.
      </div>
      {!cal.enough ? (
        <div style={{ fontSize: 13 }}>
          {cal.message || 'Not enough answers yet'} — at least {cal.min_n} marked answers are needed.
        </div>
      ) : (
        <>
          <div style={{ fontSize: 13, marginBottom: 4 }}>
            Score (Brier, lower is better; 0 is perfect, 0.25 is a coin flip): <span className="mono">{cal.brier?.toFixed(3)}</span>
          </div>
          <table className="data-table">
            <thead>
              <tr>
                <th>Said it was this sure</th>
                <th>Answers</th>
                <th>Said, on average</th>
                <th>Actually right</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((b) => (
                <tr key={b.lo}>
                  <td className="mono">
                    {pct(b.lo)} to {pct(b.hi)}
                  </td>
                  <td className="mono">{b.n}</td>
                  <td className="mono">{b.stated == null ? '-' : pct(b.stated)}</td>
                  <td className="mono">{b.observed == null ? '-' : pct(b.observed)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </>
      )}
    </div>
  );
};

interface AccountNote {
  provider: string;
  note: string;
  ends_on: string | null;
  days_left: number | null;
}

const ends = (a: AccountNote) => {
  if (a.days_left == null) return 'no end date';
  if (a.days_left < 0) return `ended (${a.ends_on})`;
  return `ends on ${a.ends_on}, ${a.days_left === 0 ? 'today' : `${a.days_left} day${a.days_left === 1 ? '' : 's'} left`}`;
};

// The owner's own notes about provider accounts (#48). TOOL checks nothing.
const AccountNotes: React.FC = () => {
  const [notes, setNotes] = useState<AccountNote[]>([]);
  const [providers, setProviders] = useState<string[]>([]);
  const [provider, setProvider] = useState('');
  const [note, setNote] = useState('');
  const [endsOn, setEndsOn] = useState('');
  const [msg, setMsg] = useState('');

  const show = async (res: Response) => {
    const d = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(d.error || `The gateway answered ${res.status}.`);
    setNotes(d.notes ?? []);
    setProviders(d.providers ?? []);
  };
  const failed = (e: unknown) => setMsg(e instanceof Error ? e.message : String(e));

  useEffect(() => {
    fetch('/api/spend/account-notes').then(show).catch(failed);
  }, []);

  const pick = (p: string) => {
    setProvider(p);
    const found = notes.find((n) => n.provider === p);
    setNote(found?.note ?? '');
    setEndsOn(found?.ends_on ?? '');
    setMsg('');
  };

  const save = async (e: React.FormEvent) => {
    e.preventDefault();
    setMsg('');
    try {
      await show(
        await fetch(`/api/spend/account-notes/${provider}`, {
          method: 'PUT',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ note, ends_on: endsOn || null }),
        }),
      );
      setMsg('Saved.');
    } catch (err) {
      failed(err);
    }
  };

  return (
    <div style={{ marginTop: 14 }}>
      <div style={{ fontWeight: 600 }}>Your notes on provider accounts</div>
      <div style={{ fontSize: 12, color: 'var(--text-secondary)', margin: '4px 0' }}>
        Only what you type. TOOL looks nothing up and does not know what your account includes. Kept on this computer. To remove a
        note, clear both boxes and save.
      </div>
      {notes.length > 0 && (
        <ul style={{ fontSize: 13, margin: '4px 0' }}>
          {notes.map((n) => (
            <li key={n.provider}>
              <strong>{n.provider}</strong>: {n.note || 'no note'} ({ends(n)})
            </li>
          ))}
        </ul>
      )}
      <form onSubmit={(e) => void save(e)} style={{ display: 'flex', flexWrap: 'wrap', gap: 6, alignItems: 'center' }}>
        <select className="text-input" aria-label="Provider" value={provider} onChange={(e) => pick(e.target.value)}>
          <option value="">Choose a provider</option>
          {providers.map((p) => (
            <option key={p} value={p}>
              {p}
            </option>
          ))}
        </select>
        <input className="text-input" aria-label="Note" placeholder="e.g. personal, not transferable" maxLength={200} value={note} onChange={(e) => setNote(e.target.value)} style={{ width: 260 }} />
        <label style={{ fontSize: 12.5 }}>
          Ends on <input className="text-input" type="date" value={endsOn} onChange={(e) => setEndsOn(e.target.value)} />
        </label>
        <button type="submit" className="btn sm" disabled={!provider}>
          Save
        </button>
        {msg && <span role="status" style={{ fontSize: 12.5 }}>{msg}</span>}
      </form>
    </div>
  );
};

const money = (v: number | null | undefined, digits = 3) => (v == null ? 'not known' : `$${v.toFixed(digits)}`);

const SlotEditor: React.FC<{ name: string; current?: Slot; onSaved: () => void }> = ({ name, current, onSaved }) => {
  const [provider, setProvider] = useState(current?.provider || '');
  const [model, setModel] = useState(current?.model_id || '');
  const [endpoint, setEndpoint] = useState(current?.endpoint || '');
  const [msg, setMsg] = useState<string | null>(null);

  useEffect(() => {
    setProvider(current?.provider || '');
    setModel(current?.model_id || '');
    setEndpoint(current?.endpoint || '');
  }, [current?.provider, current?.model_id, current?.endpoint]);

  const save = async () => {
    setMsg(null);
    const res = await fetch(`/api/utility-slots/${name}`, {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ provider, model_id: model, endpoint: endpoint.trim() || null }),
    });
    const d = await res.json().catch(() => ({}));
    setMsg(res.ok ? 'Saved.' : d.error || `Not saved (HTTP ${res.status}).`);
    if (res.ok) onSaved();
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 6, paddingBottom: 10, borderBottom: '1px solid var(--border)' }}>
      <div style={{ fontWeight: 600 }}>{SLOT_TITLE[name] || name}</div>
      <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>{SLOT_HELP[name]}</div>
      <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
        <input className="text-input" aria-label={`${name} provider`} placeholder="provider (e.g. ollama)" value={provider} onChange={(e) => setProvider(e.target.value)} style={{ width: 150 }} />
        <input className="text-input" aria-label={`${name} model`} placeholder="model" value={model} onChange={(e) => setModel(e.target.value)} style={{ width: 180 }} />
        <input className="text-input" aria-label={`${name} address`} placeholder="address (optional)" value={endpoint} onChange={(e) => setEndpoint(e.target.value)} style={{ width: 220 }} />
        <button type="button" className="btn sm" onClick={save} disabled={!provider.trim() || !model.trim()}>
          Save
        </button>
      </div>
      <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
        {current ? `Now: ${current.provider} / ${current.model_id} (set by ${current.updated_by})` : 'Not set.'}
        {msg ? ` ${msg}` : ''}
      </div>
    </div>
  );
};

export const SpendSettingsPanel: React.FC = () => {
  const [slots, setSlots] = useState<Slot[]>([]);
  const [prices, setPrices] = useState<PriceRow[]>([]);
  const [priceFilter, setPriceFilter] = useState('');
  const [suggestion, setSuggestion] = useState<Suggestion | null>(null);
  const [pickerNote, setPickerNote] = useState<string>('');
  const [floor, setFloor] = useState(0.8);
  const [error, setError] = useState<string | null>(null);

  const load = async () => {
    try {
      const [s, p] = await Promise.all([fetch('/api/utility-slots'), fetch('/api/spend/prices')]);
      if (s.status === 403 || p.status === 403) {
        setError('Only the owner can see these settings.');
        return;
      }
      if (s.ok) setSlots((await s.json()).slots || []);
      if (p.ok) setPrices((await p.json()).prices || []);
    } catch {
      // offline
    }
  };

  const loadSuggestion = async (f = floor) => {
    try {
      const r = await fetch(`/api/router/pareto?floor=${f}`);
      if (!r.ok) return;
      const d = await r.json();
      setSuggestion(d.suggestion || null);
      setPickerNote(d.note || '');
    } catch {
      // offline
    }
  };

  useEffect(() => {
    load();
    loadSuggestion();
  }, []);

  const shown = prices.filter((p) => `${p.provider} ${p.model_pattern}`.toLowerCase().includes(priceFilter.toLowerCase()));

  return (
    <div className="card">
      <div className="card-header">
        <h3 className="card-title">Utility models, prices and model suggestion</h3>
      </div>
      {error && <div style={{ color: 'var(--danger-text)', fontSize: 13 }}>{error}</div>}

      <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
        {['draft', 'improve', 'decide'].map((name) => (
          <SlotEditor key={name} name={name} current={slots.find((s) => s.slot === name)} onSaved={load} />
        ))}
      </div>

      {!error && <DecisionCalibration />}
      {!error && <AccountNotes />}
      {!error && <ProviderBalances />}

      <div style={{ marginTop: 14 }}>
        <div style={{ fontWeight: 600 }}>Model suggestion</div>
        <div style={{ display: 'flex', gap: 8, alignItems: 'center', fontSize: 12.5, marginTop: 4 }}>
          Lowest pass rate to accept:
          <input
            type="number"
            min={0}
            max={1}
            step={0.05}
            value={floor}
            aria-label="Lowest pass rate"
            onChange={(e) => {
              const v = Number(e.target.value);
              setFloor(v);
              loadSuggestion(v);
            }}
            className="text-input"
            style={{ width: 80 }}
          />
        </div>
        <div style={{ fontSize: 13, marginTop: 6 }}>
          {suggestion ? (
            <>
              Suggestion: <strong>{suggestion.provider} / {suggestion.model_id}</strong> — passed {Math.round(suggestion.score * 100)}% of{' '}
              {suggestion.samples} sandbox-checked tasks, about ${suggestion.mean_cost_usd.toFixed(5)} and{' '}
              {Math.round(suggestion.median_latency_ms)} ms each.
            </>
          ) : (
            'No suggestion yet.'
          )}
        </div>
        {pickerNote && <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>{pickerNote}</div>}
      </div>

      <div style={{ marginTop: 14 }}>
        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8 }}>
          <div style={{ fontWeight: 600 }}>Price rows used for spending caps</div>
          <input className="text-input" placeholder="Filter" value={priceFilter} onChange={(e) => setPriceFilter(e.target.value)} style={{ width: 180 }} />
        </div>
        <div style={{ fontSize: 12, color: 'var(--text-secondary)', margin: '4px 0' }}>
          A paid model with no row, or an expired row, is refused. Unknown cache prices are charged at the input price.
        </div>
        <div style={{ maxHeight: 260, overflowY: 'auto' }}>
          <table className="data-table">
            <thead>
              <tr>
                <th>Provider</th>
                <th>Model</th>
                <th>Input $/1M</th>
                <th>Output $/1M</th>
                <th>Cache read $/1M</th>
                <th>Cache write $/1M</th>
                <th>Valid</th>
                <th>Source</th>
              </tr>
            </thead>
            <tbody>
              {shown.map((p) => (
                <tr key={`${p.provider}/${p.model_pattern}`}>
                  <td>{p.provider}</td>
                  <td className="mono">
                    {p.model_pattern}
                    {p.match_kind === 'prefix' ? '*' : ''}
                  </td>
                  <td className="mono">{money(p.input_per_m)}</td>
                  <td className="mono">{money(p.output_per_m)}</td>
                  <td className="mono">{money(p.cache_read_per_m)}</td>
                  <td className="mono">{money(p.cache_write_per_m)}</td>
                  <td className="mono">
                    {p.effective_from} to {p.expires_on}
                  </td>
                  <td style={{ fontSize: 11.5 }}>{p.source}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  );
};
