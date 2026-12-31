import { useEffect, useRef, useState } from 'react';
import { flushSync } from 'react-dom';
import { MarkdownRenderer } from '../../components/MarkdownRenderer';
import { hostedModelEntries, modelKey, useHostedModel } from '../../components/EngineHostPanel';
import { ModelPicker, resolveSelection } from '../../components/ModelPicker';
import type { PickedModel, Selected } from '../../components/ModelPicker';
import type { SystemDiscoveryReport } from '../../types';
import { DEFAULT_MODELS, askStartingModel, detectedModels, startingChoice, type Privacy } from '../home/models';
import { Icon } from '../shell/icons';
import { ICONS } from '../shell/iconPaths';
import { getJson, messageOf, onPaired, postJson } from '../shell/reach';
import {
  LOCK_BUTTON, LOCK_RULES, LOCK_WORDS, OFFERED, ONLY_HERE, phoneBadge, choiceName, lockNotTurned, lockStateOf, lockUnconfirmed, mayChoose, refusalHint, sendAs, unsureNote, type LockState,
} from '../../components/privacyLevel';
import { AIRPLANE_NOTE, AIRPLANE_WORDS, TREATED_AS_ON, airplaneOf, type AirplaneState } from '../../components/airplane';
import { onShownAgain } from '../../components/shownAgain';
import { Sheet } from '../shell/Sheet';
import { askLeaves, askTemporary, buildAsk, checkTempChatZeroRows, localOnlyLock, problemAfterSending, type Reply, type Turn } from './api';
import './temp.css';

// The chat lives in this component's memory and nowhere else: nothing goes to
// storage, the address or the page title.

interface Shown extends Turn {
  reply?: Reply;
}

interface Setup {
  discovery: SystemDiscoveryReport;
  start: Selected;
  /** The Local Only lock of the computer running Harness. */
  lock: LockState;
  /** Set on that computer by its environment: no switch here can turn it off. */
  lockByEnv: boolean;
  /** Said apart from the lock: the level chosen here does not change with it. */
  airplane: AirplaneState;
}

/** Who receives the words: the server of an address, else the provider. */
function receiver(provider: string, endpoint?: string): string {
  try {
    return endpoint ? `The server at ${new URL(endpoint).host}` : provider;
  } catch {
    return provider;
  }
}

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === 'object' && !Array.isArray(value);
}

function isValidLocalModel(value: unknown): boolean {
  if (!isPlainRecord(value)) return false;
  if (typeof value.source_runtime !== 'string' || typeof value.name !== 'string') return false;
  if (value.path_or_ref !== undefined && value.path_or_ref !== null && typeof value.path_or_ref !== 'string') return false;
  if (value.quant !== undefined && value.quant !== null && typeof value.quant !== 'string') return false;
  if (value.endpoint !== undefined && value.endpoint !== null && typeof value.endpoint !== 'string') return false;
  return true;
}

function isValidDiscovery(value: unknown): value is SystemDiscoveryReport {
  if (!isPlainRecord(value)) return false;
  if (value.local_models === undefined) return true;
  return Array.isArray(value.local_models) && value.local_models.every(isValidLocalModel);
}

function Message({ turn }: { turn: Shown }) {
  const [copied, setCopied] = useState<'' | 'Copied' | 'Could not copy'>('');
  const mine = turn.role === 'user';
  const r = turn.reply;
  return (
    <li className={mine ? 'm-msg m-mine' : 'm-msg'}>
      <span className="m-hidden">{mine ? 'You:' : 'Model:'}</span>
      <div className="m-bubble">{mine ? turn.content : <MarkdownRenderer content={turn.content || 'The model returned no text.'} />}</div>
      {r && (
        <div className="m-meta">
          {r.cut_off && <span>Reply cut off at the length limit</span>}
          {r.cut && <span>Reply cut at 100,000 characters</span>}
          <span>
            {r.model} · {r.residency} ·{' '}
            {r.input_tokens !== null && r.output_tokens !== null
              ? `${r.input_tokens} in / ${r.output_tokens} out (${r.tokens_reported ? 'reported' : 'estimated'})`
              : 'tokens unavailable'}{' '}
            · {r.response_ms !== null ? `${Math.round(r.response_ms)} ms` : 'time unavailable'} ·{' '}
            {r.cost_usd !== null ? `$${r.cost_usd.toFixed(5)}` : 'cost unavailable'}
          </span>
          {!r.usage_recorded && <span>Usage figures for this reply could not be recorded</span>}
          <button
            type="button"
            className="m-text-button"
            onClick={async () => {
              try {
                await navigator.clipboard.writeText(turn.content);
                setCopied('Copied');
              } catch {
                setCopied('Could not copy');
              }
            }}
          >
            {copied || 'Copy'}
          </button>
        </div>
      )}
    </li>
  );
}

function Chat({ onLeft }: { onLeft: () => void }) {
  const [setup, setSetup] = useState<Setup | null>(null);
  const [setupProblem, setSetupProblem] = useState('');
  const [setupTry, setSetupTry] = useState(0);
  const [picked, setPicked] = useState<PickedModel | null>(null);
  const [privacy, setPrivacy] = useState<Privacy>('local_only');
  const [turns, setTurns] = useState<Shown[]>([]);
  const [waiting, setWaiting] = useState<string | null>(null);
  const [draft, setDraft] = useState('');
  const [problem, setProblem] = useState('');
  const [sheet, setSheet] = useState<'model' | 'privacy' | null>(null);
  const [leaving, setLeaving] = useState(false);
  const [said, setSaid] = useState('');
  const [where, setWhere] = useState<{ key: string; leaves: boolean } | null>(null);
  const root = useRef<HTMLDivElement>(null);
  const controller = useRef<AbortController | null>(null);
  const waitingCloudRef = useRef(false);
  const end = useRef<HTMLDivElement>(null);
  const stay = useRef<HTMLButtonElement>(null);
  const box = useRef<HTMLTextAreaElement>(null);
  const hosted = useHostedModel();

  // Orders the reads of the two switches: only the newest is shown.
  const lockAsked = useRef(0);

  useEffect(() => {
    let stale = false;
    const before = lockAsked.current;
    (async () => {
      try {
        const [lock, discovery] = await Promise.all([
          getJson<unknown>('/api/settings/local-only', 'Could not read the privacy level.'),
          getJson<unknown>('/api/discovery', 'Could not look for models.'),
        ]);
        localOnlyLock(lock);
        if (!isValidDiscovery(discovery)) throw new Error('Could not look for models.');
        const start = startingChoice(discovery, await askStartingModel());
        if (stale) return;
        setSetupProblem('');
        setSetup({ discovery, start, lock: lockStateOf(lock), lockByEnv: (lock as { source?: unknown }).source === 'env', airplane: airplaneOf(lock) });
        // Shown again meanwhile: what this read said is from before.
        if (before !== lockAsked.current) void readLock();
      } catch (e) {
        if (!stale) setSetupProblem(messageOf(e, 'Could not get ready to chat.'));
      }
    })();
    return () => {
      stale = true;
    };
  }, [setupTry]);

  // Leaving the screen ends the wait.
  useEffect(
    () => () => {
      controller.current?.abort();
      auditController.current?.abort();
    },
    [],
  );

  const unsaved = turns.length > 0 || waiting !== null || draft.trim() !== '';
  useEffect(() => {
    if (!unsaved) return;
    const warn = (e: BeforeUnloadEvent) => e.preventDefault();
    window.addEventListener('beforeunload', warn);
    return () => window.removeEventListener('beforeunload', warn);
  }, [unsaved]);

  useEffect(() => {
    end.current?.scrollIntoView({ block: 'end' });
  }, [turns.length, waiting]);
  useEffect(() => {
    if (leaving) stay.current?.focus();
  }, [leaving]);

  const wanted: Selected | null = picked
    ? { provider: picked.provider, model_id: picked.model_id, hosted: picked.hosted, endpoint: picked.endpoint ?? undefined, name: picked.name, fromPicker: true }
    : (setup?.start ?? null);
  const options = wanted && setup ? [...detectedModels(setup.discovery), ...hostedModelEntries(hosted, modelKey(wanted)), ...DEFAULT_MODELS] : [];
  const selection = wanted ? resolveSelection(options, wanted, null) : null;
  const model = selection?.model;
  const provider = model?.provider;
  const endpoint = model?.endpoint;
  const whereKey = provider ? JSON.stringify([provider, endpoint ?? null]) : '';
  useEffect(() => {
    if (!provider) return;
    let stale = false;
    void askLeaves(provider, endpoint).then((leaves) => {
      if (!stale) setWhere({ key: whereKey, leaves });
    });
    return () => {
      stale = true;
    };
  }, [provider, endpoint, whereKey]);
  // Nothing is sent before it is known where it would go.
  const known = !!model && where?.key === whereKey;
  const cloud = known && where.leaves;

  // The browser can close a panel without asking first (Escape or Back a
  // second time). The chat then comes back with the question.
  useEffect(() => {
    const node = root.current;
    if (!node) return;
    const closed = (e: Event) => {
      const dialog = e.target as HTMLDialogElement;
      if (dialog.open) return;
      if (!dialog.querySelector('.m-temp')) setSheet(null);
      else if (!unsaved) onLeft();
      else {
        dialog.showModal();
        setLeaving(true);
        stay.current?.focus();
      }
    };
    // `close` does not bubble, so it is caught on the way down.
    node.addEventListener('close', closed, true);
    return () => node.removeEventListener('close', closed, true);
  }, [unsaved, onLeft]);
  // A lock that cannot be read counts as on.
  const locked = !!setup && setup.lock !== 'off';
  // While a switch is not known, the send stays here; the choice is kept.
  const level: Privacy = locked ? 'local_only' : setup ? sendAs(privacy, setup.lock, setup.airplane) : privacy;
  const unsure = setup ? unsureNote(privacy, setup.lock, setup.airplane) : null;
  const [lockProblem, setLockProblem] = useState('');
  const [lockSaving, setLockSaving] = useState(false);
  const [auditBusy, setAuditBusy] = useState(false);
  const [auditStatus, setAuditStatus] = useState<{ text: string; isError: boolean } | null>(null);
  const auditController = useRef<AbortController | null>(null);

  const verifyZeroRows = async () => {
    if (auditBusy) return;
    auditController.current?.abort();
    const stop = new AbortController();
    auditController.current = stop;
    setAuditBusy(true);
    setAuditStatus({ text: 'Checking saved rows…', isError: false });
    const result = await checkTempChatZeroRows(stop.signal);
    if (stop.signal.aborted || auditController.current !== stop) return;
    auditController.current = null;
    setAuditBusy(false);
    if ('problem' in result) {
      setAuditStatus({ text: result.problem, isError: true });
      return;
    }
    const { audit } = result;
    if (audit.zero_rows_ok && audit.leaks.length === 0) {
      const count = audit.checked_tables.length;
      if (count > 0) {
        setAuditStatus({
          text: `Verified: 0 saved rows across ${count} ${count === 1 ? 'table' : 'tables'}.`,
          isError: false,
        });
      } else {
        setAuditStatus({
          text: 'Zero-rows check could not verify storage: no tables were checked.',
          isError: true,
        });
      }
    } else if (audit.leaks.length > 0) {
      const summary = audit.leaks.map((l) => `${l.table} (${l.count})`).join(', ');
      setAuditStatus({ text: `Found saved rows in: ${summary}.`, isError: true });
    } else {
      setAuditStatus({ text: 'Zero-rows check failed.', isError: true });
    }
  };

  const airplaneRead = useRef<AirplaneState>('loading');
  const readLock = async () => {
    const mine = ++lockAsked.current;
    const answer = await getJson<unknown>('/api/settings/local-only', 'Could not read the privacy level.').catch(() => null);
    const lock = lockStateOf(answer);
    if (mine !== lockAsked.current) return lock;
    // Seen on: the level here drops to Local Only and stays until chosen again.
    if (lock === 'on') setPrivacy('local_only');
    airplaneRead.current = airplaneOf(answer);
    setSetup((now) => now && { ...now, lock, lockByEnv: (answer as { source?: unknown } | null)?.source === 'env', airplane: airplaneOf(answer) });
    return lock;
  };

  // Shown again: what was read before being away is not current.
  useEffect(
    () =>
      onShownAgain(() => {
        airplaneRead.current = 'loading';
        setSetup((now) => now && { ...now, lock: 'loading', airplane: 'loading' });
        void readLock();
      }),
    [],
  );

  /** The computer's lock, by its own switch only. */
  const setLock = async (on: boolean) => {
    setLockProblem('');
    setLockSaving(true);
    if (on) setPrivacy('local_only');
    try {
      const res = await fetch('/api/settings/local-only', postJson({ enabled: on }, 'PUT'));
      const data = await res.json().catch(() => null);
      if (!res.ok) setLockProblem(lockNotTurned(on, data?.error));
      else if (lockStateOf(data) === 'unreadable') setLockProblem(lockUnconfirmed(on));
    } catch {
      setLockProblem(lockUnconfirmed(on));
    }
    await readLock();
    setLockSaving(false);
  };

  const send = async () => {
    const text = draft.trim();
    if (!text || !model || !known || selection?.problem || waiting !== null) return;
    const stop = new AbortController();
    const wasCloud = cloud;
    controller.current = stop;
    waitingCloudRef.current = wasCloud;
    setProblem('');
    setSaid('');
    setDraft('');
    setWaiting(text);
    const answer = await askTemporary(buildAsk(model, level, turns, text, !!picked), stop.signal);
    // Stopped or left: the words are already back in the box.
    if (stop.signal.aborted) return;
    controller.current = null;
    waitingCloudRef.current = false;
    setWaiting(null);
    if ('reply' in answer) {
      setTurns((all) => [...all, { role: 'user', content: text }, { role: 'assistant', content: answer.reply.text, reply: answer.reply }]);
      setSaid('Reply received.');
    } else {
      setDraft((now) => (now ? `${text}\n\n${now}` : text));
      // The lock is read again: it decides which way on is named. Nothing of this
      // chat is recorded, so choosing another level is always enough here.
      // Refused before it was sent: a lock turned on elsewhere shows on the button and in the sheet.
      if (!answer.refused && !answer.sent) void readLock();
      const line = answer.refused ? refusalHint(answer.refused, await readLock(), privacy, 'api_ok', airplaneRead.current) : null;
      setProblem(`${problemAfterSending(answer.problem, answer.sent, wasCloud)}${line ? `\n${line}` : ''}`);
    }
  };

  const stopWaiting = () => {
    const text = waiting;
    const wasCloud = waitingCloudRef.current;
    controller.current?.abort();
    controller.current = null;
    waitingCloudRef.current = false;
    setWaiting(null);
    if (text !== null) setDraft((now) => (now ? `${text}\n\n${now}` : text));
    setProblem(
      wasCloud
        ? 'Stopped waiting. Your message is back in the box. A paid provider may still count it.'
        : 'Stopped waiting. Your message is back in the box.',
    );
  };

  const requestLeave = () => {
    if (sheet) setSheet(null);
    else if (unsaved) setLeaving(true);
    else onLeft();
  };

  return (
    <div ref={root} className="m-temp-root">
      <Sheet title="Temporary chat" onClose={requestLeave}>
        <div className="m-temp">
          <div className="m-temp-top">
            <div className="m-temp-banner" role="note">
              <p>Temporary chat. TOOL doesn't save it. It's gone when you close or leave it.</p>
              {cloud && <p>{receiver(model!.provider, model!.endpoint)} receives your messages and may keep them under its own terms.</p>}
            </div>
            {setupProblem && (
              <p className="m-problem">
                <span role="alert">{setupProblem}</span>{' '}
                <button type="button" className="m-text-button" onClick={() => setSetupTry((n) => n + 1)}>
                  Try again
                </button>
              </p>
            )}
            {selection?.problem && (
              <p className="m-problem" role="alert">
                This model is not available. Choose another one.
              </p>
            )}
          </div>
          <div className="m-temp-chips">
            <button type="button" className="m-pill m-model" onClick={() => setSheet('model')} disabled={!setup}>
              <span>Model: {model ? model.label : 'unknown'}</span>
            </button>
            <button type="button" className="m-pill" onClick={() => setSheet('privacy')} disabled={!setup}>
              {setup ? phoneBadge(!unsure, level, setup.lock, setup.airplane) : TREATED_AS_ON}
            </button>
            <button type="button" className="m-pill" onClick={() => void verifyZeroRows()} disabled={auditBusy}>
              Verify 0 saved rows
            </button>
          </div>
          {auditStatus && (
            <p className={auditStatus.isError ? 'm-problem' : 'm-meta'} role={auditStatus.isError ? 'alert' : 'status'}>
              {auditStatus.text}
            </p>
          )}

          {leaving && (
            <div role="alertdialog" aria-label="Leave the temporary chat?">
              <p>Leave? This chat is not saved and will be gone.</p>
              <div className="m-temp-actions">
                <button type="button" className="m-pill m-strong" onClick={onLeft}>
                  Leave
                </button>
                <button
                  ref={stay}
                  type="button"
                  className="m-pill"
                  onClick={() => {
                    setLeaving(false);
                    box.current?.focus();
                  }}
                >
                  Stay
                </button>
              </div>
            </div>
          )}

          <div className="m-scroll">
            {turns.length === 0 && waiting === null && <p>No messages yet. The model has no tools, files or memory here.</p>}
            <ol className="m-messages">
              {turns.map((turn, i) => (
                <Message key={i} turn={turn} />
              ))}
              {waiting !== null && <Message turn={{ role: 'user', content: waiting }} />}
            </ol>
            <p className="m-meta" role="status">
              {waiting !== null ? 'Writing the reply…' : said}
            </p>
            <div ref={end} />
          </div>

          <div className="m-dock">
            <p className="m-note" role="status">{unsure}</p>
            <div className={problem ? 'm-problem m-error' : 'm-hidden'} role="alert" style={{ whiteSpace: 'pre-line' }}>
              {problem}
            </div>
            <div className="m-composer">
              <textarea
                ref={box}
                aria-label="Message"
                placeholder="Message"
                autoComplete="off"
                autoCorrect="off"
                spellCheck={false}
                rows={1}
                value={draft}
                onChange={(e) => setDraft(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
                    e.preventDefault();
                    void send();
                  }
                }}
              />
              {waiting !== null ? (
                <button type="button" className="m-round" onClick={stopWaiting} aria-label="Stop waiting">
                  <Icon path={ICONS.stop} />
                </button>
              ) : (
                <button
                  type="button"
                  className="m-round"
                  onClick={() => void send()}
                  disabled={!draft.trim() || !known || !!selection?.problem}
                  aria-label="Send"
                >
                  <Icon path={ICONS.send} />
                </button>
              )}
            </div>
          </div>
        </div>
      </Sheet>

      {/* Beside the chat, not inside it: closing one of these is not leaving. */}
      {sheet === 'model' && model && (
        <Sheet title="Model" onClose={() => setSheet(null)}>
          <div className="m-scroll">
            <ModelPicker
              sessionId={null}
              privacyClass={level}
              current={{ provider: model.provider, model_id: model.model_id, hosted: model.hosted }}
              onChoose={(m) => {
                setPicked(m);
                setProblem('');
                setSheet(null);
              }}
            />
          </div>
        </Sheet>
      )}
      {sheet === 'privacy' && setup && (
        <Sheet title="Privacy" onClose={() => setSheet(null)}>
          <p>This is for this temporary chat only.</p>
          {OFFERED.map((value) => (
            <button
              key={value}
              type="button"
              className="m-row"
              aria-pressed={level === value}
              disabled={locked || !mayChoose(value, privacy, setup.lock, setup.airplane)}
              onClick={() => {
                setPrivacy(value);
                setSheet(null);
              }}
            >
              <span>{choiceName(value, 'API allowed (your own key)')}</span>
            </button>
          ))}
          <p>{ONLY_HERE}</p>
          <p role="status">Local Only lock, for the whole gateway: {LOCK_WORDS[setup.lock]}</p>
          {setup.lock === 'on' && <p>{LOCK_RULES}</p>}
          <p role="status">Airplane Mode: {AIRPLANE_WORDS[setup.airplane]}</p>
          {setup.airplane === 'on' && <p>{AIRPLANE_NOTE}</p>}
          {setup.lockByEnv && <p>Local Only is locked on by that computer and cannot be turned off here.</p>}
          {!setup.lockByEnv && (
            <button type="button" className="m-pill" disabled={lockSaving} onClick={() => void setLock(setup.lock !== 'on')}>
              {LOCK_BUTTON[setup.lock === 'on' ? 'on' : 'off']}
            </button>
          )}
          {setup.lock === 'unreadable' && (
            <button type="button" className="m-pill" onClick={() => void readLock()}>
              Read again
            </button>
          )}
          {lockProblem && <p role="alert">{lockProblem}</p>}
        </Sheet>
      )}
    </div>
  );
}

export default function TempChatScreen() {
  const [open, setOpen] = useState(true);
  // A browser may keep a left page and show it again on Back. The chat is
  // dropped on the way out, before the page is put away.
  useEffect(() => {
    const drop = () => flushSync(() => setOpen(false));
    // A new pairing reloads the page. Emptied first, so it does not ask to stay.
    const forget = onPaired(drop);
    const back = (e: PageTransitionEvent) => {
      if (e.persisted) drop();
    };
    window.addEventListener('pagehide', drop);
    window.addEventListener('pageshow', back);
    return () => {
      forget();
      window.removeEventListener('pagehide', drop);
      window.removeEventListener('pageshow', back);
    };
  }, []);
  if (open) return <Chat onLeft={() => setOpen(false)} />;
  return (
    <>
      <p>The temporary chat is closed. Nothing of it was saved.</p>
      <button type="button" className="m-pill m-strong" onClick={() => setOpen(true)}>
        Start a temporary chat
      </button>
    </>
  );
}
