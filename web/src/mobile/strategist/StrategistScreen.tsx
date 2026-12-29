// "Repeat until done" on the phone: the run the gateway repeats, as on the
// computer (components/StrategistRunCard). Nothing is sent before the press.

import { useEffect, useRef, useState, useSyncExternalStore } from 'react';
import { airplaneHolds } from '../../components/airplane.ts';
import { levelNow } from '../../components/privacyLevel.ts';
import { onShownAgain } from '../../components/shownAgain';
import { newRunId, STOP_FAILED } from '../../stops.ts';
import { higherStep, LEVELS, MODELS_FAILED, modelKey, scoreLine, stateLabel, stepCost, stepTokens, totals } from '../../strategistRun.ts';
import type { RunModel, RunStep, RunView } from '../../strategistRun.ts';
import { answerLost, FORBIDDEN, GatewayProblem, getJson, namedProblem, onSignOut, postJson, READ_MS } from '../shell/reach';
import * as press from './presses.ts';
import './strategist.css';

const RUN = '/api/router/strategist/run';
const TARGET = 0.9;
const UNCONFIRMED = 'Could not confirm that the run started. It may still be running.';
const NO_LIMITS = 'TOOL did not say the most a run may use, so none can be started.';
/** Events closer than this are the same return to the page. */
const SAME_MOMENT_MS = 100;

type Listed = RunModel & { not_for_chat: string | null; running: boolean; allowed_by_privacy: boolean };
type Step = RunStep & { wall_ms: number | null; created_at: string };
interface Models {
  list: Listed[];
  /** The paid switch as read. `null`: it could not be read. */
  paid: boolean | null;
  /** Why only models on this computer are listed, though more was chosen. */
  held: string;
}

const known = (line: string) => line.replace(/(cost|tokens) unknown/g, '$1 not known');
const took = (ms: number | null) => (typeof ms === 'number' ? `${(ms / 1000).toFixed(1)} s` : 'time not known');

export default function StrategistScreen() {
  const [view, setView] = useState<RunView | null>(null);
  const [problem, setProblem] = useState('');
  const [models, setModels] = useState<Models | null>(null);
  const [listFailed, setListFailed] = useState(false);
  const [privacy, setPrivacy] = useState('local_only');
  const [goal, setGoal] = useState('');
  const [steps, setSteps] = useState('5');
  const [money, setMoney] = useState('0.10');
  const [picked, setPicked] = useState('');
  const [tick, setTick] = useState(false);
  const [asking, setAsking] = useState(false);
  const [starting, setStarting] = useState(false);
  const [note, setNote] = useState('');
  const [error, setError] = useState('');
  const [polled, setPolled] = useState(0);
  /** The run whose stop was not confirmed. */
  const [stopLost, setStopLost] = useState('');
  const sending = useRef(false);
  // Raised on sign-out and on leaving: a later answer is not shown.
  const era = useRef(0);
  const reads = useRef(0);
  const runReads = useRef(0);
  const level = useRef('local_only');
  useSyncExternalStore(press.watchPresses, press.allPresses);

  const clearTick = () => setTick(false);

  const refresh = async () => {
    const since = era.current;
    const mine = ++runReads.current;
    const read = (query = '') => getJson<RunView>(`${RUN}${query}`, 'Could not read the run', { cache: 'no-store' });
    try {
      // A start that is not settled is looked for by its own id first.
      let its: RunView | null = null;
      for (const { id } of press.unsettled().filter((p) => p.sent)) {
        const answer = await read(`?start_id=${id}`);
        if (!answer.run) {
          press.expire(id);
          continue;
        }
        press.found(id);
        its = answer;
      }
      let next = its?.run?.state === 'running' ? its : await read();
      if (!next.run && its) next = its;
      // Only the newest read writes the page.
      if (since !== era.current || mine !== runReads.current) return;
      press.ownerRead();
      setView(next);
      setProblem('');
    } catch (e) {
      if (since === era.current && mine === runReads.current) setProblem(namedProblem(e, 'Could not read the run'));
    }
  };

  const readModels = async (level: string) => {
    const mine = ++reads.current;
    try {
      const data = await getJson<{ entries?: unknown; privacy_class?: unknown; allow_paid?: unknown }>(
        '/api/model-picker',
        MODELS_FAILED,
        // A read, though it is sent with POST: it has a time limit.
        { ...postJson({ privacy_class: level }), signal: AbortSignal.timeout(READ_MS) },
      );
      if (!Array.isArray(data.entries)) throw new Error();
      let held = '';
      if (data.privacy_class === 'local_only' && level !== 'local_only') {
        const lock = await getJson<{ enabled?: unknown }>('/api/settings/local-only', MODELS_FAILED).catch(() => null);
        const which = airplaneHolds(lock) ? 'Airplane Mode is on' : lock?.enabled === true ? 'The Local Only lock is on' : '';
        held = which
          ? `${which}, so only models on this computer are used.`
          : 'TOOL could not tell whether Local Only or Airplane Mode is on, so only models on this computer are used.';
      }
      if (mine !== reads.current) return;
      const paid = typeof data.allow_paid === 'boolean' ? data.allow_paid : null;
      setModels({ list: data.entries as Listed[], paid, held });
      setListFailed(false);
    } catch {
      if (mine === reads.current) setListFailed(true);
    }
  };

  useEffect(() => {
    void refresh();
    void readModels(level.current);
    let looked = -SAME_MOMENT_MS;
    // Back on the page, which the browser may say twice: all of it is read anew,
    // and a tick given before does not count.
    const look = () => {
      if (performance.now() - looked < SAME_MOMENT_MS) return;
      looked = performance.now();
      clearTick();
      setModels(null);
      setNote('');
      void refresh();
      void readModels(level.current);
    };
    // A refusal is shown once, by whichever screen is open.
    const hear = () => {
      const words = press.takeRefusals();
      if (words) setError(words);
    };
    hear();
    const stops = [
      press.watchPresses((ended) => {
        if (!ended) return;
        hear();
        void refresh();
      }),
      onShownAgain(look),
      onSignOut(() => {
        era.current += 1;
        reads.current += 1;
        setView(null);
        setModels(null);
        setGoal('');
        clearTick();
        setAsking(false);
        setError('');
        setProblem('Not signed in.');
      }),
    ];
    return () => {
      era.current += 1;
      for (const stop of stops) stop();
    };
  }, []);

  const run = view?.run ?? null;
  const running = run?.state === 'running';

  // While a run goes, it is read again and again.
  useEffect(() => {
    if (!running) return;
    // Also after a read that failed.
    const timer = window.setTimeout(() => void refresh().then(() => setPolled((n) => n + 1)), 2000);
    return () => window.clearTimeout(timer);
  }, [running, polled]);

  if (problem.endsWith(FORBIDDEN)) return <p className="m-note">{FORBIDDEN}</p>;

  const usable = (models?.list ?? []).filter(
    (m) => m.allowed_by_privacy && !m.not_for_chat && (m.paid ? models?.paid === true : m.running),
  );
  const chosen = usable.find((m) => modelKey(m) === picked);
  // As the gateway said, within what it takes for any run (12 steps, $1).
  const { max_steps: saidSteps, max_usd: saidUsd } = view?.limits ?? {};
  const limited = typeof saidSteps === 'number' && typeof saidUsd === 'number';
  const mostSteps = limited ? Math.min(12, saidSteps) : 0;
  const mostMoney = limited ? Math.min(1, saidUsd) : 0;
  const stepsOk = Number.isInteger(Number(steps)) && Number(steps) >= 1 && Number(steps) <= mostSteps;
  const moneyOk = Number(money) > 0 && Number(money) <= mostMoney;
  // Why a run cannot be started now; empty when it can.
  const blocked = running
    ? 'A run is going: stop it, or wait for it.'
    : problem || view === null
      ? 'The state of the run is not known.'
      : !limited
        ? NO_LIMITS
        : goal.trim() === ''
          ? 'Write a goal first.'
          : chosen === undefined
            ? 'Choose a model first.'
            : !stepsOk || !moneyOk
              ? 'Set the limits first.'
              : chosen.paid && !tick
                ? 'Tick “Allow paid models for this run” first.'
                : '';
  const canStart = !starting && blocked === '';

  // Carried out also when the screen is left: it writes to the store only.
  const send = async (model: Listed, allowPaid: boolean) => {
    const outs = press.signOutCount();
    const signedOutSince = () => outs !== press.signOutCount();
    const startId = newRunId();
    press.begin(startId, allowPaid);
    let body;
    try {
      // While a switch is not known, this run stays on this computer.
      const now = await levelNow(privacy, 'this run uses models on this computer only');
      // Signed out meanwhile: nothing more is sent.
      if (signedOutSince()) return;
      setNote(now.note ?? '');
      const used = await getJson<{ provider: string; model_id: string; endpoint?: string }>(
        '/api/model-picker/use',
        'Nothing was started',
        // Changes nothing, so it is given up: a start is not sent much later.
        {
          ...postJson({ provider: model.provider, model_id: model.model_id, hosted: model.hosted, privacy_class: now.level }),
          signal: AbortSignal.timeout(READ_MS),
        },
      );
      body = {
        session_id: newRunId(),
        start_id: startId,
        goal,
        target_score: TARGET,
        privacy_class: now.level,
        provider: used.provider,
        model_id: used.model_id,
        endpoint: used.endpoint ?? undefined,
        allow_paid: allowPaid,
        budget: { max_trials: Number(steps), max_total_cost_usd: Number(money) },
        max_minutes: press.RUN_MINUTES,
      };
    } catch (e) {
      if (!signedOutSince()) press.refuse(startId, namedProblem(e, 'Nothing was started'));
      return;
    }
    // Signed out meanwhile: nothing is sent.
    if (signedOutSince()) return;
    press.markSent(startId);
    try {
      await getJson(RUN, 'Nothing was started', postJson(body));
      press.settle(startId);
    } catch (e) {
      if (!(e instanceof GatewayProblem) || answerLost(e.status)) press.lose(startId);
      else if (signedOutSince()) press.settle(startId);
      else press.refuse(startId, (e as Error).message);
    }
  };

  // One press, one run: a second press while the first is on its way does nothing.
  const start = async (anyway: boolean) => {
    if (sending.current || !canStart || !chosen) return;
    if (press.unsettled().length > 0 && !anyway) return setAsking(true);
    sending.current = true;
    setStarting(true);
    setAsking(false);
    setError('');
    const allowPaid = chosen.paid && tick;
    // The tick holds for this one run.
    setTick(false);
    try {
      await send(chosen, allowPaid);
    } finally {
      sending.current = false;
      setStarting(false);
    }
  };

  const stop = async () => {
    if (!run) return;
    setError('');
    setStopLost('');
    try {
      await getJson(`${RUN}/stop`, STOP_FAILED, postJson({ session_id: run.session_id }));
    } catch {
      setStopLost(run.run_id);
    }
    await refresh();
  };

  const ledger = ((view?.steps ?? []) as Step[]).slice().reverse();
  const unknown = press.unknownStarts();
  const higher = run ? higherStep(run, ledger) : null;

  return (
    <section className="m-strat" aria-label="Repeat until done">
      <p className="m-note">
        TOOL asks a model again and again until a step scores {TARGET.toFixed(2)} or more (the model&apos;s own estimate) or a
        limit is reached. Closing this page does not stop a run.
      </p>
      <label>
        Goal
        <textarea aria-label="Goal" rows={3} value={goal} onChange={(e) => setGoal(e.target.value)} />
      </label>
      <label>
        What may be used
        <select
          aria-label="What may be used"
          value={privacy}
          disabled={starting}
          onChange={(e) => {
            setPrivacy(e.target.value);
            level.current = e.target.value;
            setPicked('');
            clearTick();
            setModels(null);
            setListFailed(false);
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
      <label>
        Model
        <select
          aria-label="Model"
          value={picked}
          onChange={(e) => {
            setPicked(e.target.value);
            setTick(false);
          }}
        >
          <option value="">Choose a model</option>
          {usable.map((m) => (
            <option key={modelKey(m)} value={modelKey(m)}>
              {m.name}
              {m.paid ? ' (paid)' : ''}
            </option>
          ))}
        </select>
      </label>
      <div role="status">
        {models?.held && <p className="m-note">{models.held}</p>}
        {models && models.paid !== true && (
          <p className="m-note">
            {models.paid === false
              ? 'Paid models are off in Settings, so none is offered.'
              : 'TOOL could not read whether paid models are allowed, so none is offered.'}
          </p>
        )}
        {note && <p className="m-note">{note}</p>}
      </div>
      {listFailed && (
        <p className="m-problem" role="alert">
          {MODELS_FAILED}{' '}
          <button type="button" className="m-text-button" onClick={() => void readModels(privacy)}>
            Read it again
          </button>
        </p>
      )}
      <label>
        Most steps (calls)
        <input aria-label="Most steps (calls)" inputMode="numeric" value={steps} onChange={(e) => setSteps(e.target.value)} />
      </label>
      {view && !limited && <p className="m-problem">{NO_LIMITS}</p>}
      {limited && !stepsOk && <p className="m-problem">Enter a whole number of steps from 1 to {mostSteps}.</p>}
      <label>
        Most cost ($)
        <input aria-label="Most cost ($)" inputMode="decimal" value={money} onChange={(e) => setMoney(e.target.value)} />
      </label>
      {limited && !moneyOk && <p className="m-problem">Enter a cost above $0 and at most ${mostMoney.toFixed(2)}.</p>}
      <p className="m-note">Each step is one call. A run also ends after {press.RUN_MINUTES} minutes or 150,000 tokens.</p>
      {chosen?.paid && (
        <label className="m-strat-tick">
          <input
            type="checkbox"
            aria-label="Allow paid models for this run"
            checked={tick}
            onChange={(e) => setTick(e.target.checked)}
          />
          Allow paid models for this run
        </label>
      )}
      <button type="button" className="m-pill m-strong" disabled={!canStart} onClick={() => void start(false)}>
        {starting ? 'Starting…' : 'Start'}
      </button>
      {asking && press.unsettled().length > 0 && (
        <div role="alert">
          <p className="m-problem">
            {press.unsettled().some((p) => p.state === 'unknown')
              ? 'The last start could not be confirmed and may still be running.'
              : 'A start is still on its way.'}{' '}
            Start another one?
          </p>
          {blocked && <p className="m-note">{blocked}</p>}
          <button type="button" className="m-pill" disabled={!canStart} onClick={() => void start(true)}>
            Start another
          </button>
          <button type="button" className="m-pill" onClick={() => setAsking(false)}>
            Cancel
          </button>
        </div>
      )}
      {unknown.length > 0 && (
        <p className="m-problem" role="alert">
          {UNCONFIRMED}
          {unknown.some((p) => p.paid) ? ' Paid calls may be billed.' : ''}
        </p>
      )}
      {error && (
        <p className="m-problem" role="alert">
          {error}
        </p>
      )}
      {problem && (
        <p className="m-problem" role="alert">
          {problem} A run may still be going.{' '}
          <button type="button" className="m-text-button" onClick={() => void refresh()}>
            Check again
          </button>
        </p>
      )}
      {run && (
        <div aria-live="polite">
          <p>
            <strong>{stateLabel(run.state)}.</strong> {run.why}
          </p>
          {running && stopLost === run.run_id && (
            <p className="m-problem" role="alert">
              {STOP_FAILED}
            </p>
          )}
          {running && (
            <button type="button" className="m-pill" onClick={() => void stop()}>
              Stop
            </button>
          )}
          {run.result !== null && <pre>{run.result}</pre>}
          {run.result === null && !running && <p>This run has no readable answer.</p>}
          {higher && (
            <>
              <p>{higher.text}</p>
              <details key={higher.id}>
                <summary>Show that answer</summary>
                <pre>{higher.answer}</pre>
              </details>
            </>
          )}
          <ol>
            {ledger.map((s) => (
              <li key={s.trial_id}>
                <strong>{s.strategist_model}</strong>: {s.status === 'in_flight' ? 'running' : s.status}. {scoreLine(s)}
                <br />
                {known(`${stepTokens(s)} · ${stepCost(s)}`)} · {took(s.wall_ms)} · {new Date(s.created_at).toLocaleTimeString()}
              </li>
            ))}
          </ol>
          {ledger.length > 0 && <p>Total: {known(totals(ledger))}</p>}
        </div>
      )}
    </section>
  );
}
