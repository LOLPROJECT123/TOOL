import { useCallback, useEffect, useRef, useState } from 'react';
import type { FormEvent } from 'react';
import { getJson, messageOf, postJson } from '../shell/reach';
import { Sheet } from '../shell/Sheet';
import {
  DIFF_PAGE_SIZE,
  classifyDiffLines,
  createPendingName,
  diffEmptyState,
  extractUntrackedFiles,
  findMainWorktreePath,
  formatCount,
  formatDeleteResultMessage,
  formatPlainLabel,
  formatTimestamp,
  isAgentWorktree,
  isCurrentRequest,
  isManagedWorktree,
  parseCheckpoints,
  parseOpenSpecChanges,
  parsePrFeedbackItems,
  parseWorktreeDiff,
  parseWorktrees,
  revealHiddenChars,
  shortSha,
  shouldShowForceDelete,
  validateBaseRef,
  validateWorktreeTaskId,
  withFailure,
  withoutFailure,
  worktreeStatusBadge,
  type CheckpointItem,
  type CodeSegment,
  type Failures,
  type OpenSpecChangeEntry,
  type PrFeedbackItem,
  type WorktreeDiff,
  type WorktreeInfo,
} from './logic';
import './code.css';

interface ScreenProps {
  itemId: string | null;
}

interface ListState<T> {
  loading: boolean;
  data: T | null;
  error: string | null;
}

type DiffLoadState =
  | { status: 'loading' }
  | { status: 'error'; message: string }
  | { status: 'ready'; data: WorktreeDiff };

const INITIAL_LIST = { loading: true, data: null, error: null } as const;

const SEGMENTS: { id: CodeSegment; label: string }[] = [
  { id: 'worktrees', label: 'Worktrees' },
  { id: 'changes', label: 'Changes' },
  { id: 'reviews', label: 'Reviews' },
];

export default function CodeScreen({ itemId: _itemId }: ScreenProps) {
  const [segment, setSegment] = useState<CodeSegment>('worktrees');

  const [worktrees, setWorktrees] = useState<ListState<WorktreeInfo[]>>({ ...INITIAL_LIST });
  const [changes, setChanges] = useState<ListState<OpenSpecChangeEntry[]>>({ ...INITIAL_LIST });
  const [prItems, setPrItems] = useState<ListState<PrFeedbackItem[]>>({ ...INITIAL_LIST });
  const [checkpoints, setCheckpoints] = useState<ListState<CheckpointItem[]>>({ ...INITIAL_LIST });

  const [worktreeBanner, setWorktreeBanner] = useState<string | null>(null);
  // Failed creates and deletes, one per worktree. Only Dismiss or a later
  // success of the same one clears it.
  const [failures, setFailures] = useState<Failures>({});
  const bannerRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (worktreeBanner || Object.keys(failures).length > 0) {
      bannerRef.current?.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
    }
  }, [worktreeBanner, failures]);

  const mountedRef = useRef(true);
  const worktreesSeqRef = useRef(0);
  const changesSeqRef = useRef(0);
  const reviewsSeqRef = useRef(0);

  const [diffTarget, setDiffTarget] = useState<WorktreeInfo | null>(null);
  const [diffState, setDiffState] = useState<DiffLoadState>({ status: 'loading' });
  const [diffLimit, setDiffLimit] = useState(DIFF_PAGE_SIZE);
  const [copyStatus, setCopyStatus] = useState<'idle' | 'copied' | 'failed'>('idle');
  const diffGenRef = useRef(0);
  const diffTargetIdRef = useRef<string | null>(null);

  const [createOpen, setCreateOpen] = useState(false);
  const [taskInput, setTaskInput] = useState('');
  const [baseRefInput, setBaseRefInput] = useState('');
  const [createError, setCreateError] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const createGenRef = useRef(0);
  const createOpenRef = useRef(false);
  // Busy belongs to the worktree being made, so reopening the sheet keeps it.
  const creatingRef = useRef<Set<string>>(new Set());
  const [creatingNames, setCreatingNames] = useState<Record<string, boolean>>({});

  const [deleteTarget, setDeleteTarget] = useState<WorktreeInfo | null>(null);
  const [forceDelete, setForceDelete] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [deletingIds, setDeletingIds] = useState<Record<string, boolean>>({});
  const deletingIdsRef = useRef<Set<string>>(new Set());
  const deleteTargetIdRef = useRef<string | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      worktreesSeqRef.current += 1;
      changesSeqRef.current += 1;
      reviewsSeqRef.current += 1;
      diffGenRef.current += 1;
      createGenRef.current += 1;
    };
  }, []);

  const loadWorktrees = useCallback(async () => {
    const seq = ++worktreesSeqRef.current;
    setWorktrees((prev) => ({ loading: true, data: prev.data, error: null }));
    try {
      const raw = await getJson<unknown>('/api/worktrees', 'Could not load worktrees.');
      if (!mountedRef.current || worktreesSeqRef.current !== seq) return;
      const parsed = parseWorktrees(raw);
      setWorktrees((prev) =>
        parsed.ok
          ? { loading: false, data: parsed.value, error: null }
          : { loading: false, data: prev.data, error: parsed.error },
      );
    } catch (e) {
      if (!mountedRef.current || worktreesSeqRef.current !== seq) return;
      setWorktrees((prev) => ({
        loading: false,
        data: prev.data,
        error: messageOf(e, 'Could not load worktrees.'),
      }));
    }
  }, []);

  const loadChanges = useCallback(async () => {
    const seq = ++changesSeqRef.current;
    setChanges((prev) => ({ loading: true, data: prev.data, error: null }));
    try {
      const raw = await getJson<unknown>('/api/openspec/changes', 'Could not load changes.');
      if (!mountedRef.current || changesSeqRef.current !== seq) return;
      const parsed = parseOpenSpecChanges(raw);
      setChanges((prev) =>
        parsed.ok
          ? { loading: false, data: parsed.value, error: null }
          : { loading: false, data: prev.data, error: parsed.error },
      );
    } catch (e) {
      if (!mountedRef.current || changesSeqRef.current !== seq) return;
      setChanges((prev) => ({
        loading: false,
        data: prev.data,
        error: messageOf(e, 'Could not load changes.'),
      }));
    }
  }, []);

  const loadReviews = useCallback(async () => {
    const seq = ++reviewsSeqRef.current;
    setPrItems((prev) => ({ loading: true, data: prev.data, error: null }));
    setCheckpoints((prev) => ({ loading: true, data: prev.data, error: null }));
    const prTask = getJson<unknown>('/api/pr-feedback/items', 'Could not load PR feedback.')
      .then((raw) => {
        if (!mountedRef.current || reviewsSeqRef.current !== seq) return;
        const parsed = parsePrFeedbackItems(raw);
        setPrItems((prev) =>
          parsed.ok
            ? { loading: false, data: parsed.value, error: null }
            : { loading: false, data: prev.data, error: parsed.error },
        );
      })
      .catch((e) => {
        if (!mountedRef.current || reviewsSeqRef.current !== seq) return;
        setPrItems((prev) => ({
          loading: false,
          data: prev.data,
          error: messageOf(e, 'Could not load PR feedback.'),
        }));
      });
    const cpTask = getJson<unknown>('/api/checkpoints', 'Could not load checkpoints.')
      .then((raw) => {
        if (!mountedRef.current || reviewsSeqRef.current !== seq) return;
        const parsed = parseCheckpoints(raw);
        setCheckpoints((prev) =>
          parsed.ok
            ? { loading: false, data: parsed.value, error: null }
            : { loading: false, data: prev.data, error: parsed.error },
        );
      })
      .catch((e) => {
        if (!mountedRef.current || reviewsSeqRef.current !== seq) return;
        setCheckpoints((prev) => ({
          loading: false,
          data: prev.data,
          error: messageOf(e, 'Could not load checkpoints.'),
        }));
      });
    await Promise.all([prTask, cpTask]);
  }, []);

  useEffect(() => {
    let cancelled = false;
    queueMicrotask(() => {
      if (cancelled || !mountedRef.current) return;
      if (segment === 'worktrees') {
        void loadWorktrees();
      } else if (segment === 'changes') {
        void loadChanges();
      } else {
        void loadReviews();
      }
    });
    return () => {
      cancelled = true;
    };
  }, [segment, loadWorktrees, loadChanges, loadReviews]);

  const closeDiff = useCallback(() => {
    diffGenRef.current += 1;
    diffTargetIdRef.current = null;
    setDiffTarget(null);
  }, []);

  const openDiff = useCallback(async (wt: WorktreeInfo) => {
    const gen = diffGenRef.current + 1;
    diffGenRef.current = gen;
    diffTargetIdRef.current = wt.task_id;
    setDiffTarget(wt);
    setDiffLimit(DIFF_PAGE_SIZE);
    setCopyStatus('idle');
    setDiffState({ status: 'loading' });
    try {
      const encoded = encodeURIComponent(wt.task_id);
      const raw = await getJson<unknown>(`/api/worktrees/${encoded}/diff`, 'Could not load diff.');
      if (!mountedRef.current || !isCurrentRequest(diffTargetIdRef.current, wt.task_id, diffGenRef.current, gen)) return;
      const parsed = parseWorktreeDiff(raw);
      if (!parsed.ok) {
        setDiffState({ status: 'error', message: parsed.error });
        return;
      }
      setDiffState({ status: 'ready', data: parsed.value });
    } catch (e) {
      if (!mountedRef.current || !isCurrentRequest(diffTargetIdRef.current, wt.task_id, diffGenRef.current, gen)) return;
      setDiffState({ status: 'error', message: messageOf(e, 'Could not load diff.') });
    }
  }, []);

  const copyDiff = useCallback(async (text: string) => {
    const gen = diffGenRef.current;
    try {
      if (!navigator.clipboard?.writeText) {
        if (mountedRef.current && diffGenRef.current === gen) setCopyStatus('failed');
        return;
      }
      await navigator.clipboard.writeText(text);
      if (mountedRef.current && diffGenRef.current === gen) setCopyStatus('copied');
    } catch {
      if (mountedRef.current && diffGenRef.current === gen) setCopyStatus('failed');
    }
  }, []);

  const openCreate = () => {
    createGenRef.current += 1;
    createOpenRef.current = true;
    setTaskInput('');
    setBaseRefInput('');
    setCreateError(null);
    setCreating(false);
    setCreateOpen(true);
  };

  const closeCreate = useCallback(() => {
    createGenRef.current += 1;
    createOpenRef.current = false;
    setCreating(false);
    setCreateOpen(false);
  }, []);

  const handleCreate = async (event: FormEvent) => {
    event.preventDefault();
    if (creatingRef.current.has(createPendingName(taskInput))) return;
    setCreateError(null);

    const taskCheck = validateWorktreeTaskId(taskInput);
    if (!taskCheck.ok) {
      setCreateError(taskCheck.error);
      return;
    }
    const baseCheck = validateBaseRef(baseRefInput);
    if (!baseCheck.ok) {
      setCreateError(baseCheck.error);
      return;
    }

    const gen = ++createGenRef.current;
    const targetName = taskCheck.value;
    creatingRef.current.add(targetName);
    setCreatingNames((prev) => ({ ...prev, [targetName]: true }));
    setCreating(true);
    let succeeded = false;
    try {
      const payload: { task_id: string; base_ref?: string } = { task_id: targetName };
      if (baseCheck.value) payload.base_ref = baseCheck.value;
      await getJson<unknown>('/api/worktrees', 'Could not create worktree.', postJson(payload, 'POST'));
      succeeded = true;
    } catch (e) {
      if (!mountedRef.current) return;
      const msg = messageOf(e, 'Could not create worktree.');
      if (createGenRef.current === gen && createOpenRef.current) {
        setCreateError(msg);
      } else {
        setFailures((prev) =>
          withFailure(prev, `create:${targetName}`, `Could not create ${targetName}: ${msg}`),
        );
      }
    } finally {
      creatingRef.current.delete(targetName);
      if (mountedRef.current) {
        setCreatingNames((prev) => {
          const next = { ...prev };
          delete next[targetName];
          return next;
        });
        if (createGenRef.current === gen) setCreating(false);
      }
    }

    if (succeeded && mountedRef.current) {
      if (createGenRef.current === gen && createOpenRef.current) {
        createOpenRef.current = false;
        setCreateOpen(false);
      }
      setFailures((prev) => withoutFailure(prev, `create:${targetName}`));
      setWorktreeBanner(`Created worktree ${targetName}.`);
      await loadWorktrees();
    }
  };

  const openDelete = (wt: WorktreeInfo) => {
    deleteTargetIdRef.current = wt.task_id;
    setDeleteTarget(wt);
    setForceDelete(false);
    setDeleteError(null);
  };

  const closeDelete = useCallback(() => {
    deleteTargetIdRef.current = null;
    setDeleteTarget(null);
  }, []);

  const handleDelete = async () => {
    if (!deleteTarget) return;
    const target = deleteTarget;
    const targetId = target.task_id;
    if (deletingIdsRef.current.has(targetId)) return;
    const useForce = forceDelete;
    setDeleteError(null);
    deletingIdsRef.current.add(targetId);
    setDeletingIds((prev) => ({ ...prev, [targetId]: true }));
    let succeeded = false;
    let deleteNotice: string | undefined;
    try {
      const encoded = encodeURIComponent(targetId);
      const query = useForce ? '?force=true' : '';
      const res = await getJson<{ notice?: unknown }>(
        `/api/worktrees/${encoded}${query}`,
        'Could not delete worktree.',
        { method: 'DELETE' },
      );
      if (res && typeof res === 'object' && typeof res.notice === 'string') {
        deleteNotice = res.notice;
      }
      succeeded = true;
    } catch (e) {
      if (!mountedRef.current) return;
      const msg = messageOf(e, 'Could not delete worktree.');
      if (deleteTargetIdRef.current === targetId) {
        setDeleteError(msg);
        if (!shouldShowForceDelete(target, msg)) {
          setForceDelete(false);
        }
      } else {
        setFailures((prev) => withFailure(prev, `delete:${targetId}`, `Could not delete ${targetId}: ${msg}`));
      }
    } finally {
      deletingIdsRef.current.delete(targetId);
      if (mountedRef.current) {
        setDeletingIds((prev) => {
          if (!prev[targetId]) return prev;
          const next = { ...prev };
          delete next[targetId];
          return next;
        });
      }
    }

    if (succeeded && mountedRef.current) {
      if (deleteTargetIdRef.current === targetId) {
        deleteTargetIdRef.current = null;
        setDeleteTarget(null);
      }
      setFailures((prev) => withoutFailure(prev, `delete:${targetId}`));
      setWorktreeBanner(formatDeleteResultMessage(targetId, useForce, deleteNotice));
      await loadWorktrees();
    }
  };

  const refreshActive = () => {
    if (segment === 'worktrees') void loadWorktrees();
    else if (segment === 'changes') void loadChanges();
    else void loadReviews();
  };

  const mainPath = worktrees.data ? findMainWorktreePath(worktrees.data) : null;
  const allDiffLines = diffState.status === 'ready' ? classifyDiffLines(diffState.data.diff) : [];
  const visibleDiffLines = allDiffLines.slice(0, diffLimit);
  const remainingDiffLines = Math.max(0, allDiffLines.length - visibleDiffLines.length);
  const emptyDiffKind = diffState.status === 'ready' ? diffEmptyState(diffState.data) : 'empty';
  const untrackedFiles = diffState.status === 'ready' ? extractUntrackedFiles(diffState.data.changed_files) : [];
  const isDeletingCurrent = deleteTarget ? Boolean(deletingIds[deleteTarget.task_id]) : false;
  const createPending = Boolean(creatingNames[createPendingName(taskInput)]);

  return (
    <div className="m-code">
      <div className="m-switch m-code-switch" role="group" aria-label="Code sections">
        {SEGMENTS.map((s) => (
          <button
            key={s.id}
            type="button"
            aria-pressed={segment === s.id}
            onClick={() => setSegment(s.id)}
          >
            {s.label}
          </button>
        ))}
      </div>

      <div className="m-code-toolbar">
        <div className="m-code-actions-row">
          {segment === 'worktrees' && (
            <button type="button" className="m-code-btn m-code-btn-primary" onClick={openCreate}>
              New worktree
            </button>
          )}
        </div>
        <button type="button" className="m-code-btn" onClick={refreshActive}>
          Refresh
        </button>
      </div>

      {(worktreeBanner || Object.keys(failures).length > 0) && (
        <div ref={bannerRef} className="m-code-banner">
          {Object.entries(failures).map(([key, text]) => (
            <p key={key} className="m-problem" role="alert">
              {revealHiddenChars(text)}{' '}
              <button
                type="button"
                className="m-text-button"
                onClick={() => setFailures((prev) => withoutFailure(prev, key))}
              >
                Dismiss
              </button>
            </p>
          ))}
          {worktreeBanner && (
            <p className="m-code-notice" role="status">
              {worktreeBanner}
            </p>
          )}
        </div>
      )}

      {segment === 'worktrees' && (
        <>
          {worktrees.loading && !worktrees.data && <p className="m-note">Loading worktrees…</p>}
          {worktrees.error && (
            <p className={worktrees.data ? 'm-code-stale' : 'm-problem'} role="alert">
              {worktrees.data
                ? `Could not refresh — showing the last list loaded. ${worktrees.error}`
                : worktrees.error}
            </p>
          )}
          {!worktrees.loading && !worktrees.error && worktrees.data && worktrees.data.length === 0 && (
            <p className="m-code-empty">No worktrees found for this workspace.</p>
          )}
          {worktrees.data && worktrees.data.length > 0 && (
            <ul className="m-code-list">
              {worktrees.data.map((wt) => {
                const managed = isManagedWorktree(wt, mainPath);
                const agentCopy = isAgentWorktree(wt);
                const badge = worktreeStatusBadge(wt);
                return (
                  <li key={`${wt.task_id}:${wt.path}`} className="m-code-card">
                    <div className="m-code-card-head">
                      <p className="m-code-title">{revealHiddenChars(wt.task_id)}</p>
                      <div className="m-code-badges">
                        {wt.is_main && <span className="m-code-badge m-code-badge-accent">Main</span>}
                        {agentCopy && <span className="m-code-badge">Agent copy</span>}
                        <span
                          className={
                            badge.warn ? 'm-code-badge m-code-badge-warn' : 'm-code-badge'
                          }
                        >
                          {badge.text}
                        </span>
                      </div>
                    </div>
                    <div className="m-code-meta">
                      <span className="m-code-mono">{revealHiddenChars(wt.branch)}</span>
                      <span className="m-code-mono">Latest commit {shortSha(wt.head)}</span>
                    </div>
                    {wt.notice && <p className="m-code-notice">{revealHiddenChars(wt.notice)}</p>}
                    {managed && (
                      <div className="m-code-card-actions">
                        <button
                          type="button"
                          className="m-code-btn"
                          aria-label={`View diff for ${wt.task_id}`}
                          onClick={() => void openDiff(wt)}
                        >
                          View diff
                        </button>
                        {!agentCopy && (
                          <button
                            type="button"
                            className="m-code-btn m-code-btn-danger"
                            aria-label={`Delete worktree ${wt.task_id}`}
                            onClick={() => openDelete(wt)}
                          >
                            Delete
                          </button>
                        )}
                      </div>
                    )}
                  </li>
                );
              })}
            </ul>
          )}
        </>
      )}

      {segment === 'changes' && (
        <>
          {changes.loading && !changes.data && <p className="m-note">Loading changes…</p>}
          {changes.error && (
            <p className={changes.data ? 'm-code-stale' : 'm-problem'} role="alert">
              {changes.data
                ? `Could not refresh — showing the last list loaded. ${changes.error}`
                : changes.error}
            </p>
          )}
          {!changes.loading && !changes.error && changes.data && changes.data.length === 0 && (
            <p className="m-code-empty">No OpenSpec changes recorded yet.</p>
          )}
          {changes.data && changes.data.length > 0 && (
            <ul className="m-code-list">
              {changes.data.map((ch) => (
                <li key={ch.change_id} className="m-code-card">
                  <div className="m-code-card-head">
                    <p className="m-code-title">{revealHiddenChars(ch.title)}</p>
                    <div className="m-code-badges">
                      <span className="m-code-badge m-code-badge-accent">{formatPlainLabel(ch.state)}</span>
                      <span className="m-code-badge">Approval: {formatPlainLabel(ch.approval_status)}</span>
                    </div>
                  </div>
                  <div className="m-code-meta">
                    <span className="m-code-mono">{revealHiddenChars(ch.change_id)}</span>
                    <span>{formatTimestamp(ch.updated_at)}</span>
                  </div>
                </li>
              ))}
            </ul>
          )}
        </>
      )}

      {segment === 'reviews' && (
        <>
          <section className="m-code-section" aria-label="PR feedback">
            <h2 className="m-code-section-head">PR feedback</h2>
            {prItems.loading && !prItems.data && <p className="m-note">Loading PR feedback…</p>}
            {prItems.error && (
              <p className={prItems.data ? 'm-code-stale' : 'm-problem'} role="alert">
                {prItems.data
                  ? `Could not refresh — showing the last list loaded. ${prItems.error}`
                  : prItems.error}
              </p>
            )}
            {!prItems.loading && !prItems.error && prItems.data && prItems.data.length === 0 && (
              <p className="m-code-empty">No PR feedback items.</p>
            )}
            {prItems.data && prItems.data.length > 0 && (
              <ul className="m-code-list">
                {prItems.data.map((item) => (
                  <li key={item.id} className="m-code-card">
                    <div className="m-code-card-head">
                      <p className="m-code-title">
                        {revealHiddenChars(item.repo)}#{item.pr_number}
                      </p>
                      <div className="m-code-badges">
                        <span className="m-code-badge">{formatPlainLabel(item.item_class)}</span>
                        <span className="m-code-badge m-code-badge-accent">{formatPlainLabel(item.status)}</span>
                        {item.outdated && <span className="m-code-badge m-code-badge-warn">Outdated</span>}
                      </div>
                    </div>
                    <div className="m-code-meta">
                      {item.author_login && <span>{revealHiddenChars(item.author_login)}</span>}
                      <span className="m-code-mono">{shortSha(item.head_sha)}</span>
                      <span>{formatTimestamp(item.created_at)}</span>
                    </div>
                    <p className="m-code-notice">{item.untrusted_notice}</p>
                    {item.body_redacted && <p className="m-code-excerpt">{revealHiddenChars(item.body_redacted)}</p>}
                  </li>
                ))}
              </ul>
            )}
          </section>

          <section className="m-code-section" aria-label="Checkpoints">
            <h2 className="m-code-section-head">Checkpoints</h2>
            {checkpoints.loading && !checkpoints.data && <p className="m-note">Loading checkpoints…</p>}
            {checkpoints.error && (
              <p className={checkpoints.data ? 'm-code-stale' : 'm-problem'} role="alert">
                {checkpoints.data
                  ? `Could not refresh — showing the last list loaded. ${checkpoints.error}`
                  : checkpoints.error}
              </p>
            )}
            {!checkpoints.loading && !checkpoints.error && checkpoints.data && checkpoints.data.length === 0 && (
              <p className="m-code-empty">No checkpoints saved yet.</p>
            )}
            {checkpoints.data && checkpoints.data.length > 0 && (
              <ul className="m-code-list">
                {checkpoints.data.map((cp) => (
                  <li key={cp.id} className="m-code-card">
                    <div className="m-code-card-head">
                      <p className="m-code-title">{revealHiddenChars(cp.label)}</p>
                      <span className="m-code-badge">{formatCount(cp.event_count, 'event')}</span>
                    </div>
                    <div className="m-code-meta">
                      <span className="m-code-mono">Latest commit {shortSha(cp.git_head)}</span>
                      <span>{formatTimestamp(cp.created_at)}</span>
                    </div>
                  </li>
                ))}
              </ul>
            )}
          </section>
        </>
      )}

      {diffTarget && (
        <Sheet title={`Diff: ${revealHiddenChars(diffTarget.task_id)}`} onClose={closeDiff}>
          <div className="m-scroll">
            {diffState.status === 'loading' && <p className="m-note">Loading diff…</p>}
            {diffState.status === 'error' && (
              <p className="m-problem" role="alert">
                {diffState.message}
              </p>
            )}
            {diffState.status === 'ready' && (
              <>
                <div className="m-code-toolbar">
                  <span className="m-code-meta">
                    {formatCount(diffState.data.changed_files.length, 'file')} changed
                  </span>
                  {diffState.data.diff && (
                    <button
                      type="button"
                      className="m-code-btn"
                      onClick={() => void copyDiff(diffState.data.diff)}
                    >
                      {copyStatus === 'copied'
                        ? 'Copied'
                        : copyStatus === 'failed'
                          ? 'Copy failed'
                          : 'Copy diff'}
                    </button>
                  )}
                </div>
                {copyStatus === 'failed' && (
                  <p className="m-problem" role="alert">
                    Could not copy diff to clipboard.
                  </p>
                )}
                {diffState.data.notice && (
                  <p className="m-code-notice">{revealHiddenChars(diffState.data.notice)}</p>
                )}
                {diffState.data.stat.trim() && (
                  <pre className="m-code-diff-stat">{revealHiddenChars(diffState.data.stat)}</pre>
                )}
                {untrackedFiles.length > 0 && (
                  <div className="m-code-card">
                    <p className="m-code-notice">New file, contents not shown</p>
                    <ul className="m-code-files">
                      {untrackedFiles.map((file) => (
                        <li key={file}>{revealHiddenChars(file)}</li>
                      ))}
                    </ul>
                  </div>
                )}
                {emptyDiffKind === 'empty' && (
                  <p className="m-code-empty">No uncommitted changes in this worktree.</p>
                )}
                {emptyDiffKind === 'untracked-only' && untrackedFiles.length === 0 && (
                  <div className="m-code-card">
                    <p className="m-code-notice">
                      Changed files exist, but the contents of new files are not shown in this diff.
                    </p>
                    <ul className="m-code-files">
                      {diffState.data.changed_files.map((file) => (
                        <li key={file}>{revealHiddenChars(file)}</li>
                      ))}
                    </ul>
                  </div>
                )}
                {emptyDiffKind === 'has-diff' && (
                  <>
                    <div className="m-code-diff-wrap">
                      <pre className="m-code-diff-pre">
                        {visibleDiffLines.map((line) => (
                          <span
                            key={line.number}
                            className={`m-code-diff-line m-code-diff-${line.kind}`}
                          >
                            {revealHiddenChars(line.text) || ' '}
                          </span>
                        ))}
                      </pre>
                    </div>
                    {remainingDiffLines > 0 && (
                      <button
                        type="button"
                        className="m-code-btn m-code-more"
                        onClick={() => setDiffLimit((prev) => prev + DIFF_PAGE_SIZE)}
                      >
                        Show more ({formatCount(remainingDiffLines, 'line')} remaining)
                      </button>
                    )}
                  </>
                )}
              </>
            )}
          </div>
        </Sheet>
      )}

      {createOpen && (
        <Sheet title="New worktree" onClose={closeCreate}>
          <div className="m-scroll">
            <form className="m-code-form" onSubmit={(e) => void handleCreate(e)}>
              <div className="m-code-field">
                <label htmlFor="m-code-task-id">Branch or task name</label>
                <input
                  id="m-code-task-id"
                  type="text"
                  value={taskInput}
                  disabled={creating}
                  onChange={(e) => setTaskInput(e.target.value)}
                  placeholder="fix-login-bug"
                  autoComplete="off"
                  autoCapitalize="none"
                  spellCheck={false}
                />
                <p className="m-code-hint">
                  Lowercase letters, numbers, dashes, or underscores (up to 64 characters).
                </p>
              </div>
              <div className="m-code-field">
                <label htmlFor="m-code-base-ref">Base branch (optional)</label>
                <input
                  id="m-code-base-ref"
                  type="text"
                  value={baseRefInput}
                  disabled={creating}
                  onChange={(e) => setBaseRefInput(e.target.value)}
                  placeholder="main"
                  autoComplete="off"
                  autoCapitalize="none"
                  spellCheck={false}
                />
              </div>
              {createError && (
                <p className="m-problem" role="alert">
                  {createError}
                </p>
              )}
              <div className="m-code-card-actions">
                <button
                  type="submit"
                  className="m-code-btn m-code-btn-primary"
                  disabled={creating || createPending}
                >
                  {creating || createPending ? 'Creating…' : 'Create'}
                </button>
                <button
                  type="button"
                  className="m-code-btn"
                  onClick={closeCreate}
                >
                  {creating ? 'Close' : 'Cancel'}
                </button>
              </div>
            </form>
          </div>
        </Sheet>
      )}

      {deleteTarget && (
        <Sheet title="Delete worktree" onClose={closeDelete}>
          <div className="m-scroll">
            <p style={{ overflowWrap: 'anywhere' }}>
              Remove isolated worktree <strong>{revealHiddenChars(deleteTarget.task_id)}</strong> on branch{' '}
              <span className="m-code-mono">{revealHiddenChars(deleteTarget.branch)}</span>?
            </p>
            <p className="m-code-notice">
              Uncommitted changes are deleted for good. With force delete, the branch is also removed,
              including commits that were never merged.
            </p>
            {shouldShowForceDelete(deleteTarget, deleteError) && (
              <label>
                <input
                  type="checkbox"
                  checked={forceDelete}
                  disabled={isDeletingCurrent}
                  onChange={(e) => setForceDelete(e.target.checked)}
                />
                <span>
                  Force delete (also removes unmerged branch commits)
                </span>
              </label>
            )}
            {deleteError && (
              <p className="m-problem" role="alert">
                {deleteError}
              </p>
            )}
            <div className="m-code-card-actions">
              <button
                type="button"
                className="m-code-btn m-code-btn-danger"
                disabled={isDeletingCurrent}
                onClick={() => void handleDelete()}
              >
                {isDeletingCurrent ? 'Deleting…' : 'Delete worktree'}
              </button>
              <button
                type="button"
                className="m-code-btn"
                onClick={closeDelete}
              >
                {isDeletingCurrent ? 'Close' : 'Cancel'}
              </button>
            </div>
          </div>
        </Sheet>
      )}
    </div>
  );
}
