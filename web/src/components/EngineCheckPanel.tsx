import { useEffect, useRef, useState, useSyncExternalStore } from 'react';
import {
  CHECK_NAMES,
  engineCheckStore,
  outcomeText,
  standingText,
  STATE_TEXT,
  statusText,
  triesText,
  type CheckRun,
} from './engineCheck';
import { focusIfUntouched } from './engineSettings';
import './EngineCheckPanel.css';

// What the model in TOOL's llama.cpp server really does (#118). Owner-only
// screen. Closing the page does not stop a check: only Cancel does.

const POLL_MS = 2000;

interface RunProps {
  run: CheckRun;
  busy: boolean;
  unknown: boolean;
  onDelete: () => void;
}

function Run({ run, busy, unknown, onDelete }: RunProps) {
  const when = new Date(run.started_at).toLocaleString();
  return (
    <li className="engine-check-run">
      <div>
        <strong>{run.model_name}</strong> · {STATE_TEXT[run.state]} · {when}
      </div>
      <div className={run.standing === 'current' && !unknown ? 'engine-check-small' : 'engine-check-old'}>
        {standingText(run.standing, unknown)} · {run.program} ·{' '}
        {run.version ? `says "${run.version}" (not verified)` : 'version not reported'}
      </div>
      <ul className="engine-check-results">
        {run.results.map((r) => (
          <li key={r.check}>
            <span className="engine-check-name">{CHECK_NAMES[r.check] ?? r.check}</span>
            <strong>{outcomeText(r)}</strong>
            <span className="engine-check-small">
              {r.note}
              {triesText(r) && ` ${triesText(r)}.`}
            </span>
          </li>
        ))}
      </ul>
      {run.state !== 'running' && (
        <button
          className="btn sm"
          disabled={busy}
          aria-label={`Delete the result for ${run.model_name} from ${when}`}
          onClick={onDelete}
        >
          Delete this result
        </button>
      )}
    </li>
  );
}

export function EngineCheckPanel() {
  const [store] = useState(() => engineCheckStore());
  const { data, unknown, error, busy } = useSyncExternalStore(store.subscribe, store.get);
  const heading = useRef<HTMLHeadingElement>(null);
  const page = useRef(new AbortController());

  useEffect(() => {
    const open = new AbortController();
    page.current = open;
    void store.refresh();
    const timer = window.setInterval(() => void store.refresh(), POLL_MS);
    return () => {
      window.clearInterval(timer);
      open.abort();
    };
  }, [store]);

  // The pressed button turns off or goes away, and focus would be lost with it.
  const keep = (answer: () => Promise<unknown>) =>
    void focusIfUntouched(document, answer, () => heading.current, page.current.signal);

  const running = !!data?.running;
  const server = data?.server ?? null;

  return (
    <div className="card engine-check">
      <div className="card-header">
        <h3 className="card-title" ref={heading} tabIndex={-1}>
          Check what this model can do
        </h3>
      </div>
      <p>
        TOOL sends a few short requests of its own to the model running in the llama.cpp server above and looks at the
        answers. To check pictures it also sends two small ones that it makes itself. Nothing of yours is sent.
      </p>
      <p className="engine-check-small">
        A model can answer differently each time. A check shows what happened in these tries, not what always happens.
        Closing this page does not stop a check.
      </p>
      {error && (
        <div role="alert" className="engine-check-error">
          {error}
        </div>
      )}
      <div role="status">{statusText({ data, unknown })}</div>
      <div className="control-group">
        <button className="btn sm" disabled={busy || running || unknown || !server} onClick={() => keep(store.start)}>
          Check this model
        </button>
        {running && (
          <button className="btn sm" disabled={busy} onClick={() => keep(store.cancel)}>
            Cancel
          </button>
        )}
      </div>
      {data && data.runs.length > 0 && (
        <ul className="engine-check-runs" aria-label="Check results">
          {data.runs.map((run) => (
            <Run key={run.id} run={run} busy={busy} unknown={unknown} onDelete={() => keep(() => store.remove(run.id))} />
          ))}
        </ul>
      )}
      {!!data?.more && (
        <p className="engine-check-small">
          The newest {data.runs.length} results are shown. {data.more} older {data.more === 1 ? 'one is' : 'ones are'} stored;
          delete some of these to see them.
        </p>
      )}
    </div>
  );
}
