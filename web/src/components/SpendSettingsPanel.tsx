import React, { useEffect, useRef, useState } from 'react';
import { ProviderBalances } from './provider-balances/ProviderBalances';
import { lists, readNote, useRead } from './readOrSay';
import { TryDecisionCard } from './TryDecisionCard';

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
  improve: 'Rewrites a prompt when you press Improve. Must be a local model on this computer.',
  decide:
    'Answers small questions. Besides “Try a decision” below, only pull request feedback uses it, to sort review comments. Must be a local model on this computer. If it is not sure, the comment is set aside as unclear or suspicious.',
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
export const DecisionCalibration: React.FC = () => {
  const read = useRead<Calibration>('/api/decide/calibration', (b) => lists(b, 'bins'));
  const cal = read.problem ? null : read.data;
  const rows = cal?.bins.filter((b) => b.n > 0) ?? [];
  return (
    <div style={{ marginTop: 14 }}>
      <div style={{ fontWeight: 600 }}>How sure the decision helper is, and how often it is right</div>
      {readNote([['the table of how often the decision helper is right', read]])}
      {cal && (
        <div style={{ fontSize: 12, color: 'var(--text-secondary)', margin: '4px 0' }}>
          The helper says how sure it is; that is its own guess. You mark answers right or wrong, and this table compares the two.
          Answers checked so far: {cal.n}.
        </div>
      )}
      {!cal ? null : !cal.enough ? (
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
export const AccountNotes: React.FC = () => {
  const read = useRead<{ notes: AccountNote[]; providers: string[] }>('/api/spend/account-notes', (b) => lists(b, 'notes', 'providers'));
  const notes = read.problem ? [] : (read.data?.notes ?? []);
  const providers = read.data?.providers ?? [];
  const [provider, setProvider] = useState('');
  const [note, setNote] = useState('');
  const [endsOn, setEndsOn] = useState('');
  const [msg, setMsg] = useState('');

  // False while the stored notes are not known: not read, or a read failed.
  const known = !!read.data && !read.problem;

  const pick = (p: string) => {
    // Without the notes the fields would empty as if there were none.
    if (!known) return;
    setProvider(p);
    const found = notes.find((n) => n.provider === p);
    setNote(found?.note ?? '');
    setEndsOn(found?.ends_on ?? '');
    setMsg('');
  };

  const save = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!known) return;
    setMsg('');
    try {
      const res = await fetch(`/api/spend/account-notes/${provider}`, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ note, ends_on: endsOn || null }),
      });
      if (!res.ok) throw new Error((await res.json().catch(() => ({}))).error || `The gateway answered ${res.status}.`);
      setMsg('Saved.');
      await read.again();
    } catch (err) {
      setMsg(err instanceof Error ? err.message : String(err));
    }
  };

  return (
    <div style={{ marginTop: 14 }}>
      <h4 style={{ fontWeight: 600, fontSize: 'inherit', margin: 0 }}>Your notes on provider accounts</h4>
      <div style={{ fontSize: 12, color: 'var(--text-secondary)', margin: '4px 0' }}>
        Only what you type. TOOL looks nothing up and does not know what your account includes. Kept on this computer. To remove a
        note, clear both boxes and save.
      </div>
      {readNote([['your notes on provider accounts', read]])}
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
        <select className="text-input" aria-label="Provider" value={provider} disabled={!known} onChange={(e) => pick(e.target.value)}>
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
        <button type="submit" className="btn sm" disabled={!known || !provider}>
          Save
        </button>
        {msg && <span role="status" style={{ fontSize: 12.5 }}>{msg}</span>}
      </form>
      {!known && <div style={{ fontSize: 12 }}>Saving is off until the stored notes have been read, so that one is not replaced unseen.</div>}
    </div>
  );
};

const money = (v: number | null | undefined, digits = 3) => (v == null ? 'not known' : `$${v.toFixed(digits)}`);

// `current` is null when no model is set, and undefined while that is not known.
export const SlotEditor: React.FC<{ name: string; current?: Slot | null; onSaved: () => void }> = ({ name, current, onSaved }) => {
  const [provider, setProvider] = useState(current?.provider || '');
  const [model, setModel] = useState(current?.model_id || '');
  const [endpoint, setEndpoint] = useState(current?.endpoint || '');
  const [msg, setMsg] = useState<string | null>(null);

  // The fields take the stored slot only when it has changed: a read that failed,
  // and the same slot read again after it, leave what is being typed alone.
  const stored = current === undefined ? undefined : JSON.stringify([current?.provider || '', current?.model_id || '', current?.endpoint || '']);
  const applied = useRef(stored);
  useEffect(() => {
    if (stored === undefined || stored === applied.current) return;
    applied.current = stored;
    const [p, m, e] = JSON.parse(stored);
    setProvider(p);
    setModel(m);
    setEndpoint(e);
  }, [stored]);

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
        <button type="button" className="btn sm" onClick={save} disabled={current === undefined || !provider.trim() || !model.trim()}>
          Save
        </button>
      </div>
      {current === undefined && (
        <div style={{ fontSize: 12 }}>Saving is off until the stored setting has been read, so that it is not replaced unseen.</div>
      )}
      <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
        {current
          ? `Now: ${current.provider} / ${current.model_id} (set by ${current.updated_by})`
          : current === null
            ? 'Not set.'
            : 'Which model is set is not known.'}
        {msg ? ` ${msg}` : ''}
      </div>
    </div>
  );
};

export const SpendSettingsPanel: React.FC = () => {
  const [priceFilter, setPriceFilter] = useState('');
  const [floor, setFloor] = useState(0.8);

  const slotList = useRead<{ slots: Slot[] }>('/api/utility-slots', (b) => lists(b, 'slots'));
  const priceList = useRead<{ prices: PriceRow[] }>('/api/spend/prices', (b) => lists(b, 'prices'));
  const picker = useRead<{ suggestion: Suggestion | null; note?: string }>(`/api/router/pareto?floor=${floor}`, (b) => lists(b, 'candidates'));
  // Null while not known: not read yet, or the read failed.
  const slots = slotList.problem ? null : (slotList.data?.slots ?? null);
  const prices = priceList.problem ? null : (priceList.data?.prices ?? null);
  const picked = picker.problem ? null : picker.data;
  const notOwner = [slotList, priceList, picker].some((r) => r.problem === 'not-allowed');
  const load = () => void slotList.again();

  const shown = (prices ?? []).filter((p) => `${p.provider} ${p.model_pattern}`.toLowerCase().includes(priceFilter.toLowerCase()));

  return (
    <div className="card">
      <div className="card-header">
        <h3 className="card-title">Utility models, prices and model suggestion</h3>
      </div>
      {notOwner && <div style={{ color: 'var(--danger-text)', fontSize: 13 }}>Only the owner can see these settings.</div>}
      {readNote(notOwner ? [] : [['the utility models', slotList], ['the price rows', priceList], ['the model suggestion', picker]])}

      <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
        {['draft', 'improve', 'decide'].map((name) => (
          <SlotEditor key={name} name={name} current={slots ? (slots.find((s) => s.slot === name) ?? null) : undefined} onSaved={load} />
        ))}
      </div>

      {!notOwner && <TryDecisionCard current={slots ? (slots.find((s) => s.slot === 'decide') ?? null) : undefined}><DecisionCalibration /></TryDecisionCard>}
      {!notOwner && <AccountNotes />}
      {!notOwner && <ProviderBalances />}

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
            onChange={(e) => setFloor(Number(e.target.value))}
            className="text-input"
            style={{ width: 80 }}
          />
        </div>
        <div style={{ fontSize: 13, marginTop: 6 }}>
          {picked?.suggestion ? (
            <>
              Suggestion: <strong>{picked.suggestion.provider} / {picked.suggestion.model_id}</strong> — passed {Math.round(picked.suggestion.score * 100)}% of{' '}
              {picked.suggestion.samples} sandbox-checked tasks, about ${picked.suggestion.mean_cost_usd.toFixed(5)} and{' '}
              {Math.round(picked.suggestion.median_latency_ms)} ms each.
            </>
          ) : picked ? (
            'No suggestion yet.'
          ) : (
            'The suggestion is not known.'
          )}
        </div>
        {picked?.note && <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>{picked.note}</div>}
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
              {!prices && (
                <tr>
                  <td colSpan={8}>The price rows are not known.</td>
                </tr>
              )}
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
