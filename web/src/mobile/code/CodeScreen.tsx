import { useCallback, useEffect, useState } from 'react';
import type { FormEvent } from 'react';
import { getJson, messageOf, postJson } from '../shell/reach';
import { Sheet } from '../shell/Sheet';
import {
  classifyDiffLines,
  formatCount,
  formatTimestamp,
  parseCheckpoints,
  parseOpenSpecChanges,
  parsePrFeedbackItems,
  parseWorktreeDiff,
  parseWorktrees,
  shortSha,
  validateBaseRef,
  validateWorktreeTaskId,
  type CheckpointItem,
  type CodeSegment,
  type OpenSpecChangeEntry,
  type PrFeedbackItem,
  type WorktreeDiff,
  type WorktreeInfo,
} from './logic';
import './code.css';

interface ScreenProps {
  itemId: string | null;
}

type LoadState<T> =
  | { status: 'loading' }
  | { status: 'error'; message: string }
  | { status: 'ready'; data: T };

const SEGMENTS: { id: CodeSegment; label: string }[] = [
  { id: 'worktrees', label: 'Worktrees' },
  { id: 'changes', label: 'Changes' },
  { id: 'reviews', label: 'Reviews' },
];

export default function CodeScreen({ itemId: _itemId }: ScreenProps) {
  const [segment, setSegment] = useState<CodeSegment>('worktrees');

  const [worktrees, setWorktrees] = useState<LoadState<WorktreeInfo[]>>({ status: 'loading' });
  const [changes, setChanges] = useState<LoadState<OpenSpecChangeEntry[]>>({ status: 'loading' });
  const [prItems, setPrItems] = useState<LoadState<PrFeedbackItem[]>>({ status: 'loading' });
  const [checkpoints, setCheckpoints] = useState<LoadState<CheckpointItem[]>>({ status: 'loading' });

  const [diffTarget, setDiffTarget] = useState<WorktreeInfo | null>(null);
  const [diffState, setDiffState] = useState<LoadState<WorktreeDiff>>({ status: 'loading' });
  const [copyStatus, setCopyStatus] = useState<'idle' | 'copied' | 'failed'>('idle');

  const [createOpen, setCreateOpen] = useState(false);
  const [taskInput, setTaskInput] = useState('');
  const [baseRefInput, setBaseRefInput] = useState('');
  const [createError, setCreateError] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);

  const [deleteTarget, setDeleteTarget] = useState<WorktreeInfo | null>(null);
  const [forceDelete, setForceDelete] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [deleting, setDeleting] = useState(false);

  const loadWorktrees = useCallback(async () => {
    setWorktrees({ status: 'loading' });
    try {
      const raw = await getJson<unknown>('/api/worktrees', 'Could not load worktrees.');
      const parsed = parseWorktrees(raw);
      setWorktrees(parsed.ok ? { status: 'ready', data: parsed.value } : { status: 'error', message: parsed.error });
    } catch (e) {
      setWorktrees({ status: 'error', message: messageOf(e, 'Could not load worktrees.') });
    }
  }, []);

  const loadChanges = useCallback(async () => {
    setChanges({ status: 'loading' });
    try {
      const raw = await getJson<unknown>('/api/openspec/changes', 'Could not load changes.');
      const parsed = parseOpenSpecChanges(raw);
      setChanges(parsed.ok ? { status: 'ready', data: parsed.value } : { status: 'error', message: parsed.error });
    } catch (e) {
      setChanges({ status: 'error', message: messageOf(e, 'Could not load changes.') });
    }
  }, []);

  const loadReviews = useCallback(async () => {
    setPrItems({ status: 'loading' });
    setCheckpoints({ status: 'loading' });
    const prTask = getJson<unknown>('/api/pr-feedback/items', 'Could not load PR feedback.')
      .then((raw) => {
        const parsed = parsePrFeedbackItems(raw);
        setPrItems(parsed.ok ? { status: 'ready', data: parsed.value } : { status: 'error', message: parsed.error });
      })
      .catch((e) => setPrItems({ status: 'error', message: messageOf(e, 'Could not load PR feedback.') }));
    const cpTask = getJson<unknown>('/api/checkpoints', 'Could not load checkpoints.')
      .then((raw) => {
        const parsed = parseCheckpoints(raw);
        setCheckpoints(parsed.ok ? { status: 'ready', data: parsed.value } : { status: 'error', message: parsed.error });
      })
      .catch((e) => setCheckpoints({ status: 'error', message: messageOf(e, 'Could not load checkpoints.') }));
    await Promise.all([prTask, cpTask]);
  }, []);

  useEffect(() => {
    let active = true;
    if (segment === 'worktrees') {
      getJson<unknown>('/api/worktrees', 'Could not load worktrees.')
        .then((raw) => {
          if (!active) return;
          const parsed = parseWorktrees(raw);
          setWorktrees(parsed.ok ? { status: 'ready', data: parsed.value } : { status: 'error', message: parsed.error });
        })
        .catch((e) => {
          if (!active) return;
          setWorktrees({ status: 'error', message: messageOf(e, 'Could not load worktrees.') });
        });
    } else if (segment === 'changes') {
      getJson<unknown>('/api/openspec/changes', 'Could not load changes.')
        .then((raw) => {
          if (!active) return;
          const parsed = parseOpenSpecChanges(raw);
          setChanges(parsed.ok ? { status: 'ready', data: parsed.value } : { status: 'error', message: parsed.error });
        })
        .catch((e) => {
          if (!active) return;
          setChanges({ status: 'error', message: messageOf(e, 'Could not load changes.') });
        });
    } else {
      getJson<unknown>('/api/pr-feedback/items', 'Could not load PR feedback.')
        .then((raw) => {
          if (!active) return;
          const parsed = parsePrFeedbackItems(raw);
          setPrItems(parsed.ok ? { status: 'ready', data: parsed.value } : { status: 'error', message: parsed.error });
        })
        .catch((e) => {
          if (!active) return;
          setPrItems({ status: 'error', message: messageOf(e, 'Could not load PR feedback.') });
        });

      getJson<unknown>('/api/checkpoints', 'Could not load checkpoints.')
        .then((raw) => {
          if (!active) return;
          const parsed = parseCheckpoints(raw);
          setCheckpoints(parsed.ok ? { status: 'ready', data: parsed.value } : { status: 'error', message: parsed.error });
        })
        .catch((e) => {
          if (!active) return;
          setCheckpoints({ status: 'error', message: messageOf(e, 'Could not load checkpoints.') });
        });
    }
    return () => {
      active = false;
    };
  }, [segment]);

  const openDiff = useCallback(async (wt: WorktreeInfo) => {
    setDiffTarget(wt);
    setCopyStatus('idle');
    setDiffState({ status: 'loading' });
    try {
      const encoded = encodeURIComponent(wt.task_id);
      const raw = await getJson<unknown>(`/api/worktrees/${encoded}/diff`, 'Could not load diff.');
      const parsed = parseWorktreeDiff(raw);
      if (!parsed.ok) {
        setDiffState({ status: 'error', message: parsed.error });
        return;
      }
      setDiffState({ status: 'ready', data: parsed.value });
    } catch (e) {
      setDiffState({ status: 'error', message: messageOf(e, 'Could not load diff.') });
    }
  }, []);

  const copyDiff = useCallback(async (text: string) => {
    try {
      if (!navigator.clipboard?.writeText) {
        setCopyStatus('failed');
        return;
      }
      await navigator.clipboard.writeText(text);
      setCopyStatus('copied');
    } catch {
      setCopyStatus('failed');
    }
  }, []);

  const openCreate = () => {
    setTaskInput('');
    setBaseRefInput('');
    setCreateError(null);
    setCreateOpen(true);
  };

  const handleCreate = async (event: FormEvent) => {
    event.preventDefault();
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

    setCreating(true);
    try {
      const payload: { task_id: string; base_ref?: string } = { task_id: taskCheck.value };
      if (baseCheck.value) payload.base_ref = baseCheck.value;
      await getJson<unknown>('/api/worktrees', 'Could not create worktree.', postJson(payload, 'POST'));
      setCreateOpen(false);
      await loadWorktrees();
    } catch (e) {
      setCreateError(messageOf(e, 'Could not create worktree.'));
    } finally {
      setCreating(false);
    }
  };

  const openDelete = (wt: WorktreeInfo) => {
    setDeleteTarget(wt);
    setForceDelete(false);
    setDeleteError(null);
  };

  const handleDelete = async () => {
    if (!deleteTarget) return;
    setDeleteError(null);
    setDeleting(true);
    try {
      const encoded = encodeURIComponent(deleteTarget.task_id);
      const query = forceDelete ? '?force=true' : '';
      await getJson<unknown>(`/api/worktrees/${encoded}${query}`, 'Could not delete worktree.', { method: 'DELETE' });
      setDeleteTarget(null);
      await loadWorktrees();
    } catch (e) {
      setDeleteError(messageOf(e, 'Could not delete worktree.'));
    } finally {
      setDeleting(false);
    }
  };

  const refreshActive = () => {
    if (segment === 'worktrees') void loadWorktrees();
    else if (segment === 'changes') void loadChanges();
    else void loadReviews();
  };

  const diffLines = diffState.status === 'ready' ? classifyDiffLines(diffState.data.diff) : [];

  return (
    <div className="m-code">
      <div className="m-switch" role="group" aria-label="Code sections">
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

      {segment === 'worktrees' && (
        <>
          {worktrees.status === 'loading' && <p className="m-note">Loading worktrees…</p>}
          {worktrees.status === 'error' && (
            <p className="m-problem" role="alert">
              {worktrees.message}
            </p>
          )}
          {worktrees.status === 'ready' && worktrees.data.length === 0 && (
            <p className="m-code-empty">No worktrees found for this workspace.</p>
          )}
          {worktrees.status === 'ready' && worktrees.data.length > 0 && (
            <ul className="m-code-list">
              {worktrees.data.map((wt) => (
                <li key={`${wt.task_id}:${wt.path}`} className="m-code-card">
                  <div className="m-code-card-head">
                    <p className="m-code-title">{wt.task_id}</p>
                    <div className="m-code-badges">
                      {wt.is_main && <span className="m-code-badge m-code-badge-accent">Main</span>}
                      <span
                        className={
                          wt.dirty_files !== null && wt.dirty_files > 0
                            ? 'm-code-badge m-code-badge-warn'
                            : 'm-code-badge'
                        }
                      >
                        {wt.dirty_files === null
                          ? 'Changes unreadable'
                          : wt.dirty_files === 0
                            ? 'Clean'
                            : `${formatCount(wt.dirty_files, 'change')}`}
                      </span>
                    </div>
                  </div>
                  <div className="m-code-meta">
                    <span className="m-code-mono">{wt.branch}</span>
                    <span className="m-code-mono">HEAD {shortSha(wt.head)}</span>
                  </div>
                  {wt.notice && <p className="m-code-notice">{wt.notice}</p>}
                  <div className="m-code-card-actions">
                    <button type="button" className="m-code-btn" onClick={() => void openDiff(wt)}>
                      View diff
                    </button>
                    {!wt.is_main && (
                      <button type="button" className="m-code-btn m-code-btn-danger" onClick={() => openDelete(wt)}>
                        Delete
                      </button>
                    )}
                  </div>
                </li>
              ))}
            </ul>
          )}
        </>
      )}

      {segment === 'changes' && (
        <>
          {changes.status === 'loading' && <p className="m-note">Loading changes…</p>}
          {changes.status === 'error' && (
            <p className="m-problem" role="alert">
              {changes.message}
            </p>
          )}
          {changes.status === 'ready' && changes.data.length === 0 && (
            <p className="m-code-empty">No OpenSpec changes recorded yet.</p>
          )}
          {changes.status === 'ready' && changes.data.length > 0 && (
            <ul className="m-code-list">
              {changes.data.map((ch) => (
                <li key={ch.change_id} className="m-code-card">
                  <div className="m-code-card-head">
                    <p className="m-code-title">{ch.title}</p>
                    <div className="m-code-badges">
                      <span className="m-code-badge m-code-badge-accent">{ch.state}</span>
                      <span className="m-code-badge">Approval: {ch.approval_status}</span>
                    </div>
                  </div>
                  <div className="m-code-meta">
                    <span className="m-code-mono">{ch.change_id}</span>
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
            {prItems.status === 'loading' && <p className="m-note">Loading PR feedback…</p>}
            {prItems.status === 'error' && (
              <p className="m-problem" role="alert">
                {prItems.message}
              </p>
            )}
            {prItems.status === 'ready' && prItems.data.length === 0 && (
              <p className="m-code-empty">No PR feedback items.</p>
            )}
            {prItems.status === 'ready' && prItems.data.length > 0 && (
              <ul className="m-code-list">
                {prItems.data.map((item) => (
                  <li key={item.id} className="m-code-card">
                    <div className="m-code-card-head">
                      <p className="m-code-title">
                        {item.repo}#{item.pr_number}
                      </p>
                      <div className="m-code-badges">
                        <span className="m-code-badge">{item.item_class}</span>
                        <span className="m-code-badge m-code-badge-accent">{item.status}</span>
                        {item.outdated && <span className="m-code-badge m-code-badge-warn">Outdated</span>}
                      </div>
                    </div>
                    <div className="m-code-meta">
                      {item.author_login && <span>{item.author_login}</span>}
                      <span className="m-code-mono">{shortSha(item.head_sha)}</span>
                      <span>{formatTimestamp(item.created_at)}</span>
                    </div>
                    <p className="m-code-notice">{item.untrusted_notice}</p>
                    {item.body_redacted && <p className="m-code-excerpt">{item.body_redacted}</p>}
                  </li>
                ))}
              </ul>
            )}
          </section>

          <section className="m-code-section" aria-label="Checkpoints">
            <h2 className="m-code-section-head">Checkpoints</h2>
            {checkpoints.status === 'loading' && <p className="m-note">Loading checkpoints…</p>}
            {checkpoints.status === 'error' && (
              <p className="m-problem" role="alert">
                {checkpoints.message}
              </p>
            )}
            {checkpoints.status === 'ready' && checkpoints.data.length === 0 && (
              <p className="m-code-empty">No checkpoints saved yet.</p>
            )}
            {checkpoints.status === 'ready' && checkpoints.data.length > 0 && (
              <ul className="m-code-list">
                {checkpoints.data.map((cp) => (
                  <li key={cp.id} className="m-code-card">
                    <div className="m-code-card-head">
                      <p className="m-code-title">{cp.label}</p>
                      <span className="m-code-badge">{formatCount(cp.event_count, 'event')}</span>
                    </div>
                    <div className="m-code-meta">
                      <span className="m-code-mono">HEAD {shortSha(cp.git_head)}</span>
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
        <Sheet title={`Diff: ${diffTarget.task_id}`} onClose={() => setDiffTarget(null)}>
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
                {diffState.data.notice && <p className="m-code-notice">{diffState.data.notice}</p>}
                {diffState.data.stat.trim() && <pre className="m-code-diff-stat">{diffState.data.stat}</pre>}
                {diffLines.length === 0 ? (
                  <p className="m-code-empty">No uncommitted changes in this worktree.</p>
                ) : (
                  <div className="m-code-diff-wrap">
                    <pre className="m-code-diff-pre">
                      {diffLines.map((line) => (
                        <span
                          key={line.number}
                          className={`m-code-diff-line m-code-diff-${line.kind}`}
                        >
                          {line.text || ' '}
                        </span>
                      ))}
                    </pre>
                  </div>
                )}
              </>
            )}
          </div>
        </Sheet>
      )}

      {createOpen && (
        <Sheet title="New worktree" onClose={() => setCreateOpen(false)}>
          <div className="m-scroll">
            <form className="m-code-form" onSubmit={(e) => void handleCreate(e)}>
              <div className="m-code-field">
                <label htmlFor="m-code-task-id">Branch or task name</label>
                <input
                  id="m-code-task-id"
                  type="text"
                  value={taskInput}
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
                <label htmlFor="m-code-base-ref">Base ref (optional)</label>
                <input
                  id="m-code-base-ref"
                  type="text"
                  value={baseRefInput}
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
                <button type="submit" className="m-code-btn m-code-btn-primary" disabled={creating}>
                  {creating ? 'Creating…' : 'Create'}
                </button>
                <button
                  type="button"
                  className="m-code-btn"
                  disabled={creating}
                  onClick={() => setCreateOpen(false)}
                >
                  Cancel
                </button>
              </div>
            </form>
          </div>
        </Sheet>
      )}

      {deleteTarget && (
        <Sheet title="Delete worktree" onClose={() => setDeleteTarget(null)}>
          <div className="m-scroll">
            <p>
              Remove isolated worktree <strong>{deleteTarget.task_id}</strong> on branch{' '}
              <span className="m-code-mono">{deleteTarget.branch}</span>?
            </p>
            {deleteTarget.dirty_files !== null && deleteTarget.dirty_files > 0 && (
              <label>
                <input
                  type="checkbox"
                  checked={forceDelete}
                  onChange={(e) => setForceDelete(e.target.checked)}
                />
                <span>
                  Force remove ({formatCount(deleteTarget.dirty_files, 'uncommitted change')})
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
                disabled={deleting}
                onClick={() => void handleDelete()}
              >
                {deleting ? 'Deleting…' : 'Delete worktree'}
              </button>
              <button
                type="button"
                className="m-code-btn"
                disabled={deleting}
                onClick={() => setDeleteTarget(null)}
              >
                Cancel
              </button>
            </div>
          </div>
        </Sheet>
      )}
    </div>
  );
}
