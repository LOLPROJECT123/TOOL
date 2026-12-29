import { useCallback, useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore } from 'react';
import type { FormEvent } from 'react';
import { failuresFor, messageOf } from '../../mobile/shell/reach';
import { ALL_CHATS, changeAll, changeChat, goOn, readStatus, store } from './api';
import {
  LIMIT_PROBLEM,
  chatChoice,
  everyChatText,
  cutNames,
  failureWords,
  focusAfter,
  headline,
  limitEndsPause,
  numbered,
  parseLimit,
  showNewest,
  sourceText,
  tappedElsewhere,
  thresholdText,
  turn,
  windowText,
  withLimit,
  type Choice,
  type Saving,
  type Setting,
  type Status,
} from './logic';
import './autocompact.css';

interface Props {
  /** The chat this panel is about. Give the panel `key={sid}`. */
  sid: string;
  chatName: string;
  /** Where the next message goes. */
  provider?: string;
  modelId?: string;
  /** That model's address, as a send gives it. */
  endpoint?: string;
}

const CHOICES: [Choice, string][] = [
  ['all', 'As in all chats'],
  ['on', 'On'],
  ['off', 'Off'],
];

/** One row of buttons; the pressed one is what is saved. */
function Choices(props: {
  label: string;
  items: [Choice, string][];
  chosen: Choice;
  busy: boolean;
  onChoose: (choice: Choice) => void;
}) {
  return (
    <div className="ac-choices" role="group" aria-label={props.label}>
      {props.items.map(([choice, text]) => (
        <button
          key={choice}
          type="button"
          className={choice === props.chosen ? 'ac-button ac-main' : 'ac-button'}
          aria-pressed={choice === props.chosen}
          aria-disabled={props.busy}
          onClick={() => !props.busy && choice !== props.chosen && props.onChoose(choice)}
        >
          {text}
        </button>
      ))}
    </div>
  );
}

export function AutoCompactPanel({ sid, chatName, provider, modelId, endpoint }: Props) {
  const [status, setStatus] = useState<Status | null>(null);
  const [readProblem, setReadProblem] = useState<string | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  /** What is typed in the field; `null` follows what is saved. */
  const [draft, setTyped] = useState<string | null>(() => store.drafts.get(sid) ?? null);
  const setDraft = useCallback(
    (next: string | null) => {
      if (next === null) store.drafts.delete(sid);
      else store.drafts.set(sid, next);
      setTyped(next);
    },
    [sid],
  );
  const heading = useRef<HTMLHeadingElement>(null);
  const changes = useSyncExternalStore(store.subscribe, store.snapshot);
  const saving = Boolean(changes.running[sid]);
  const savingAll = Boolean(changes.running[ALL_CHATS]);
  const busy = saving || savingAll;
  const reads = useRef(0);
  const latest = useRef<Promise<void>>(Promise.resolve());

  /** Resolves when the newest read has arrived, also one begun meanwhile. */
  const read = useCallback((): Promise<void> => {
    const mine = ++reads.current;
    const run = async () => {
      try {
        const next = await readStatus(sid, provider && modelId ? { provider, model_id: modelId, endpoint } : undefined);
        if (mine !== reads.current) return latest.current;
        setStatus(next);
        setReadProblem(null);
      } catch (e) {
        if (mine !== reads.current) return latest.current;
        // Old values are not shown as if they still held.
        setStatus(null);
        setReadProblem(messageOf(e, 'Could not read the compaction settings.'));
      }
    };
    latest.current = run();
    return latest.current;
  }, [sid, provider, modelId, endpoint]);

  useEffect(() => {
    const leave = store.view(sid, { failed: setProblem, again: read });
    queueMicrotask(() => void read());
    return () => {
      reads.current += 1;
      leave();
    };
  }, [sid, read]);

  const name = `"${chatName}"`;

  const saveChat = (saving: Saving, edit: (row: Setting) => Setting) => {
    if (!status) return Promise.resolve(false);
    setProblem(null);
    return store.save(sid, failureWords(saving, name), () => changeChat(sid, status, edit));
  };

  const saveAll = (on: boolean) => {
    setProblem(null);
    void store.save(ALL_CHATS, failureWords(on ? 'turnOn' : 'turnOff', 'all chats'), () =>
      changeAll((row) => turn(row, on)),
    );
  };

  const resume = async () => {
    setProblem(null);
    const done = await store.save(sid, failureWords('goOn', name), () => goOn(sid, name));
    // The button is gone now; the focus goes to what became of it.
    if (done) heading.current?.focus();
  };

  const saveLimit = async (e: FormEvent) => {
    e.preventDefault();
    if (busy || draft === null) return;
    const limit = parseLimit(draft);
    if (limit === undefined) {
      setProblem(LIMIT_PROBLEM);
      return;
    }
    // Only a saved limit leaves the field, and only the words that were sent.
    if (await saveChat('limit', (row) => withLimit(row, limit))) {
      const typed = store.drafts.get(sid);
      if (typed !== undefined && parseLimit(typed) === limit) setDraft(null);
    }
  };

  return (
    <div className="ac">
      {readProblem && (
        <p className="ac-problem" role="alert">
          {readProblem}{' '}
          <button type="button" className="ac-button" onClick={() => void read()}>
            Try again
          </button>
        </p>
      )}
      {problem && (
        <p className="ac-problem" role="alert">
          {problem}
        </p>
      )}
      {/* Of a save begun before this panel was opened. */}
      <Failures of={[...failuresFor(changes, sid), ...failuresFor(changes, ALL_CHATS)]} />
      {busy && <p role="status">Saving…</p>}
      {!status && !readProblem && <p role="status">Reading…</p>}

      {status && (
        <>
          <h3 ref={heading} tabIndex={-1}>
            {headline(status)}
          </h3>
          <p className="ac-note">{sourceText(status)}</p>

          <h4>This chat</h4>
          <Choices
            label="This chat"
            items={CHOICES}
            chosen={chatChoice(status.own)}
            busy={busy}
            onChoose={(c) =>
              void saveChat(c === 'all' ? 'asAll' : c === 'on' ? 'turnOn' : 'turnOff', (row) =>
                turn(row, c === 'all' ? null : c === 'on'),
              )
            }
          />
          {status.paused && status.enabled && (
            <button
              type="button"
              className="ac-button ac-main"
              aria-disabled={busy}
              onClick={() => !busy && void resume()}
            >
              Go on shortening
            </button>
          )}

          <h4>All chats</h4>
          <Choices
            label="All chats"
            items={[
              ['on', 'On'],
              ['off', 'Off'],
            ]}
            chosen={status.all.enabled === false ? 'off' : 'on'}
            busy={busy}
            onChoose={(c) => saveAll(c === 'on')}
          />
          <p className="ac-note">A chat with its own choice keeps it.</p>
          <p className="ac-note">Turning it off keeps what is already tucked away.</p>

          <p>Next send: {status.message}</p>
          <p>{windowText(status.window)}</p>
          {thresholdText(status.threshold) && <p>{thresholdText(status.threshold)}</p>}

          <form className="ac-form" onSubmit={(e) => void saveLimit(e)}>
            <label htmlFor={`ac-limit-${sid}`}>This chat's limit in tokens (empty means the usual)</label>
            <input
              id={`ac-limit-${sid}`}
              inputMode="numeric"
              autoComplete="off"
              value={draft ?? (status.own.limit_tokens === null ? '' : String(status.own.limit_tokens))}
              onChange={(e) => setDraft(e.target.value)}
            />
            {limitEndsPause(status) && <p className="ac-note">Saving a limit also ends the pause.</p>}
            <button type="submit" className="ac-button" aria-disabled={busy || draft === null}>
              Save limit
            </button>
          </form>
          {everyChatText(status) && <p className="ac-note">{everyChatText(status)}</p>}
        </>
      )}

      <p>
        Earlier messages are shortened on the computer running Harness, without a model, and can be put back, the newest
        round first. Nothing is deleted. Pinned messages stay whole.
      </p>
    </div>
  );
}

/**
 * Failed saves, the newest first, each with its Dismiss, under one limit of
 * height together.
 */
function Failures({ of }: { of: [string, string][] }) {
  const area = useRef<HTMLDivElement>(null);
  const known = useRef(new Set<string>());
  /** The notice whose × a finger or the mouse went down on. */
  const pressed = useRef<string | null>(null);
  useLayoutEffect(() => {
    known.current = showNewest(area.current, known.current, of);
  });
  if (of.length === 0) return null;
  return (
    <div className="ac-notices" ref={area}>
      {numbered(of).map(({ key, text, place }) => (
        <p key={key} className="ac-problem ac-notice" role={store.role(key)}>
          <span className="ac-words">
            {place && <span aria-hidden="true">{place}</span>}
            {cutNames(text) === text ? (
              text
            ) : (
              <>
                <span aria-hidden="true">{cutNames(text)}</span>
                <span className="ac-full">{text}</span>
              </>
            )}
          </span>
          <button
            type="button"
            className="ac-dismiss"
            aria-label="Dismiss"
            onPointerDown={() => (pressed.current = key)}
            onPointerCancel={() => (pressed.current = null)}
            onClick={(e) => {
              const down = pressed.current;
              pressed.current = null;
              // A new notice came in above between the press and the release.
              if (e.detail > 0 && tappedElsewhere(down, key)) return;
              focusAfter(e.currentTarget);
              store.dismiss(key);
            }}
          >
            ×
          </button>
        </p>
      ))}
    </div>
  );
}

/**
 * Saves that failed after their panel was closed. Put it on the page;
 * `active`: the notices can be seen there.
 */
export function AutoCompactNotices({ active }: { active: boolean }) {
  const { failed } = useSyncExternalStore(store.subscribe, store.snapshot);
  // What was said in sight is not said again when it comes back.
  useEffect(() => (active ? () => store.pageLeft() : undefined), [active]);
  return <Failures of={Object.entries(failed)} />;
}
