import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  buildChoiceRequest,
  formatBrier,
  formatPct,
  parseCalibration,
  parseChoiceLabels,
  parseDecision,
  type CalibrationView,
  type DecisionView,
} from './decideLogic';

interface CalibrationState {
  loading: boolean;
  data: CalibrationView | null;
  error: string | null;
}

interface LabelState {
  saving: boolean;
  savedLabel: 'right' | 'wrong' | null;
  error: string | null;
}

async function readErrorMessage(res: Response): Promise<string> {
  const body = (await res.json().catch(() => null)) as { error?: unknown } | null;
  if (body && typeof body.error === 'string' && body.error.trim().length > 0) {
    return body.error;
  }
  return `The gateway answered HTTP ${res.status}.`;
}

export const DecidePanel: React.FC = () => {
  const [input, setInput] = useState('');
  const [labelsRaw, setLabelsRaw] = useState('question, writing, code, other');
  const [asking, setAsking] = useState(false);
  const [askError, setAskError] = useState<string | null>(null);
  const [result, setResult] = useState<DecisionView | null>(null);
  const [labelState, setLabelState] = useState<LabelState>({
    saving: false,
    savedLabel: null,
    error: null,
  });
  const [calibration, setCalibration] = useState<CalibrationState>({
    loading: true,
    data: null,
    error: null,
  });

  const askSeq = useRef(0);
  const askBusy = useRef(false);
  const labelBusy = useRef(false);
  const labelSeq = useRef(0);
  const calSeq = useRef(0);

  const loadCalibration = useCallback(async () => {
    const mine = ++calSeq.current;
    setCalibration((prev) => ({ ...prev, loading: true }));
    try {
      const res = await fetch('/api/decide/calibration');
      if (!res.ok) {
        const msg = await readErrorMessage(res);
        if (mine !== calSeq.current) return;
        setCalibration({ loading: false, data: null, error: msg });
        return;
      }
      const raw: unknown = await res.json().catch(() => null);
      const parsed = parseCalibration(raw);
      if (mine !== calSeq.current) return;
      if (!parsed) {
        setCalibration({
          loading: false,
          data: null,
          error: 'The calibration reply could not be read.',
        });
        return;
      }
      setCalibration({ loading: false, data: parsed, error: null });
    } catch {
      if (mine !== calSeq.current) return;
      setCalibration({
        loading: false,
        data: null,
        error: 'Could not read calibration data.',
      });
    }
  }, []);

  useEffect(() => {
    void loadCalibration();
  }, [loadCalibration]);

  const handleAsk = async () => {
    if (askBusy.current) return;
    setAskError(null);
    setLabelState({ saving: false, savedLabel: null, error: null });

    if (!input.trim()) {
      setAskError('Enter text to classify.');
      return;
    }

    const parsedLabels = parseChoiceLabels(labelsRaw);
    if (!Array.isArray(parsedLabels)) {
      setAskError(parsedLabels.error);
      return;
    }

    askBusy.current = true;
    const mine = ++askSeq.current;
    labelSeq.current += 1;
    labelBusy.current = false;
    setAsking(true);
    setResult(null);

    try {
      const res = await fetch('/api/decide', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(buildChoiceRequest(input, parsedLabels)),
      });
      if (mine !== askSeq.current) return;
      if (!res.ok) {
        const msg = await readErrorMessage(res);
        if (mine !== askSeq.current) return;
        setAskError(msg);
        return;
      }
      const raw: unknown = await res.json().catch(() => null);
      const decision = parseDecision(raw);
      if (mine !== askSeq.current) return;
      if (!decision) {
        setAskError('The decision helper returned an unreadable reply.');
        return;
      }
      setResult(decision);
    } catch {
      if (mine !== askSeq.current) return;
      setAskError('Could not reach the decision helper.');
    } finally {
      if (mine === askSeq.current) {
        askBusy.current = false;
        setAsking(false);
      }
    }
  };

  const handleLabel = async (correct: boolean) => {
    if (!result || result.abstained || !result.id || labelBusy.current) return;
    const targetId = result.id;
    const mineLabel = ++labelSeq.current;
    labelBusy.current = true;
    setLabelState({ saving: true, savedLabel: null, error: null });

    try {
      const res = await fetch(`/api/decide/${encodeURIComponent(targetId)}/label`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ correct }),
      });
      if (mineLabel !== labelSeq.current) return;
      if (!res.ok) {
        const msg = await readErrorMessage(res);
        if (mineLabel !== labelSeq.current) return;
        setLabelState({ saving: false, savedLabel: null, error: msg });
        return;
      }
      void loadCalibration();
      setLabelState({
        saving: false,
        savedLabel: correct ? 'right' : 'wrong',
        error: null,
      });
    } catch {
      if (mineLabel !== labelSeq.current) return;
      setLabelState({
        saving: false,
        savedLabel: null,
        error: 'Could not save your mark.',
      });
    } finally {
      if (mineLabel === labelSeq.current) {
        labelBusy.current = false;
      }
    }
  };

  const cal = calibration.data;
  const nonEmptyBins = cal ? cal.bins.filter((b) => b.n > 0) : [];

  return (
    <div className="card">
      <div className="card-header">
        <h3 className="card-title">Decision helper</h3>
      </div>

      <p style={{ margin: '0 0 10px', fontSize: 12.5, color: 'var(--text-secondary)' }}>
        Ask the local decision model to pick one label for a piece of text. Owner only. Only a hash of the input is stored.
      </p>

      <div style={{ display: 'flex', flexDirection: 'column', gap: 8, marginBottom: 12 }}>
        <label style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 12.5 }}>
          Input text
          <textarea
            className="text-input"
            aria-label="Decision input text"
            rows={3}
            placeholder="Enter text to classify..."
            value={input}
            onChange={(e) => {
              setInput(e.target.value);
              askSeq.current++;
              askBusy.current = false;
              labelSeq.current += 1;
              labelBusy.current = false;
              setAsking(false);
              setAskError(null);
              setResult(null);
              setLabelState({ saving: false, savedLabel: null, error: null });
            }}
            style={{ width: '100%' }}
          />
        </label>

        <label style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 12.5 }}>
          Labels (comma or newline separated)
          <input
            type="text"
            className="text-input"
            aria-label="Decision labels"
            placeholder="label1, label2"
            value={labelsRaw}
            onChange={(e) => {
              setLabelsRaw(e.target.value);
              askSeq.current++;
              askBusy.current = false;
              labelSeq.current += 1;
              labelBusy.current = false;
              setAsking(false);
              setAskError(null);
              setResult(null);
              setLabelState({ saving: false, savedLabel: null, error: null });
            }}
            style={{ width: '100%' }}
          />
        </label>

        <div>
          <button
            type="button"
            className="btn sm"
            disabled={asking}
            onClick={() => void handleAsk()}
          >
            {asking ? 'Asking…' : 'Ask decision helper'}
          </button>
        </div>
      </div>

      {askError && (
        <div role="status" style={{ fontSize: 13, color: 'var(--danger-text)', marginBottom: 10 }}>
          {askError}
        </div>
      )}

      {result && (
        <div
          role="status"
          style={{
            display: 'flex',
            flexDirection: 'column',
            gap: 6,
            padding: '10px 0',
            borderTop: '1px solid var(--border)',
            borderBottom: '1px solid var(--border)',
            marginBottom: 12,
            fontSize: 13,
          }}
        >
          <div className="kv-list">
            <div className="kv-row">
              <span>Answer</span>
              <span className="mono">
                {result.abstained
                  ? `Abstained${result.abstain_reason ? ` (${result.abstain_reason})` : ''}`
                  : (result.value ?? 'Abstained')}
              </span>
            </div>
            <div className="kv-row">
              <span>p_null</span>
              <span className="mono">{result.p_null === null ? '—' : result.p_null.toFixed(3)}</span>
            </div>
            <div className="kv-row">
              <span>p_source</span>
              <span className="mono">{result.p_source}</span>
            </div>
            <div className="kv-row">
              <span>Model</span>
              <span className="mono">{result.model}</span>
            </div>
            <div className="kv-row">
              <span>Latency</span>
              <span className="mono">
                {result.latency_ms === null ? '—' : `${result.latency_ms} ms`}
              </span>
            </div>
          </div>

          {!result.abstained && result.id && (
            <div style={{ display: 'flex', gap: 8, alignItems: 'center', marginTop: 4 }}>
              <button
                type="button"
                className="btn sm"
                disabled={labelState.saving || labelState.savedLabel !== null}
                onClick={() => void handleLabel(true)}
              >
                Mark right
              </button>
              <button
                type="button"
                className="btn sm"
                disabled={labelState.saving || labelState.savedLabel !== null}
                onClick={() => void handleLabel(false)}
              >
                Mark wrong
              </button>
              {labelState.saving && <span style={{ fontSize: 12.5 }}>Saving…</span>}
              {labelState.savedLabel && (
                <span style={{ fontSize: 12.5 }}>Marked {labelState.savedLabel}.</span>
              )}
              {labelState.error && (
                <span style={{ fontSize: 12.5, color: 'var(--danger-text)' }}>
                  {labelState.error}
                </span>
              )}
            </div>
          )}
        </div>
      )}

      <div>
        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 6 }}>
          <h4 style={{ margin: 0, fontSize: 14, fontWeight: 600 }}>Calibration</h4>
          <button
            type="button"
            className="btn sm"
            disabled={calibration.loading}
            onClick={() => void loadCalibration()}
          >
            {calibration.loading ? 'Refreshing…' : 'Refresh'}
          </button>
        </div>

        {calibration.error && (
          <p role="status" style={{ margin: '4px 0', fontSize: 13, color: 'var(--danger-text)' }}>
            Could not load calibration: {calibration.error}
          </p>
        )}

        {!calibration.error && !cal && calibration.loading && (
          <p style={{ margin: '4px 0', fontSize: 13 }}>Loading calibration…</p>
        )}

        {cal && (
          <>
            <div className="kv-list" style={{ marginBottom: 8 }}>
              <div className="kv-row">
                <span>Marked answers</span>
                <span className="mono">{cal.n} / {cal.min_n}</span>
              </div>
              <div className="kv-row">
                <span>Brier score</span>
                <span className="mono">{formatBrier(cal.brier)}</span>
              </div>
              <div className="kv-row">
                <span>p_source</span>
                <span className="mono">{cal.p_source}</span>
              </div>
            </div>

            {nonEmptyBins.length > 0 ? (
              <table className="data-table">
                <thead>
                  <tr>
                    <th>Bin</th>
                    <th>Stated</th>
                    <th>Observed</th>
                    <th>n</th>
                  </tr>
                </thead>
                <tbody>
                  {nonEmptyBins.map((b) => (
                    <tr key={`${b.lo}-${b.hi}`}>
                      <td className="mono">
                        {formatPct(b.lo)}–{formatPct(b.hi)}
                      </td>
                      <td className="mono">{formatPct(b.stated)}</td>
                      <td className="mono">{formatPct(b.observed)}</td>
                      <td className="mono">{b.n}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : (
              <p style={{ margin: '4px 0', fontSize: 12.5, color: 'var(--text-secondary)' }}>
                {cal.message || 'No marked answers yet.'}
              </p>
            )}
          </>
        )}
      </div>
    </div>
  );
};
