import { useEffect, useRef, useState } from 'react';
import {
  costLine,
  higherStep,
  leftLine,
  leftOf,
  levelName,
  LEVELS,
  modelKey,
  MODELS_FAILED,
  scoreLine,
  START_UNCONFIRMED,
  stateLabel,
  stepCost,
  stepTokens,
  totals,
  UNREACHABLE,
  VIEW_UNCONFIRMED,
  type RunModel,
  type RunView,
} from '../strategistRun';
import { newRunId, STOP_FAILED } from '../stops';
import { airplaneHolds } from './airplane.ts';
import { onShownAgain } from './shownAgain';
import { levelNow } from './privacyLevel.ts';

const RUN = '/api/router/strategist/run';
type Listed = RunModel & { not_for_chat: string | null; running: boolean; allowed_by_privacy: boolean };

const post = (url: string, body: unknown) =>
  fetch(url, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) });

const errorOf = async (res: Response) =>
  (await res.json().catch(() => null))?.error ?? `The request failed (${res.status}).`;

const fits = (m: Listed) => m.allowed_by_privacy && !m.not_for_chat && (m.paid || m.running);

/** Repeats the strategist step on the gateway. Closing this card stops nothing. */
export function StrategistRunCard() {
  const [privacy, setPrivacy] = useState('local_only');
  const [models, setModels] = useState<Listed[]>([]);
  const [listFailed, setListFailed] = useState(false);
  const [goal, setGoal] = useState('');
  const [tests, setTests] = useState('');
  const [target, setTarget] = useState(0.9);
  const [maxSteps, setMaxSteps] = useState(5);
  const [maxUsd, setMaxUsd] = useState(0.1);
  const [picks, setPicks] = useState({ model: '', stronger: '' });
  const [cleared, setCleared] = useState('');
  /** Why the last start was kept on this computer, where that was so. */
  const [heldNote, setHeldNote] = useState<string | null>(null);
  const [allowPaid, setAllowPaid] = useState(false);
  const [view, setView] = useState<RunView | null>(null);
  const [error, setError] = useState('');
  const [lost, setLost] = useState(false);
  const [starting, setStarting] = useState(false);
  const [stopping, setStopping] = useState(false);
  // Refs act at once, before the page has drawn again.
  const startingNow = useRef(false);
  // The start id of a press whose answer was lost, until its run is seen.
  const unconfirmed = useRef<string | null>(null);
  // The level the gateway uses, when a lock makes it stricter than the chosen.
  const [inForce, setInForce] = useState('');
  const listAsked = useRef('local_only');
  // Only the newest read of the list is shown.
  const listReads = useRef(0);
  const picked = useRef(picks);
  picked.current = picks;

  // With no session named, the newest run: a reload finds a running one.
  // It only calls setters, so an earlier render's copy does the same.
  const read = async (url: string) => {
    const res = await fetch(url);
    if (!res.ok) throw new Error();
    return (await res.json()) as RunView;
  };
  const refresh = async () => {
    try {
      // After a lost answer the run of exactly that press is looked for first.
      const tried = unconfirmed.current;
      let next = tried ? await read(`${RUN}?start_id=${tried}`) : null;
      if (next?.run) {
        unconfirmed.current = null;
        setError((e) => (e === START_UNCONFIRMED ? '' : e));
      } else {
        next = await read(RUN);
      }
      setView(next);
      setLost(false);
      if (next.run?.state !== 'running') {
        // The run is over: an unconfirmed Stop is no longer the news.
        setStopping(false);
        setError((e) => (e === STOP_FAILED ? '' : e));
      }
    } catch {
      setLost(true);
    }
  };

  // The list is asked for under the same level the run will have.
  const readModels = async (level: string) => {
    const mine = ++listReads.current;
    listAsked.current = level;
    setModels([]);
    setListFailed(false);
    setInForce('');
    try {
      const res = await post('/api/model-picker', { privacy_class: level });
      if (!res.ok) throw new Error();
      const data = await res.json();
      // An answer with no list is a failed read, not a list of none.
      if (!Array.isArray(data.entries)) throw new Error();
      const list = data.entries as Listed[];
      const used: string = data.privacy_class ?? level;
      // Which switch holds it, when the gateway holds it to this computer.
      let airplane = false;
      // A switch is named only when the read says which one holds.
      let unsure = false;
      if (used !== level && used === 'local_only') {
        const lock = await fetch('/api/settings/local-only').then((r) => (r.ok ? r.json() : null)).catch(() => null);
        airplane = airplaneHolds(lock);
        unsure = !airplane && lock?.enabled !== true;
      }
      if (listReads.current !== mine) return;
      setModels(list);
      if (used !== level) setInForce(airplane ? 'airplane' : unsure ? 'unsure' : used);
      const next = { ...picked.current };
      const gone: string[] = [];
      for (const slot of ['model', 'stronger'] as const) {
        if (next[slot] && !list.some((m) => fits(m) && modelKey(m) === next[slot])) {
          gone.push(list.find((m) => modelKey(m) === next[slot])?.name ?? next[slot].split('\n')[1]);
          next[slot] = '';
        }
      }
      if (gone.length === 0) return;
      setPicks(next);
      setCleared(`${gone.join(' and ')} is not available under ${airplane ? 'Airplane Mode' : levelName(used)}, so it was cleared.`);
    } catch {
      if (listReads.current === mine) setListFailed(true);
    }
  };

  const run = view?.run ?? null;
  const running = run?.state === 'running';

  useEffect(() => {
    void refresh();
    void readModels('local_only');
  }, []);

  // Shown again: a level the gateway held or let through before is asked again,
  // and nothing is said about a switch until then. Local Only says nothing.
  useEffect(
    () =>
      onShownAgain(() => {
        if (listAsked.current !== 'local_only') void readModels(listAsked.current);
      }),
    [],
  );

  useEffect(() => {
    if (!running) return;
    let over = false;
    let timer: ReturnType<typeof setTimeout>;
    const tick = () => {
      timer = setTimeout(async () => {
        await refresh();
        if (!over) tick();
      }, globalThis.document?.hidden ? 8000 : 1500);
    };
    tick();
    return () => {
      over = true;
      clearTimeout(timer);
    };
  }, [running]);

  const usable = models.filter(fits);
  const chosen = usable.find((m) => modelKey(m) === picks.model);
  const second = usable.find((m) => modelKey(m) === picks.stronger);
  const needsPermission = Boolean(chosen?.paid || second?.paid);
  const canStart =
    !starting && !running && !lost && goal.trim() !== '' && chosen !== undefined && (!needsPermission || allowPaid);
  const left = view?.session ?? null;
  const leftNow = left ? leftOf(left, view?.limits ?? null) : null;
  // Without what is left there is only the run's own end to go by.
  const canGoOn =
    run &&
    !running &&
    (left ? !left.halted && !leftNow?.usedUp : run.state === 'stopped' || run.state === 'interrupted');
  const goingOn = Boolean(canGoOn && leftNow);

  // The gateway checks the choice again and says where the model is.
  const resolve = async (m: RunModel, level: string) => {
    let res: Response;
    try {
      const body = { provider: m.provider, model_id: m.model_id, hosted: m.hosted, privacy_class: level };
      res = await post('/api/model-picker/use', body);
    } catch {
      throw new Error(UNREACHABLE);
    }
    if (!res.ok) throw new Error(await errorOf(res));
    const used = await res.json();
    return { provider: used.provider, model_id: used.model_id, endpoint: used.endpoint ?? undefined };
  };

  const send = async (sessionId: string, goOn: boolean) => {
    if (!chosen) return;
    setError('');
    unconfirmed.current = null;
    // New for each press: a start sent twice on the way gives one run.
    const startId = newRunId();
    let body;
    try {
      // While a switch is not known, this run stays on this computer.
      const { level, note } = await levelNow(privacy, 'this goes to models on this computer only, and this session stays Local Only from now on');
      setHeldNote(note);
      body = {
        session_id: sessionId,
        start_id: startId,
        goal,
        target_score: target,
        test_code: tests.trim() ? tests : undefined,
        privacy_class: level,
        ...(await resolve(chosen, level)),
        stronger: second ? await resolve(second, level) : undefined,
        allow_paid: needsPermission && allowPaid,
        // A session that goes on keeps its own limits.
        // Where those are unknown, the owner's limits go with it.
        budget: goOn && left ? undefined : { max_trials: maxSteps, max_total_cost_usd: maxUsd },
      };
    } catch (e) {
      setError(e instanceof Error ? e.message : UNREACHABLE);
      return;
    }
    try {
      const res = await post(RUN, body);
      if (!res.ok) setError(await errorOf(res));
      await refresh();
    } catch {
      unconfirmed.current = startId;
      setError(START_UNCONFIRMED);
      await refresh();
    }
  };

  // A second press while the first is on its way does nothing.
  const start = async (sessionId: string, goOn: boolean) => {
    if (startingNow.current) return;
    startingNow.current = true;
    setStarting(true);
    try {
      await send(sessionId, goOn);
    } finally {
      startingNow.current = false;
      setStarting(false);
    }
  };

  const stop = async () => {
    if (!run) return;
    setError('');
    setStopping(true);
    try {
      const res = await post(`${RUN}/stop`, { session_id: run.session_id });
      if (!res.ok) throw new Error();
    } catch {
      setError(STOP_FAILED);
      setStopping(false);
    }
    await refresh();
  };

  const choose = (slot: 'model' | 'stronger', key: string) => {
    setCleared('');
    setPicks({ ...picks, [slot]: key });
    // Permission given for one paid model is not permission for another.
    if (usable.find((m) => modelKey(m) === key)?.paid) setAllowPaid(false);
  };

  const select = (label: string, slot: 'model' | 'stronger', none: string) => (
    <label className="control-group" style={{ flexWrap: 'wrap', maxWidth: '100%' }}>
      {label}
      <select
        className="select-pill"
        style={{ maxWidth: '100%', minWidth: 0 }}
        aria-label={label}
        value={picks[slot]}
        onChange={(e) => choose(slot, e.target.value)}
      >
        <option value="">{none}</option>
        {usable.map((m) => (
          <option key={modelKey(m)} value={modelKey(m)}>
            {m.name}
            {m.paid ? ' (paid)' : ''}
          </option>
        ))}
      </select>
    </label>
  );
  const number = (label: string, value: number, set: (v: number) => void, step: number) => (
    <label className="control-group">
      {label}
      <input
        className="text-input"
        style={{ width: 90 }}
        aria-label={label}
        type="number"
        min={0}
        step={step}
        value={value}
        onChange={(e) => set(Number(e.target.value))}
      />
    </label>
  );

  const steps = view ? view.steps.slice().reverse() : [];
  const last = steps.filter((s) => s.status === 'done').pop();
  // A run that is over and has no answer shows the last one there is.
  const earlier = run?.result === null && !running ? steps.filter((s) => s.answer !== null).pop() : undefined;
  const scored = earlier ?? last;
  const higher = run ? higherStep(run, steps) : null;
  const answer = (title: string, text: string) => (
    <>
      <h4>{title}</h4>
      <pre style={{ whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>{text}</pre>
    </>
  );

  return (
    <div className="card" style={{ marginBottom: 20, overflowWrap: 'anywhere' }}>
      <div className="card-header">
        <h3 className="card-title">Repeat until done</h3>
        {running && (
          <button className="btn sm" onClick={stop} disabled={stopping}>
            {stopping ? 'Stopping…' : 'Stop'}
          </button>
        )}
      </div>
      <textarea
        className="text-input"
        style={{ width: '100%' }}
        rows={3}
        value={goal}
        onChange={(e) => setGoal(e.target.value)}
        placeholder="What should the answer achieve?"
        aria-label="Goal"
      />
      <textarea
        className="text-input"
        style={{ width: '100%', marginTop: 8 }}
        rows={2}
        value={tests}
        onChange={(e) => setTests(e.target.value)}
        placeholder="Python tests (optional)"
        aria-label="Python tests (optional)"
      />
      <p>Tests run in the sandbox against the code in the answer. Without them the score is the model&apos;s own estimate.</p>
      <div className="control-group" style={{ flexWrap: 'wrap', marginTop: 8 }}>
        <label className="control-group" style={{ flexWrap: 'wrap', maxWidth: '100%' }}>
          What may be used
          <select
            className="select-pill"
            style={{ maxWidth: '100%' }}
            aria-label="What may be used"
            value={privacy}
            disabled={starting || running}
            onChange={(e) => {
              setPrivacy(e.target.value);
              setCleared('');
              void readModels(e.target.value);
            }}
          >
            {LEVELS.map(([id, name]) => (
              <option key={id} value={id}>
                {name}
              </option>
            ))}
          </select>
        </label>
        {select('Model', 'model', 'Choose a model')}
        {select('Stronger model, asked once', 'stronger', 'None')}
        {number('Target score (0 to 1)', target, setTarget, 0.05)}
        {number('Most steps', maxSteps, setMaxSteps, 1)}
        {number('Most cost ($)', maxUsd, setMaxUsd, 0.05)}
      </div>
      {/* Always there, so the words are announced when they come. */}
      <div role="status">
        {inForce && (
          <p>
            {inForce === 'airplane'
              ? 'Airplane Mode is on, so only models on this computer are used. It is turned off in Settings → Airplane Mode.'
              : inForce === 'unsure'
                ? 'TOOL could not tell whether Local Only or Airplane Mode is on, so only models on this computer are used.'
                : inForce === 'local_only'
                  ? 'The Local Only lock is on, so only models on this computer are used.'
                  : `A lock is on, so only ${levelName(inForce)} is used.`}
          </p>
        )}
      </div>
      {cleared && <p role="status">{cleared}</p>}
      <div role="status">{heldNote && <p>{heldNote}</p>}</div>
      {listFailed && (
        <p role="alert">
          {MODELS_FAILED}{' '}
          <button className="btn sm" onClick={() => void readModels(privacy)}>
            Read it again
          </button>
        </p>
      )}
      {needsPermission && (
        <label className="control-group">
          <input type="checkbox" checked={allowPaid} onChange={(e) => setAllowPaid(e.target.checked)} />
          Allow paid models for this run
        </label>
      )}
      {!running && (
        <p>
          {costLine(chosen, second, goingOn ? leftNow!.money : maxUsd, goingOn ? undefined : view?.limits?.max_usd)}
          {goingOn && needsPermission && ' That is what is left of this session, for going on. "Most cost" counts for a new Start only.'} A run
          ends after 60 minutes at the latest.
        </p>
      )}
      {goingOn && <p>{leftLine(left!, view?.limits ?? null)}</p>}
      <div className="control-group" style={{ flexWrap: 'wrap' }}>
        <button className="btn sm" disabled={!canStart} onClick={() => start(newRunId(), false)}>
          {starting ? 'Starting…' : 'Start'}
        </button>
        {canGoOn && (
          <button className="btn sm" disabled={!canStart} onClick={() => start(run.session_id, true)}>
            Go on with the last run
          </button>
        )}
      </div>
      {error && (
        <p role="alert">
          {error}
          {error === START_UNCONFIRMED && !lost && (
            <>
              {' '}
              <button className="btn sm" onClick={() => void refresh()}>
                Check again
              </button>
            </>
          )}
        </p>
      )}
      {lost && (
        <p role="alert">
          {VIEW_UNCONFIRMED}{' '}
          <button className="btn sm" onClick={() => void refresh()}>
            Check again
          </button>
        </p>
      )}
      {run && (
        <div aria-live="polite">
          {run.result !== null && answer('Answer', run.result)}
          {earlier && answer('Answer from an earlier step', earlier.answer!)}
          {run.result === null && !running && !earlier && last && <p>This run has no readable answer.</p>}
          {scored && <p>{scoreLine(scored)}</p>}
          {higher && (
            <>
              <p>{higher.text}</p>
              <details key={higher.id}>
                <summary>Show that answer</summary>
                <pre style={{ whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>{higher.answer}</pre>
              </details>
            </>
          )}
          <p>
            <strong>{stateLabel(run.state)}.</strong> {run.why}
          </p>
          <ol>
            {steps.map((s) => (
              <li key={s.trial_id}>
                {s.strategist_model === run.stronger_model && <strong>Asked the stronger model: </strong>}
                {s.strategist_model}: {s.status === 'in_flight' ? 'running' : s.status}. {scoreLine(s)}{' '}
                {stepTokens(s)}, {stepCost(s)}
                {s.answer !== null && (
                  <details>
                    <summary>Its answer</summary>
                    <pre style={{ whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>{s.answer}</pre>
                  </details>
                )}
              </li>
            ))}
          </ol>
          {steps.length > 0 && <p>Total: {totals(steps)}</p>}
        </div>
      )}
    </div>
  );
}
