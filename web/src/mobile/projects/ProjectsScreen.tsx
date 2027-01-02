import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import type { FormEvent } from 'react';
import type { SessionRecord } from '../../types';
import { Icon } from '../shell/icons';
import { ICONS } from '../shell/iconPaths';
import { afterDismiss, changeBoard, chatCheck, getJson, messageOf, openKept, postJson, shortName, statusText, stillRunning } from '../shell/reach';
import { Sheet } from '../shell/Sheet';
import { waiting } from '../shell/waiting';
import QuestionAnswer from './QuestionAnswer';
import {
  MAY_NOT_ANSWER,
  acknowledgeAnswer,
  aggregateProjects,
  answerBoard,
  answerState,
  cardKindLabel,
  clearSavedAnswer,
  discardAnswer,
  filterProjects,
  hasUnsentAnswer,
  onAnswerSettled,
  formatCheckedTime,
  formatRelativeTime,
  modelLabel,
  openRequestCount,
  parseInboxNeedsYou,
  parseSessionsResponse,
  privacyLabel,
  projectNameFromId,
} from './projects';
import { PINS_KEPT, dismissPinProblem, forgetPin, pinState, readPins, setPin } from './pins';
import type { InboxCard, InboxSnapshot, ProjectFilter, ProjectItem } from './projects';
import './projects.css';

const PIN_ICON = 'M12 3l2.4 5.2 5.6.6-4.2 3.8 1.2 5.4L12 15.2 7 18l1.2-5.4L4 8.8l5.6-.6Z';
const REFRESH_ICON = 'M4 12a8 8 0 0 1 13.7-5.7L20 8.5M20 4v4.5h-4.5M20 12a8 8 0 0 1-13.7 5.7L4 15.5M4 20v-4.5h4.5';

const COULD_NOT_CHATS = 'Could not load your chats.';
const COULD_NOT_INBOX = 'Could not check what needs you.';
const THREAD_PAGE_SIZE = 50;
const NO_IDS: string[] = [];

// Lives as long as the page, so a request is not forgotten with the screen.
const newChats = changeBoard<string>();

export default function ProjectsScreen() {
  const [sessions, setSessions] = useState<SessionRecord[] | null>(null);
  const [sessionsProblem, setSessionsProblem] = useState<string | null>(null);

  const [needsYou, setNeedsYou] = useState<InboxCard[] | null>(null);
  const [inboxProblem, setInboxProblem] = useState<string | null>(null);
  const [checkedAt, setCheckedAt] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);

  const pins = useSyncExternalStore(pinState.subscribe, pinState.get);
  const pinsKnown = pins.ids !== null;
  const pinnedIds = (pins.ids ?? NO_IDS) as string[];

  const [filter, setFilter] = useState<ProjectFilter>('all');
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [visibleThreads, setVisibleThreads] = useState(THREAD_PAGE_SIZE);
  const [showNew, setShowNew] = useState(false);

  const [newTitle, setNewTitle] = useState('');
  const [createProblem, setCreateProblem] = useState<string | null>(null);
  const changes = useSyncExternalStore(newChats.subscribe, newChats.get);
  const newChange = changes.running.new;
  const creating = newChange !== undefined;
  // This form's own request is running (not one left behind).
  const creatingHere = creating && !newChange.left;

  const answerFailures = useSyncExternalStore(answerBoard.subscribe, answerBoard.get);
  const answers = useSyncExternalStore(answerState.subscribe, answerState.get);
  const [inboxForbidden, setInboxForbidden] = useState(false);
  // Closing the sheet with words not sent was asked for.
  const [askClose, setAskClose] = useState(false);

  const mountedRef = useRef(true);
  const snapshotSeqRef = useRef(0);
  const createGenRef = useRef(0);
  // The open form was filled with words kept from a failed request.
  const fromKeptRef = useRef(false);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const applySnapshot = useCallback(async () => {
    const seq = ++snapshotSeqRef.current;
    void readPins();
    const [sessionsRes, inboxRes] = await Promise.allSettled([
      getJson<unknown>('/api/sessions', COULD_NOT_CHATS),
      getJson<InboxSnapshot>('/api/inbox', COULD_NOT_INBOX),
    ]);
    if (!mountedRef.current || snapshotSeqRef.current !== seq) return;

    if (sessionsRes.status === 'fulfilled') {
      const parsed = parseSessionsResponse(sessionsRes.value);
      if (parsed === null) {
        setSessions(null);
        setSessionsProblem(COULD_NOT_CHATS);
      } else {
        setSessions(parsed);
        setSessionsProblem(null);
      }
    } else {
      setSessions(null);
      setSessionsProblem(messageOf(sessionsRes.reason, COULD_NOT_CHATS));
    }

    setInboxForbidden(inboxRes.status === 'rejected' && (inboxRes.reason as { status?: unknown })?.status === 403);
    if (inboxRes.status === 'fulfilled') {
      const parsedInbox = parseInboxNeedsYou(inboxRes.value?.needs_you);
      if (parsedInbox === null) {
        setNeedsYou(null);
        setInboxProblem(COULD_NOT_INBOX);
      } else {
        setNeedsYou(parsedInbox);
        setInboxProblem(null);
      }
    } else {
      setNeedsYou(null);
      setInboxProblem(messageOf(inboxRes.reason, COULD_NOT_INBOX));
    }

    setCheckedAt(formatCheckedTime(new Date()));
    setLoading(false);
  }, []);

  const refresh = useCallback(async () => {
    setLoading(true);
    await applySnapshot();
  }, [applySnapshot]);

  useEffect(() => {
    let cancelled = false;
    queueMicrotask(() => {
      if (!cancelled) void applySnapshot();
    });
    return () => {
      cancelled = true;
    };
  }, [applySnapshot]);

  const aggregated = useMemo(
    () => (sessions === null ? { projects: [], orphanWaitingCards: [], waitingTotal: null } : aggregateProjects(sessions, needsYou, pinnedIds)),
    [sessions, needsYou, pinnedIds],
  );

  const { projects, orphanWaitingCards, waitingTotal } = aggregated;

  const visibleProjects = useMemo(() => filterProjects(projects, filter), [projects, filter]);
  const selectedProject: ProjectItem | null = useMemo(
    () => projects.find((p) => p.id === selectedId) ?? null,
    [projects, selectedId],
  );

  const pinnedTotal = useMemo(() => projects.filter((p) => p.pinned).length, [projects]);
  const showOtherRequests =
    sessions !== null &&
    orphanWaitingCards.length > 0 &&
    (filter === 'all' || filter === 'waiting');

  const projectCards = selectedProject?.waitingCards ?? [];

  const closeSheet = () => {
    setAskClose(false);
    setSelectedId(null);
  };
  const askToCloseSheet = () => {
    if (hasUnsentAnswer(projectCards)) setAskClose(true);
    else closeSheet();
  };

  const handleOpenProject = (projectId: string) => {
    setAskClose(false);
    setSelectedId(projectId);
    setVisibleThreads(THREAD_PAGE_SIZE);
  };

  /** After a change here: the number on the More tab is read again too. */
  const readAfterChange = useCallback(() => {
    waiting.askAgain();
    return refresh();
  }, [refresh]);

  useEffect(() => {
    const unwatch = newChats.watch(() => void readAfterChange());
    return () => {
      unwatch();
      newChats.leaveScreen();
    };
  }, [readAfterChange]);

  useEffect(() => {
    const stop = onAnswerSettled(() => readAfterChange());
    return () => {
      stop();
      answerBoard.leaveScreen();
      clearSavedAnswer();
    };
  }, [readAfterChange]);

  const openNewSheet = () => {
    createGenRef.current += 1;
    // Words from a request that failed unseen come back.
    const { words, fromKept } = openKept(newChats, 'new', newTitle);
    fromKeptRef.current = fromKept;
    setNewTitle(words);
    setCreateProblem(null);
    setShowNew(true);
  };

  const closeNewSheet = () => {
    createGenRef.current += 1;
    // Kept words were shown: closing gives them up.
    if (fromKeptRef.current) {
      newChats.forget('new');
      setNewTitle('');
    }
    newChats.leave('new');
    setCreateProblem(null);
    setShowNew(false);
  };

  const handleCreate = async (e: FormEvent) => {
    e.preventDefault();
    if (creating) return;
    const trimmed = newTitle.trim();
    if (!trimmed) {
      setCreateProblem('Enter a chat title.');
      return;
    }
    const gen = ++createGenRef.current;
    setCreateProblem(null);
    const name = shortName(trimmed);
    const what = `Could not create "${name}"`;
    const created = await newChats.run(
      'new',
      {
        running: stillRunning('creating', name),
        failed: what,
        action: 'create',
        same: trimmed,
        check: chatCheck(name, trimmed),
        lost: () => {
          setNewTitle((now) => (now.trim() === trimmed ? '' : now));
          if (createGenRef.current === gen) setShowNew(false);
        },
      },
      async () => {
        await getJson<SessionRecord>(
          '/api/sessions',
          what,
          postJson({
            title: trimmed,
            privacy_class: 'local_only',
            provider: 'local_builtin',
            model_id: 'qwen3-4b-local',
            efficiency_mode: 'Auto',
            explanation_level: 'Simple',
            runtime_adapter: 'native',
          }),
        );
      },
      () => (createGenRef.current === gen ? setCreateProblem : null),
      trimmed,
    );
    if (!created || !mountedRef.current) return;
    // Only the words that were sent are cleared.
    setNewTitle((now) => (now.trim() === trimmed ? '' : now));
    if (createGenRef.current === gen) setShowNew(false);
    await readAfterChange();
  };

  const failures = Object.entries(changes.failed).map(([key, message]) => (
    <p key={key} className="m-problem">
      <span role={newChats.role(key)}>{message}</span>{' '}
      <button type="button" className="m-text-button" aria-label={`Dismiss: ${message}`} onClick={() => {
        newChats.dismiss(key);
        setNewTitle((now) => afterDismiss(now, key));
      }}>
        Dismiss
      </button>
    </p>
  ));
  // Always shown, so that a screen reader hears its words change.
  const status = (
    <p className="m-note" role="status" style={{ minHeight: 0, overflowWrap: 'anywhere' }}>
      {statusText(changes)}
    </p>
  );

  // Said here, not on the card: an answered or expired card leaves the list.
  const answerNotes = (
    <>
      <p className="m-note" role="status" style={{ minHeight: 0, overflowWrap: 'anywhere' }}>
        {answers.saved}
      </p>
      {Object.entries(answerFailures.failed).map(([key, message]) => (
        <p key={key} className="m-problem">
          <span role={answerBoard.role(key)}>{message}</span>{' '}
          <button type="button" className="m-text-button" aria-label={`OK: ${message}`} onClick={() => acknowledgeAnswer(key, needsYou)}>
            OK
          </button>
        </p>
      ))}
    </>
  );

  return (
    <section aria-label="Projects">
      <div className="m-proj-toolbar">
        <button type="button" className="m-pill m-strong" onClick={openNewSheet}>
          <Icon path={ICONS.new} size={18} />
          <span>New chat</span>
        </button>
        <div className="m-proj-badges">
          {checkedAt && <span className="m-proj-meta">{checkedAt}</span>}
          <button
            type="button"
            className="m-icon"
            onClick={() => void refresh()}
            disabled={loading}
            aria-label="Refresh projects"
          >
            <Icon path={REFRESH_ICON} size={20} />
          </button>
        </div>
      </div>

      <p className="m-note">Separate projects aren&apos;t available yet. All chats currently share one workspace.</p>
      {pinsKnown && <p className="m-note">{PINS_KEPT}</p>}

      <div className="m-proj-filters" role="group" aria-label="Filter projects">
        <button
          type="button"
          className={filter === 'all' ? 'm-pill m-strong' : 'm-pill'}
          aria-pressed={filter === 'all'}
          onClick={() => setFilter('all')}
        >
          All{sessions !== null ? ` (${projects.length})` : ''}
        </button>
        <button
          type="button"
          className={filter === 'waiting' ? 'm-pill m-strong' : 'm-pill'}
          aria-pressed={filter === 'waiting'}
          onClick={() => setFilter('waiting')}
        >
          Waiting on you{waitingTotal !== null ? ` (${waitingTotal})` : ''}
        </button>
        <button
          type="button"
          className={filter === 'pinned' ? 'm-pill m-strong' : 'm-pill'}
          aria-pressed={filter === 'pinned'}
          onClick={() => setFilter('pinned')}
        >
          Pinned{sessions !== null && pinsKnown ? ` (${pinnedTotal})` : ''}
        </button>
      </div>

      {pins.problem && (
        <p className="m-note" role="status">
          Which projects are pinned is not known. {pins.problem}
        </p>
      )}
      {pins.left && (
        <p className="m-note" role="status">
          Some pins saved in this browser are not in TOOL yet.
        </p>
      )}
      {pins.asked.map((id) => {
        const name = projectNameFromId(id);
        return (
          <p key={id} className="m-note" role="status" style={{ overflowWrap: 'anywhere' }}>
            “{name}” is pinned in this browser, but TOOL does not have that pin. It is not sent again by itself.{' '}
            <button type="button" className="m-text-button" aria-label={`Pin it: ${name}`} disabled={pins.busy[id] === true} onClick={() => void setPin(id, true, name)}>
              Pin it
            </button>{' '}
            <button type="button" className="m-text-button" aria-label={`Forget it: ${name}`} disabled={pins.busy[id] === true} onClick={() => forgetPin(id)}>
              Forget it
            </button>
          </p>
        );
      })}
      {Object.entries(pins.failed).map(([id, message]) => (
        <p key={id} className="m-problem">
          <span role="alert">{message}</span>{' '}
          <button type="button" className="m-text-button" aria-label={`Dismiss: ${message}`} onClick={() => dismissPinProblem(id)}>
            Dismiss
          </button>
        </p>
      ))}

      {status}
      {failures}
      {answerNotes}
      {(inboxForbidden || answers.refused) && <p className="m-note">{MAY_NOT_ANSWER}</p>}

      {sessionsProblem && (
        <p className="m-problem" role="alert">
          {sessionsProblem}
        </p>
      )}
      {sessions === null && needsYou !== null && openRequestCount(needsYou) > 0 && (
        <p className="m-note" role="status">
          {openRequestCount(needsYou) === 1 ? '1 request is' : `${openRequestCount(needsYou)} requests are`} waiting on you, but the chats could not be read.
        </p>
      )}

      {inboxProblem && (
        <p className="m-note" role="status">
          Waiting-on-you status could not be read: {inboxProblem}
        </p>
      )}

      {loading && sessions === null ? (
        <p className="m-note">Loading chats…</p>
      ) : sessions === null ? null : visibleProjects.length === 0 && !showOtherRequests ? (
        <div className="m-proj-empty">
          {projects.length === 0 ? (
            <>
              <strong>No chats yet</strong>
              <p>Start a Local Only chat on the computer running TOOL.</p>
              <button type="button" className="m-pill m-strong" onClick={openNewSheet}>
                New chat
              </button>
            </>
          ) : filter === 'pinned' && !pinsKnown ? (
            <>
              <strong>Pins are not known</strong>
              <p>Refresh to read them again.</p>
            </>
          ) : filter === 'waiting' && needsYou === null ? (
            <>
              <strong>Waiting status unavailable</strong>
              <p>TOOL could not read open requests right now, so waiting items cannot be filtered.</p>
            </>
          ) : (
            <>
              <strong>No matching items</strong>
              <p>Try switching back to All.</p>
              <button type="button" className="m-pill" onClick={() => setFilter('all')}>
                Show all
              </button>
            </>
          )}
        </div>
      ) : (
        <ul className="m-proj-list">
          {visibleProjects.map((project) => (
            <li key={project.id} className="m-proj-card">
              <div className="m-proj-card-head">
                <button
                  type="button"
                  className="m-proj-open"
                  onClick={() => handleOpenProject(project.id)}
                  aria-label={`Open ${project.name}`}
                >
                  <span className="m-proj-title">{project.name}</span>
                  <div className="m-proj-badges">
                    {project.waitingCount === null ? (
                      <span className="m-proj-badge">Waiting unknown</span>
                    ) : project.waitingCount > 0 ? (
                      <span className="m-proj-badge m-proj-badge-wait">
                        {project.waitingCount} waiting on you
                      </span>
                    ) : null}
                    {project.pinned && <span className="m-proj-badge">Pinned</span>}
                  </div>
                </button>
                <button
                  type="button"
                  className="m-icon m-proj-pin"
                  aria-pressed={pinsKnown ? project.pinned : undefined}
                  aria-label={!pinsKnown ? `Pin ${project.name} (pins not known)` : project.pinned ? `Unpin ${project.name}` : `Pin ${project.name}`}
                  aria-busy={pins.busy[project.id] === true}
                  disabled={!pinsKnown}
                  onClick={() => void setPin(project.id, !project.pinned, project.name)}
                >
                  <Icon path={PIN_ICON} size={20} />
                </button>
              </div>
              <div className="m-proj-meta">
                <span>
                  {project.threadCount} {project.threadCount === 1 ? 'chat' : 'chats'}
                </span>
                <span>Active {formatRelativeTime(project.lastActive)}</span>
              </div>
            </li>
          ))}

          {showOtherRequests && (
            <li className="m-proj-card">
              <div className="m-proj-card-head">
                <span className="m-proj-title">Other requests</span>
                <span className="m-proj-badge m-proj-badge-wait">
                  {orphanWaitingCards.length} waiting on you
                </span>
              </div>
              <p className="m-proj-meta">Open requests whose chat is not in the list above.</p>
              {orphanWaitingCards.map((card) => (
                <div key={card.id} className="m-proj-wait-card">
                  <strong>{cardKindLabel(card.kind)}:</strong> {card.title}
                  {card.asked_by_name ? <div className="m-note">{`Asked by agent ${card.asked_by_name}`}</div> : null}
                  {card.summary ? <div>{card.summary}</div> : null}
                  {card.kind === 'secret_request' ? (
                    <div className="m-note">Enter API keys in the full layout, under Needs you.</div>
                  ) : null}
                  <QuestionAnswer key={card.id} card={card} />
                </div>
              ))}
            </li>
          )}
        </ul>
      )}

      {selectedProject && (
        <Sheet title={selectedProject.name} onClose={askToCloseSheet}>
          <div className="m-scroll">
            {askClose && (
              <div className="m-proj-wait-card" role="alert">
                Your answer has not been sent.
                <div className="m-proj-actions">
                  <button type="button" className="m-pill m-strong" onClick={() => setAskClose(false)}>
                    Keep writing
                  </button>
                  <button
                    type="button"
                    className="m-pill"
                    onClick={() => {
                      for (const card of projectCards) discardAnswer(card.id);
                      closeSheet();
                    }}
                  >
                    Throw away
                  </button>
                </div>
              </div>
            )}
            {answerNotes}
            <p className="m-note">
              {selectedProject.threadCount} {selectedProject.threadCount === 1 ? 'chat' : 'chats'} ·{' '}
              {selectedProject.waitingCount === null
                ? 'Waiting status unknown'
                : `${selectedProject.waitingCount} waiting on you`}
            </p>
            {selectedProject.sessions.slice(0, visibleThreads).map((thread) => {
              const cards = selectedProject.waitingBySessionId[thread.id] ?? [];
              return (
                <article key={thread.id} className="m-proj-thread">
                  <span className="m-proj-thread-title">
                    {typeof thread.title === 'string' && thread.title ? thread.title : 'Untitled chat'}
                  </span>
                  <div className="m-proj-meta">
                    <span>{privacyLabel(thread.privacy_class)}</span>
                    <span>{modelLabel(thread.model_id)}</span>
                    <span>{formatRelativeTime(thread.updated_at || thread.created_at)}</span>
                  </div>
                  {cards.map((card) => (
                    <div key={card.id} className="m-proj-wait-card">
                      <strong>{cardKindLabel(card.kind)}:</strong> {card.title}
                      {card.asked_by_name ? <div className="m-note">{`Asked by agent ${card.asked_by_name}`}</div> : null}
                      {card.summary ? <div>{card.summary}</div> : null}
                      {card.kind === 'secret_request' ? (
                        <div className="m-note">Enter API keys in the full layout, under Needs you.</div>
                      ) : null}
                      <QuestionAnswer key={card.id} card={card} />
                    </div>
                  ))}
                </article>
              );
            })}
            {selectedProject.sessions.length > visibleThreads && (
              <div className="m-proj-actions">
                <button
                  type="button"
                  className="m-pill"
                  onClick={() => setVisibleThreads((n) => n + THREAD_PAGE_SIZE)}
                >
                  Show more ({selectedProject.sessions.length - visibleThreads} remaining)
                </button>
              </div>
            )}
          </div>
        </Sheet>
      )}

      {showNew && (
        <Sheet title="New chat" onClose={closeNewSheet}>
          <form onSubmit={(e) => void handleCreate(e)}>
            <p className="m-note">
              Creates a Local Only chat on the computer running TOOL using the built-in local model. Separate projects aren&apos;t available yet.
            </p>
            <div className="m-proj-field">
              <label htmlFor="m-proj-name">Chat title</label>
              <input
                id="m-proj-name"
                type="text"
                value={newTitle}
                onChange={(e) => setNewTitle(e.target.value)}
                placeholder="e.g. Launch plan"
                autoFocus
                disabled={creatingHere}
              />
            </div>
            {createProblem && (
              <p className="m-problem" role="alert">
                {createProblem}
              </p>
            )}
            {status}
            {failures}
            <div className="m-proj-actions">
              <button type="submit" className="m-pill m-strong" disabled={creating}>
                {creatingHere ? 'Creating…' : 'Create chat'}
              </button>
              <button type="button" className="m-pill" onClick={closeNewSheet}>
                {creating ? 'Close' : 'Cancel'}
              </button>
            </div>
          </form>
        </Sheet>
      )}
    </section>
  );
}
