import { useCallback, useEffect, useMemo, useState } from 'react';
import type { FormEvent } from 'react';
import type { SessionRecord } from '../../types';
import { Icon } from '../shell/icons';
import { ICONS } from '../shell/iconPaths';
import { getJson, messageOf, postJson } from '../shell/reach';
import { Sheet } from '../shell/Sheet';
import {
  buildProjects,
  cardKindLabel,
  filterProjects,
  formatRelativeTime,
  loadPinnedIds,
  privacyLabel,
  savePinnedIds,
  togglePinnedId,
} from './projects';
import type { InboxCard, InboxSnapshot, ProjectFilter, ProjectItem } from './projects';
import './projects.css';

const PIN_ICON = 'M12 3l2.4 5.2 5.6.6-4.2 3.8 1.2 5.4L12 15.2 7 18l1.2-5.4L4 8.8l5.6-.6Z';
const REFRESH_ICON = 'M4 12a8 8 0 0 1 13.7-5.7L20 8.5M20 4v4.5h-4.5M20 12a8 8 0 0 1-13.7 5.7L4 15.5M4 20v-4.5h4.5';

const COULD_NOT_PROJECTS = 'Could not load your projects.';
const COULD_NOT_INBOX = 'Could not check what needs you.';
const COULD_NOT_CREATE = 'Could not create the project.';

export default function ProjectsScreen() {
  const [sessions, setSessions] = useState<SessionRecord[] | null>(null);
  const [sessionsProblem, setSessionsProblem] = useState<string | null>(null);

  const [needsYou, setNeedsYou] = useState<InboxCard[] | null>(null);
  const [inboxProblem, setInboxProblem] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);

  const [pinnedIds, setPinnedIds] = useState<string[]>(() => loadPinnedIds().ids);
  const [pinStorageOk, setPinStorageOk] = useState<boolean>(() => loadPinnedIds().storageOk);

  const [filter, setFilter] = useState<ProjectFilter>('all');
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [showNew, setShowNew] = useState(false);

  const [newTitle, setNewTitle] = useState('');
  const [creating, setCreating] = useState(false);
  const [createProblem, setCreateProblem] = useState<string | null>(null);

  const applySnapshot = useCallback(async () => {
    const [sessionsRes, inboxRes] = await Promise.allSettled([
      getJson<SessionRecord[]>('/api/sessions', COULD_NOT_PROJECTS),
      getJson<InboxSnapshot>('/api/inbox', COULD_NOT_INBOX),
    ]);

    if (sessionsRes.status === 'fulfilled') {
      setSessions(Array.isArray(sessionsRes.value) ? sessionsRes.value : []);
      setSessionsProblem(null);
    } else {
      setSessionsProblem(messageOf(sessionsRes.reason, COULD_NOT_PROJECTS));
    }

    if (inboxRes.status === 'fulfilled' && Array.isArray(inboxRes.value?.needs_you)) {
      setNeedsYou(inboxRes.value.needs_you);
      setInboxProblem(null);
    } else if (inboxRes.status === 'rejected') {
      setNeedsYou(null);
      setInboxProblem(messageOf(inboxRes.reason, COULD_NOT_INBOX));
    } else {
      setNeedsYou(null);
      setInboxProblem(COULD_NOT_INBOX);
    }

    setLoading(false);
  }, []);

  const refresh = useCallback(async () => {
    setLoading(true);
    await applySnapshot();
  }, [applySnapshot]);

  useEffect(() => {
    let active = true;
    const loadInitial = async () => {
      const [sessionsRes, inboxRes] = await Promise.allSettled([
        getJson<SessionRecord[]>('/api/sessions', COULD_NOT_PROJECTS),
        getJson<InboxSnapshot>('/api/inbox', COULD_NOT_INBOX),
      ]);
      if (!active) return;

      if (sessionsRes.status === 'fulfilled') {
        setSessions(Array.isArray(sessionsRes.value) ? sessionsRes.value : []);
        setSessionsProblem(null);
      } else {
        setSessionsProblem(messageOf(sessionsRes.reason, COULD_NOT_PROJECTS));
      }

      if (inboxRes.status === 'fulfilled' && Array.isArray(inboxRes.value?.needs_you)) {
        setNeedsYou(inboxRes.value.needs_you);
        setInboxProblem(null);
      } else if (inboxRes.status === 'rejected') {
        setNeedsYou(null);
        setInboxProblem(messageOf(inboxRes.reason, COULD_NOT_INBOX));
      } else {
        setNeedsYou(null);
        setInboxProblem(COULD_NOT_INBOX);
      }

      setLoading(false);
    };
    void loadInitial();
    return () => {
      active = false;
    };
  }, []);

  const projects = useMemo(
    () => (sessions === null ? [] : buildProjects(sessions, needsYou, pinnedIds)),
    [sessions, needsYou, pinnedIds],
  );

  const visibleProjects = useMemo(() => filterProjects(projects, filter), [projects, filter]);
  const selectedProject: ProjectItem | null = useMemo(
    () => projects.find((p) => p.id === selectedId) ?? null,
    [projects, selectedId],
  );

  const waitingTotal = useMemo(() => {
    if (needsYou === null) return null;
    return projects.reduce((sum, p) => sum + (p.waitingCount ?? 0), 0);
  }, [needsYou, projects]);

  const pinnedTotal = useMemo(() => projects.filter((p) => p.pinned).length, [projects]);

  const handleTogglePin = (projectId: string) => {
    setPinnedIds((prev) => {
      const next = togglePinnedId(prev, projectId);
      setPinStorageOk(savePinnedIds(next));
      return next;
    });
  };

  const handleCreate = async (e: FormEvent) => {
    e.preventDefault();
    const trimmed = newTitle.trim();
    if (!trimmed) {
      setCreateProblem('Enter a project name.');
      return;
    }
    setCreating(true);
    setCreateProblem(null);
    try {
      await getJson<SessionRecord>(
        '/api/sessions',
        COULD_NOT_CREATE,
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
      setNewTitle('');
      setShowNew(false);
      await refresh();
    } catch (err) {
      setCreateProblem(messageOf(err, COULD_NOT_CREATE));
    } finally {
      setCreating(false);
    }
  };

  return (
    <section aria-label="Projects">
      <div className="m-proj-toolbar">
        <button type="button" className="m-pill m-strong" onClick={() => setShowNew(true)}>
          <Icon path={ICONS.new} size={18} />
          <span>New project</span>
        </button>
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
          Pinned ({pinnedTotal})
        </button>
      </div>

      {!pinStorageOk && (
        <p className="m-note" role="status">
          Pins are kept for this session only because this device refused storage.
        </p>
      )}

      {sessionsProblem && (
        <p className="m-problem" role="alert">
          {sessionsProblem}
        </p>
      )}

      {inboxProblem && (
        <p className="m-note" role="status">
          Waiting-on-you status could not be read: {inboxProblem}
        </p>
      )}

      {loading && sessions === null ? (
        <p className="m-note">Loading projects…</p>
      ) : visibleProjects.length === 0 ? (
        <div className="m-proj-empty">
          {sessions !== null && projects.length === 0 ? (
            <>
              <strong>No projects yet</strong>
              <p>Start a local-only project thread to keep work organized.</p>
              <button type="button" className="m-pill m-strong" onClick={() => setShowNew(true)}>
                New project
              </button>
            </>
          ) : filter === 'waiting' && needsYou === null ? (
            <>
              <strong>Waiting status unavailable</strong>
              <p>Harness could not read open requests right now, so waiting projects cannot be filtered.</p>
            </>
          ) : (
            <>
              <strong>No matching projects</strong>
              <p>Try switching back to All projects.</p>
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
                  onClick={() => setSelectedId(project.id)}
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
                  aria-pressed={project.pinned}
                  aria-label={project.pinned ? `Unpin ${project.name}` : `Pin ${project.name}`}
                  onClick={() => handleTogglePin(project.id)}
                >
                  <Icon path={PIN_ICON} size={20} />
                </button>
              </div>
              <div className="m-proj-meta">
                <span>
                  {project.threadCount} {project.threadCount === 1 ? 'thread' : 'threads'}
                </span>
                <span>Active {formatRelativeTime(project.lastActive)}</span>
              </div>
            </li>
          ))}
        </ul>
      )}

      {selectedProject && (
        <Sheet title={selectedProject.name} onClose={() => setSelectedId(null)}>
          <div className="m-scroll">
            <p className="m-note">
              {selectedProject.threadCount} {selectedProject.threadCount === 1 ? 'thread' : 'threads'} ·{' '}
              {selectedProject.waitingCount === null
                ? 'Waiting status unknown'
                : `${selectedProject.waitingCount} waiting on you`}
            </p>
            {selectedProject.sessions.map((thread) => {
              const cards = selectedProject.waitingBySessionId[thread.id] ?? [];
              return (
                <article key={thread.id} className="m-proj-thread">
                  <span className="m-proj-thread-title">{thread.title || 'Untitled chat'}</span>
                  <div className="m-proj-meta">
                    <span>{privacyLabel(thread.privacy_class)}</span>
                    <span>{thread.model_id || 'Local model'}</span>
                    <span>{formatRelativeTime(thread.updated_at || thread.created_at)}</span>
                  </div>
                  {cards.map((card) => (
                    <div key={card.id} className="m-proj-wait-card">
                      <strong>{cardKindLabel(card.kind)}:</strong> {card.title}
                      {card.summary ? <div>{card.summary}</div> : null}
                      {card.kind === 'secret_request' ? (
                        <div className="m-note">Enter API keys in the full layout.</div>
                      ) : null}
                    </div>
                  ))}
                </article>
              );
            })}
          </div>
        </Sheet>
      )}

      {showNew && (
        <Sheet title="New project" onClose={() => setShowNew(false)}>
          <form onSubmit={(e) => void handleCreate(e)}>
            <p className="m-note">
              Creates a Local Only project thread on this device using the built-in local model.
            </p>
            <div className="m-proj-field">
              <label htmlFor="m-proj-name">Project name</label>
              <input
                id="m-proj-name"
                type="text"
                value={newTitle}
                onChange={(e) => setNewTitle(e.target.value)}
                placeholder="e.g. Launch plan"
                autoFocus
                disabled={creating}
              />
            </div>
            {createProblem && (
              <p className="m-problem" role="alert">
                {createProblem}
              </p>
            )}
            <div className="m-proj-actions">
              <button type="submit" className="m-pill m-strong" disabled={creating}>
                {creating ? 'Creating…' : 'Create project'}
              </button>
              <button type="button" className="m-pill" onClick={() => setShowNew(false)} disabled={creating}>
                Cancel
              </button>
            </div>
          </form>
        </Sheet>
      )}
    </section>
  );
}
