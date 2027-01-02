import { useCallback, useEffect, useId, useRef, useState } from 'react';
import {
  change,
  currentText,
  disturbedText,
  longPromptText,
  NOT_CONFIRMED_CANCEL,
  NOT_CONFIRMED_REMOVE,
  NOT_CONFIRMED_SAVE,
  NOT_CONFIRMED_START,
  rowText,
  SETTINGS,
  settingsText,
  stateText,
  usable,
  type Figures,
  type Result,
  type View,
} from './engineMeasure';
import { errorText, focusIfUntouched } from './engineSettings';
import './EngineMeasurePanel.css';

// "Measure this model" (#118). Owner-only screen. Closing the page does not stop
// a measurement; only Cancel does.

const RUNNING_POLL_MS = 1500;
const IDLE_POLL_MS = 5000;

/** What each request got when `level` of them were sent together. */
interface Level {
  level: number;
  speed_median: number | null;
  speed_min: number | null;
  speed_max: number | null;
  speeds: number;
  time_median: number | null;
  time_max: number | null;
  times: number;
  too_few: boolean;
  overlapped: boolean;
  disturbed: boolean;
  could_tell: boolean;
  failed: string | null;
}

interface Together {
  not_run: string | null;
  levels: Level[];
}

const values = (n: number) => (n === 1 ? '1 value' : `${n} values`);

function speedText(l: Level) {
  if (l.speed_median == null) return l.too_few ? 'unknown: too few tokens were written to give a speed' : 'unknown';
  return `${l.speed_median} tokens/s (slowest ${l.speed_min}, fastest ${l.speed_max}; ${values(l.speeds)})`;
}

const timeText = (l: Level) =>
  l.time_median == null ? 'unknown' : `${l.time_median} ms (longest ${l.time_max}; ${values(l.times)})`;

function levelView(l: Level) {
  return (
    <div key={l.level}>
      <dt>{l.level === 1 ? '1 at a time, with the same prompt' : `${l.level} at once`}</dt>
      {l.failed ? (
        <dd className="em-error">Failed: {l.failed}</dd>
      ) : (
        <dd>
          <div>Writing speed per request: {speedText(l)}</div>
          <div>Total time per request, measured by TOOL: {timeText(l)}</div>
          {l.too_few && l.speed_median != null && <div className="em-note">Some replies were too short to give a speed.</div>}
          {!l.overlapped && (
            <div className="em-error">
              Not all {l.level} requests were seen being answered at the same time, so these are not the figures for {l.level}{' '}
              at once.
            </div>
          )}
          {l.disturbed && <div className="em-error">Something else used the model while measuring.</div>}
          {!l.disturbed && !l.could_tell && (
            <div className="em-note">TOOL could not tell whether something else used the model while measuring.</div>
          )}
        </dd>
      )}
    </div>
  );
}

function togetherView(figures: Figures & { together?: Together | null }) {
  const together = figures.together;
  if (!together) return <div className="em-note">Several requests at once: not measured.</div>;
  if (together.not_run) return <div className="em-note">Several requests at once: {together.not_run}</div>;
  return (
    <>
      <h5>Several requests at once</h5>
      <dl>{together.levels.map(levelView)}</dl>
    </>
  );
}

export function EngineMeasurePanel() {
  const [view, setView] = useState<View | null>(null);
  const [unknown, setUnknown] = useState(false);
  const [error, setError] = useState('');
  const [saved, setSaved] = useState('');
  const [setting, setSetting] = useState(SETTINGS[0].key);
  const [value, setValue] = useState('');
  const [confirming, setConfirming] = useState(false);
  const [together, setTogether] = useState(false);
  const [busy, setBusy] = useState(false);
  /** The measurement last seen running: its end is said in the status line. */
  const [followed, setFollowed] = useState('');
  const restartNote = useId();
  const togetherNote = useId();
  const open = useRef(true);
  const heading = useRef<HTMLHeadingElement>(null);
  const compareButton = useRef<HTMLButtonElement>(null);
  const page = useRef(new AbortController());
  useEffect(() => {
    const here = new AbortController();
    page.current = here;
    return () => here.abort();
  }, []);
  /** The confirmation takes the focus when it opens. */
  const takeFocus = useCallback((element: HTMLDivElement | null) => element?.focus(), []);
  /** After a press whose button may go away, the focus returns to the heading. */
  const thenFocus = (answer: () => Promise<unknown>) =>
    void focusIfUntouched(document, answer, () => heading.current, page.current.signal);

  const load = useCallback(async () => {
    let next: View | null = null;
    try {
      const res = await fetch('/api/engine-measure');
      if (res.ok) next = await res.json();
    } catch {
      next = null;
    }
    if (!open.current) return;
    if (next) setView(next);
    if (next?.running) setFollowed(next.running.id);
    setUnknown(!next);
  }, []);

  const running = view?.running ?? null;
  const every = running ? RUNNING_POLL_MS : IDLE_POLL_MS;
  useEffect(() => {
    open.current = true;
    void load();
    const timer = setInterval(() => void load(), every);
    return () => {
      open.current = false;
      clearInterval(timer);
    };
  }, [load, every]);

  /** `lost`: what to say when no answer came, so nothing is known. */
  const send = async (path: string, method: string, lost: string, body?: unknown) => {
    setBusy(true);
    setError('');
    setSaved('');
    let ok = false;
    try {
      const res = await fetch(path, {
        method,
        headers: body === undefined ? undefined : { 'Content-Type': 'application/json' },
        body: body === undefined ? undefined : JSON.stringify(body),
      });
      ok = res.ok;
      if (!res.ok) setError(await errorText(res));
    } catch {
      setError(lost);
    }
    await load();
    setBusy(false);
    return ok;
  };

  const one = change(setting, value);
  const chosen = SETTINGS.find((s) => s.key === setting)!;
  const server = view?.server ?? null;
  const measure = () =>
    thenFocus(() =>
      send('/api/engine-measure', 'POST', NOT_CONFIRMED_START, { sha256: server?.sha256, ...(together && { together }) }),
    );
  const compare = () => {
    setConfirming(false);
    thenFocus(() =>
      send('/api/engine-measure', 'POST', NOT_CONFIRMED_START, {
        sha256: server?.sha256,
        change: one,
        confirm_restart: true,
        ...(together && { together }),
      }),
    );
  };
  const notNow = () => {
    setConfirming(false);
    compareButton.current?.focus();
  };
  const ended = !running && view?.results.find((r) => r.id === followed);
  const saveB = async (result: Result) => {
    const b = usable(result);
    if (!b) return;
    const ok = await send(`/api/engine-host/settings/${result.model_id}`, 'PUT', NOT_CONFIRMED_SAVE, {
      sha256: result.model_sha256,
      settings: b.settings,
    });
    if (ok) setSaved(`B's settings are saved for ${result.model_name}. They apply to the next start.`);
  };

  return (
    <div className="card engine-measure">
      <div className="card-header">
        <h3 className="card-title" ref={heading} tabIndex={-1}>
          Measure this model
        </h3>
      </div>
      <p style={{ marginTop: 0 }}>
        Times the llama.cpp server that TOOL is running: one warm-up, then 3 rounds with a short prompt, a long prompt and the
        same long prompt again. The figures are the engine's own. Nothing is changed by measuring.
      </p>
      {error && (
        <div role="alert" className="em-error">
          {error}
        </div>
      )}
      {saved && <div role="status">{saved}</div>}

      <div role="status">
        {unknown && <div>Could not confirm the state. It may be out of date.</div>}
        {running && (
          <div>
            <strong>{running.cancelling && 'Cancelling: '}{running.step}</strong>
          </div>
        )}
        {ended && <div>The measurement ended: {stateText(ended.state)}.</div>}
        {view && !server && !running && <div>Start the server first and wait until it is ready.</div>}
        {server && !running && <div>Server ready with {server.model_name}.</div>}
      </div>

      <label className="em-check">
        <input
          type="checkbox"
          checked={together}
          aria-describedby={togetherNote}
          onChange={(e) => setTogether(e.target.checked)}
        />
        Also measure several requests at once
      </label>
      <div id={togetherNote} className="em-note">
        This takes longer: 3 more rounds each with 1, 2 and 4 requests, as far as the server has slots.
      </div>

      <div className="em-controls">
        <button className="btn sm" disabled={busy || !!running || !server} onClick={measure}>
          Measure
        </button>
        {running && (
          <button
            className="btn sm"
            disabled={running.cancelling}
            onClick={() => thenFocus(() => send('/api/engine-measure/cancel', 'POST', NOT_CONFIRMED_CANCEL))}
          >
            Cancel
          </button>
        )}
      </div>

      <fieldset>
        <legend>Compare one changed setting (B) with the running one (A)</legend>
        <div className="em-controls">
          <label>
            Setting
            <select
              value={setting}
              onChange={(e) => {
                setSetting(e.target.value);
                setValue('');
                setConfirming(false);
              }}
            >
              {SETTINGS.map((s) => (
                <option key={s.key} value={s.key}>
                  {s.label}
                </option>
              ))}
            </select>
          </label>
          <label>
            Value for B
            {chosen.values ? (
              <select value={value} onChange={(e) => setValue(e.target.value)}>
                <option value="">Pick a value</option>
                {chosen.values.map((v) => (
                  <option key={v} value={v}>
                    {v}
                  </option>
                ))}
              </select>
            ) : (
              <input type="number" min={chosen.min} max={chosen.max} value={value} onChange={(e) => setValue(e.target.value)} />
            )}
          </label>
          <button
            ref={compareButton}
            className="btn sm"
            disabled={busy || !!running || !server || !one}
            onClick={() => setConfirming(true)}
          >
            Compare
          </button>
        </div>
        {confirming && (
          <div ref={takeFocus} tabIndex={-1} role="group" aria-label="Confirm the restart" aria-describedby={restartNote}>
            <p id={restartNote}>
              The server restarts twice, and replies that are being written end. Afterwards your old settings are started
              again. The saved settings of the model are not changed.
            </p>
            <div className="em-controls">
              <button className="btn sm" disabled={busy || !!running || !server || !one} onClick={compare}>
                Restart and compare
              </button>
              <button className="btn sm" onClick={notNow}>
                Not now
              </button>
            </div>
          </div>
        )}
      </fieldset>

      {view?.results.map((result) => (
        <section key={result.id} className="em-result">
          <strong className={result.state === 'not_restored' ? 'em-error' : undefined}>
            {stateText(result.state)}: {result.model_name}
          </strong>
          <div className="em-note">{new Date(result.created_at).toLocaleString()}</div>
          {result.changed.map((line) => (
            <div key={line}>B changes {line}</div>
          ))}
          {result.note && <div className={result.state === 'not_restored' ? 'em-error' : undefined}>{result.note}</div>}
          {result.verdicts.length > 0 && (
            <ul>
              {result.verdicts.map((v) => (
                <li key={v.key}>{v.text}</li>
              ))}
            </ul>
          )}
          {result.sides.map((side) =>
            side.figures ? (
              <div key={side.side}>
                <h4>{result.sides.length > 1 ? `Figures of ${side.side}` : 'Figures'}</h4>
                {currentText(side) && <div className="em-note">{currentText(side)}</div>}
                <div className="em-note">{longPromptText(side.figures)}</div>
                {disturbedText(side.figures) && <div className="em-error">{disturbedText(side.figures)}</div>}
                <dl>
                  {side.figures.rows.map((row) => (
                    <div key={row.key}>
                      <dt>{row.label}</dt>
                      <dd>
                        {rowText(row)}
                        {row.note && row.median != null && <div className="em-note">{row.note}</div>}
                      </dd>
                    </div>
                  ))}
                </dl>
                {togetherView(side.figures)}
              </div>
            ) : null,
          )}
          {usable(result) && (
            <div>
              Use B saves these settings for this model file and replaces the saved ones: {settingsText(usable(result)!.settings)}.
            </div>
          )}
          <div className="em-controls">
            {usable(result) && (
              <button className="btn sm" disabled={busy} onClick={() => thenFocus(() => saveB(result))}>
                Use B
              </button>
            )}
            <button
              className="btn sm"
              disabled={busy || running?.id === result.id}
              onClick={() => thenFocus(() => send(`/api/engine-measure/${result.id}`, 'DELETE', NOT_CONFIRMED_REMOVE))}
            >
              Remove
            </button>
          </div>
        </section>
      ))}
    </div>
  );
}
