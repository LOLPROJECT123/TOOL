import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import type { FormEvent } from 'react';
import { MarkdownRenderer } from '../../components/MarkdownRenderer';
import type { SessionRecord } from '../../types';
import { Icon } from '../shell/icons';
import { ICONS } from '../shell/iconPaths';
import { changeBoard, chatCheck, getJson, onPaired, onSignOut, postJson, shortName, statusText, stillRunning } from '../shell/reach';
import { Sheet } from '../shell/Sheet';
import {
  TEMPLATES,
  SIGNED_OUT_COPY,
  UNSAVED_WARNING_COPY,
  USER_LOCAL_ATTRIBUTION,
  addArtifactToSession,
  applyTemplateToComposer,
  buildExportMarkdown,
  clearArtifactDraft,
  clearComposerDraft,
  computeLineDiff,
  createArtifact,
  currentContent,
  ensureBeforeUnloadListener,
  formatAttribution,
  getArtifactDraft,
  getComposerDraft,
  getSessionArtifacts,
  isArtifactDraftDirty,
  isComposerDraftDirty,
  isSignedOut,
  kindLabel,
  markArtifactExported,
  restoreVersion,
  safeFileSlug,
  saveNewVersion,
  setArtifactDraft,
  setComposerDraft,
  slideCount,
  updateArtifactInSession,
} from './artifacts';
import type { Artifact, ArtifactKind, ComposerDraft } from './artifacts';
import './artifacts.css';

type Tab = 'explore' | 'yours';
type EditorMode = 'preview' | 'edit' | 'history';
type CopyState = 'idle' | 'copied' | 'failed';

const EMPTY_COMPOSER: ComposerDraft = {
  templateId: 'doc-brief',
  kind: 'doc',
  title: '',
  titleEdited: false,
  outline: '',
  alsoStartChat: false,
};

ensureBeforeUnloadListener();

// Chats being made for artifacts, and their failures. It lives as long as the
// page, not the screen.
const chats = changeBoard();

export default function ArtifactsScreen() {
  const [tab, setTab] = useState<Tab>('explore');
  const [artifacts, setArtifacts] = useState<Artifact[]>(() => getSessionArtifacts());
  const changes = useSyncExternalStore(chats.subscribe, chats.get);
  // The artifact whose chat the open form is waiting for.
  const chatForRef = useRef('');
  useEffect(() => () => chats.leaveScreen(), []);

  const [composerOpen, setComposerOpen] = useState(false);
  const [composer, setComposer] = useState<ComposerDraft>(() => getComposerDraft() ?? EMPTY_COMPOSER);
  const [composerProblem, setComposerProblem] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);

  const mountedRef = useRef(true);
  const createGenRef = useRef(0);
  const copyTimerRef = useRef<number | null>(null);

  const clearCopyTimer = () => {
    if (copyTimerRef.current !== null) {
      window.clearTimeout(copyTimerRef.current);
      copyTimerRef.current = null;
    }
  };

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      clearCopyTimer();
    };
  }, []);

  const [activeId, setActiveId] = useState<string | null>(null);
  const [editorMode, setEditorMode] = useState<EditorMode>('preview');
  const [editText, setEditText] = useState('');
  const [editNote, setEditNote] = useState('');
  const [diffVersion, setDiffVersion] = useState<number | null>(null);
  const [confirmRestoreVersion, setConfirmRestoreVersion] = useState<number | null>(null);
  const [copyState, setCopyState] = useState<CopyState>('idle');

  const [signedOutNow, setSignedOutNow] = useState(isSignedOut);
  useEffect(() => onSignOut(() => setSignedOutNow(true)), []);
  // A new pairing empties the documents and drafts; the screen follows.
  useEffect(
    () =>
      onPaired(() => {
        setSignedOutNow(false);
        setArtifacts(getSessionArtifacts());
        setComposer(EMPTY_COMPOSER);
        setComposerOpen(false);
        setActiveId(null);
        setEditText('');
        setEditNote('');
      }),
    [],
  );

  const activeArtifact = useMemo(
    () => artifacts.find((a) => a.id === activeId) ?? null,
    [artifacts, activeId],
  );

  const activeDraftDirty = useMemo(() => {
    if (!activeArtifact) return false;
    return isArtifactDraftDirty(activeArtifact, { text: editText, note: editNote });
  }, [activeArtifact, editText, editNote]);

  const composerDirty = isComposerDraftDirty(composer);

  const updateComposer = (patch: Partial<ComposerDraft>) => {
    setComposer((prev) => {
      const next = { ...prev, ...patch };
      setComposerDraft(next);
      return next;
    });
  };

  const openComposer = (templateId?: string) => {
    createGenRef.current += 1;
    const saved = getComposerDraft();
    let next = saved ?? { ...EMPTY_COMPOSER };
    if (templateId) {
      next = applyTemplateToComposer(next, templateId);
      setComposerDraft(next);
    }
    setComposer(next);
    setCreating(false);
    setComposerProblem(null);
    setComposerOpen(true);
  };

  const closeComposer = () => {
    // Draft stays stored in memory and restores on reopen.
    createGenRef.current += 1;
    chats.leave(chatForRef.current);
    setCreating(false);
    setComposerProblem(null);
    setComposerOpen(false);
  };

  const discardComposer = () => {
    clearComposerDraft();
    setComposer({ ...EMPTY_COMPOSER });
    setComposerProblem(null);
  };

  const openEditor = (artifact: Artifact) => {
    clearCopyTimer();
    const savedDraft = getArtifactDraft(artifact.id);
    setActiveId(artifact.id);
    setEditorMode(savedDraft && isArtifactDraftDirty(artifact, savedDraft) ? 'edit' : 'preview');
    setEditText(savedDraft ? savedDraft.text : currentContent(artifact));
    setEditNote(savedDraft ? savedDraft.note : '');
    setDiffVersion(null);
    setConfirmRestoreVersion(null);
    setCopyState('idle');
  };

  const handleEditTextChange = (value: string) => {
    setEditText(value);
    if (activeArtifact) {
      setArtifactDraft(activeArtifact.id, { text: value, note: editNote });
    }
  };

  const handleEditNoteChange = (value: string) => {
    setEditNote(value);
    if (activeArtifact) {
      setArtifactDraft(activeArtifact.id, { text: editText, note: value });
    }
  };

  const handleDiscardDraft = () => {
    if (!activeArtifact) return;
    clearArtifactDraft(activeArtifact.id);
    setEditText(currentContent(activeArtifact));
    setEditNote('');
  };

  const handleCreate = async (e: FormEvent) => {
    e.preventDefault();
    if (creating) return;
    const gen = ++createGenRef.current;
    setCreating(true);
    setComposerProblem(null);

    const created = createArtifact({
      templateId: composer.templateId === 'blank' ? null : composer.templateId,
      kind: composer.kind,
      title: composer.title,
      outline: composer.outline,
      attribution: USER_LOCAL_ATTRIBUTION,
    });

    // Save the artifact FIRST using the latest session list so concurrent edits are never overwritten.
    const nextList = addArtifactToSession(created);
    if (mountedRef.current) {
      setArtifacts(nextList);
      clearComposerDraft();
      setComposer({ ...EMPTY_COMPOSER });
      setTab('yours');
    }

    if (composer.alsoStartChat) {
      const name = shortName(created.title);
      const failed = `"${name}": Artifact created, but the chat was not created`;
      chatForRef.current = created.id;
      const words = {
        running: stillRunning('creating the chat for', name),
        failed,
        action: 'chat',
        // The artifact is here; only its chat is looked for on the gateway.
        check: {
          ...chatCheck(name, created.title),
          found: (count: number) =>
            count === 1
              ? `“${name}”: Artifact created, and its chat is in your recent chats now.`
              : `“${name}”: Artifact created, and ${count} new chats with its name are in your recent chats now.`,
          present: `“${name}”: Artifact created. A chat with its name is already in your recent chats.`,
          missing: `“${name}”: Artifact created. Its chat is not in your recent chats.`,
          unread: `“${name}”: Artifact created, but could not confirm that the chat was created. Check your recent chats.`,
        },
      };
      await chats.run(created.id, words, async () => {
        await getJson<SessionRecord>(
          '/api/sessions',
          failed,
          postJson({
            title: created.title,
            privacy_class: 'local_only',
            provider: 'local_builtin',
            model_id: 'qwen3-4b-local',
            efficiency_mode: 'Auto',
            explanation_level: 'Simple',
            runtime_adapter: 'native',
          }),
        );
      });
    }

    if (!mountedRef.current) return;

    // Do not close or overwrite a newly opened/closed sheet.
    if (createGenRef.current === gen) {
      setCreating(false);
      setComposerOpen(false);
      openEditor(created);
    }
  };

  const chatStatus = (text: string) => (
    <p className="m-note" role="status" style={{ minHeight: 0, overflowWrap: 'anywhere' }}>
      {text}
    </p>
  );
  const chatNotes = (
    <>
      {Object.entries(changes.failed).map(([key, message]) => (
        <p key={key} className="m-problem">
          <span role={chats.role(key)}>{message}</span>{' '}
          <button type="button" className="m-text-button" aria-label={`Dismiss: ${message}`} onClick={() => chats.dismiss(key)}>
            Dismiss
          </button>
        </p>
      ))}
    </>
  );

  const handleSaveVersion = () => {
    if (!activeArtifact) return;
    const updated = saveNewVersion(activeArtifact, {
      content: editText,
      note: editNote,
      attribution: USER_LOCAL_ATTRIBUTION,
    });
    const nextList = updateArtifactInSession(updated);
    setArtifacts(nextList);
    clearArtifactDraft(activeArtifact.id);
    setEditNote('');
    setEditorMode('preview');
  };

  const requestRestore = (version: number) => {
    if (!activeArtifact) return;
    if (activeDraftDirty) {
      setConfirmRestoreVersion(version);
      return;
    }
    handleRestore(version);
  };

  const handleRestore = (version: number) => {
    if (!activeArtifact) return;
    const updated = restoreVersion(activeArtifact, version, USER_LOCAL_ATTRIBUTION);
    const nextList = updateArtifactInSession(updated);
    setArtifacts(nextList);
    clearArtifactDraft(activeArtifact.id);
    setEditText(currentContent(updated));
    setEditNote('');
    setDiffVersion(null);
    setConfirmRestoreVersion(null);
    setEditorMode('preview');
  };

  const handleCopy = async () => {
    if (!activeArtifact) return;
    if (!navigator.clipboard || typeof navigator.clipboard.writeText !== 'function') {
      setCopyState('failed');
      return;
    }
    clearCopyTimer();
    try {
      const contentToCopy = activeDraftDirty ? editText : undefined;
      await navigator.clipboard.writeText(buildExportMarkdown(activeArtifact, contentToCopy));
      if (!mountedRef.current) return;
      clearCopyTimer();
      setCopyState('copied');
      copyTimerRef.current = window.setTimeout(() => {
        copyTimerRef.current = null;
        if (mountedRef.current) setCopyState('idle');
      }, 1800);
    } catch {
      if (mountedRef.current) setCopyState('failed');
    }
  };

  const handleExport = () => {
    if (!activeArtifact) return;
    const contentToExport = activeDraftDirty ? editText : undefined;
    const md = buildExportMarkdown(activeArtifact, contentToExport);
    const blob = new Blob([md], { type: 'text/markdown;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    const suffix = activeDraftDirty ? `-v${activeArtifact.currentVersion}-draft` : `-v${activeArtifact.currentVersion}`;
    a.download = `${safeFileSlug(activeArtifact.title)}${suffix}.md`;
    a.click();
    if (!activeDraftDirty) {
      markArtifactExported(activeArtifact.id, activeArtifact.currentVersion);
    }
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
  };

  const activeText = activeArtifact ? currentContent(activeArtifact) : '';
  const diffLines = useMemo(() => {
    if (!activeArtifact || diffVersion === null) return [];
    const target = activeArtifact.versions.find((v) => v.version === diffVersion);
    if (!target) return [];
    return computeLineDiff(target.content, activeText);
  }, [activeArtifact, activeText, diffVersion]);

  return (
    <section aria-label="Artifacts">
      <div className="m-art-top">
        <div className="m-switch m-art-switch" role="group" aria-label="Artifact views">
          <button type="button" aria-pressed={tab === 'explore'} onClick={() => setTab('explore')}>
            Explore
          </button>
          <button type="button" aria-pressed={tab === 'yours'} onClick={() => setTab('yours')}>
            Yours ({artifacts.length})
          </button>
        </div>
        <button type="button" className="m-pill m-strong" onClick={() => openComposer()}>
          <Icon path={ICONS.new} size={18} />
          <span>Make doc / deck</span>
        </button>
      </div>

      {/* Always here, so that a screen reader hears its words change. Empty
          while a sheet, which has its own, is over the page. */}
      {chatStatus(composerOpen || activeArtifact ? '' : statusText(changes))}
      {!composerOpen && !activeArtifact && chatNotes}
      {signedOutNow && (
        <p className="m-problem" role="alert">
          {SIGNED_OUT_COPY}
        </p>
      )}

      {tab === 'explore' ? (
        <>
          <p className="m-note">Starter templates built into this app. Nothing is fetched from a feed.</p>
          <ul className="m-art-grid">
            {TEMPLATES.map((tpl) => (
              <li key={tpl.id} className="m-art-card">
                <div className="m-art-badges">
                  <span className={tpl.kind === 'deck' ? 'm-art-badge m-art-badge-deck' : 'm-art-badge'}>
                    {kindLabel(tpl.kind)}
                  </span>
                  <span className="m-art-badge">Local template</span>
                </div>
                <span className="m-art-title">{tpl.name}</span>
                <span className="m-art-desc">{tpl.summary}</span>
                <button
                  type="button"
                  className="m-pill"
                  aria-label={`Use ${tpl.name} template`}
                  onClick={() => openComposer(tpl.id)}
                >
                  Use template
                </button>
              </li>
            ))}
          </ul>
        </>
      ) : artifacts.length === 0 ? (
        <div className="m-art-empty">
          <strong>No artifacts yet</strong>
          <p>{UNSAVED_WARNING_COPY}</p>
          <button type="button" className="m-pill m-strong" onClick={() => openComposer()}>
            Make doc / deck
          </button>
        </div>
      ) : (
        <>
          <p className="m-note">{UNSAVED_WARNING_COPY}</p>
          <ul className="m-art-grid">
            {artifacts.map((art) => {
              const dirty = isArtifactDraftDirty(art, getArtifactDraft(art.id));
              return (
                <li key={art.id} className="m-art-card">
                  <button
                    type="button"
                    className="m-art-card-btn"
                    onClick={() => openEditor(art)}
                    aria-label={`Open ${art.title}`}
                  >
                    <div className="m-art-badges">
                      <span className={art.kind === 'deck' ? 'm-art-badge m-art-badge-deck' : 'm-art-badge'}>
                        {kindLabel(art.kind)}
                      </span>
                      <span className="m-art-badge m-art-badge-ver">v{art.currentVersion}</span>
                      {art.kind === 'deck' && (
                        <span className="m-art-badge">{slideCount(currentContent(art))} slides</span>
                      )}
                      {dirty && <span className="m-art-badge">Unsaved changes</span>}
                    </div>
                    <span className="m-art-title">{art.title}</span>
                    <span className="m-art-meta">Edited by {formatAttribution(art.lastEditedBy)}</span>
                  </button>
                </li>
              );
            })}
          </ul>
        </>
      )}

      {composerOpen && (
        <Sheet title="Make doc or deck" onClose={closeComposer}>
          <form onSubmit={(e) => void handleCreate(e)}>
            <p className="m-note">{UNSAVED_WARNING_COPY}</p>
            {composerDirty && (
              <div className="m-art-badges">
                <span className="m-art-badge">Unsaved changes</span>
                <button type="button" className="m-text-button" onClick={discardComposer} disabled={creating}>
                  Discard draft
                </button>
              </div>
            )}

            <div className="m-art-field">
              <label htmlFor="m-art-tpl">Template</label>
              <select
                id="m-art-tpl"
                value={composer.templateId}
                disabled={creating}
                onChange={(e) => {
                  const next = applyTemplateToComposer(composer, e.target.value);
                  setComposer(next);
                  setComposerDraft(next);
                }}
              >
                {TEMPLATES.map((tpl) => (
                  <option key={tpl.id} value={tpl.id}>
                    {tpl.name} ({kindLabel(tpl.kind)})
                  </option>
                ))}
                <option value="blank">Blank</option>
              </select>
            </div>

            {composer.templateId === 'blank' && (
              <div className="m-art-field">
                <label htmlFor="m-art-kind">Kind</label>
                <select
                  id="m-art-kind"
                  value={composer.kind}
                  disabled={creating}
                  onChange={(e) => updateComposer({ kind: e.target.value as ArtifactKind })}
                >
                  <option value="doc">Doc</option>
                  <option value="deck">Deck</option>
                  <option value="note">Note</option>
                </select>
              </div>
            )}

            <div className="m-art-field">
              <label htmlFor="m-art-title">Title</label>
              <input
                id="m-art-title"
                type="text"
                value={composer.title}
                disabled={creating}
                onChange={(e) => updateComposer({ title: e.target.value, titleEdited: e.target.value.trim().length > 0 })}
                placeholder="e.g. Q1 roadmap"
              />
            </div>

            <div className="m-art-field">
              <label htmlFor="m-art-outline">Outline or notes</label>
              <textarea
                id="m-art-outline"
                value={composer.outline}
                disabled={creating}
                onChange={(e) => updateComposer({ outline: e.target.value })}
                placeholder="Optional key points to seed the draft"
              />
            </div>

            <label className="m-note">
              <input
                type="checkbox"
                checked={composer.alsoStartChat}
                disabled={creating}
                onChange={(e) => updateComposer({ alsoStartChat: e.target.checked })}
              />
              <span>Also create an empty Local Only chat with this title</span>
            </label>

            {composerProblem && (
              <p className="m-problem" role="alert">
                {composerProblem}
              </p>
            )}
            {chatStatus(statusText(changes))}
            {chatNotes}

            <div className="m-art-actions">
              <button type="submit" className="m-pill m-strong" disabled={creating}>
                {creating ? 'Creating…' : 'Create artifact'}
              </button>
              <button type="button" className="m-pill" onClick={closeComposer}>
                {creating ? 'Close' : 'Cancel'}
              </button>
            </div>
          </form>
        </Sheet>
      )}

      {activeArtifact && (
        <Sheet
          title={activeArtifact.title}
          onClose={() => {
            clearCopyTimer();
            setActiveId(null);
          }}
        >
          <div className="m-scroll">
            <p className="m-note">{UNSAVED_WARNING_COPY}</p>
            {chatStatus(statusText(changes))}
            {chatNotes}
            <div className="m-art-badges">
              <span className={activeArtifact.kind === 'deck' ? 'm-art-badge m-art-badge-deck' : 'm-art-badge'}>
                {kindLabel(activeArtifact.kind)}
              </span>
              <span className="m-art-badge m-art-badge-ver">v{activeArtifact.currentVersion}</span>
              {activeArtifact.kind === 'deck' && (
                <span className="m-art-badge">{slideCount(activeText)} slides</span>
              )}
              {activeDraftDirty && <span className="m-art-badge">Unsaved changes</span>}
            </div>
            <p className="m-art-meta">
              Created by {formatAttribution(activeArtifact.createdBy)} · Last edited by{' '}
              {formatAttribution(activeArtifact.lastEditedBy)}
            </p>

            <div className="m-switch m-art-switch" role="group" aria-label="Editor view">
              <button type="button" aria-pressed={editorMode === 'preview'} onClick={() => setEditorMode('preview')}>
                Preview
              </button>
              <button
                type="button"
                aria-pressed={editorMode === 'edit'}
                onClick={() => setEditorMode('edit')}
              >
                Edit
              </button>
              <button type="button" aria-pressed={editorMode === 'history'} onClick={() => setEditorMode('history')}>
                History ({activeArtifact.versions.length})
              </button>
            </div>

            <div className="m-art-actions">
              <button type="button" className="m-pill" onClick={() => void handleCopy()}>
                {copyState === 'copied' ? 'Copied' : activeDraftDirty ? 'Copy draft Markdown' : 'Copy Markdown'}
              </button>
              <button type="button" className="m-pill" onClick={handleExport}>
                {activeDraftDirty ? 'Export draft .md' : 'Export .md'}
              </button>
            </div>

            {copyState === 'failed' && (
              <p className="m-problem" role="alert">
                Could not copy to clipboard. Select the text or use Export .md.
              </p>
            )}

            {editorMode === 'preview' && (
              <div className="m-art-preview" style={{ marginTop: '0.75rem' }}>
                <MarkdownRenderer content={activeText} />
              </div>
            )}

            {editorMode === 'edit' && (
              <div>
                <div className="m-art-field">
                  <label htmlFor="m-art-body">
                    {activeArtifact.kind === 'deck' ? 'Slides (separate with ---)' : 'Markdown'}
                  </label>
                  <textarea
                    id="m-art-body"
                    value={editText}
                    onChange={(e) => handleEditTextChange(e.target.value)}
                  />
                </div>
                <div className="m-art-field">
                  <label htmlFor="m-art-note">Version note</label>
                  <input
                    id="m-art-note"
                    type="text"
                    value={editNote}
                    onChange={(e) => handleEditNoteChange(e.target.value)}
                    placeholder="What changed?"
                  />
                </div>
                <div className="m-art-actions">
                  <button type="button" className="m-pill m-strong" onClick={handleSaveVersion}>
                    Save as v{activeArtifact.currentVersion + 1}
                  </button>
                  {activeDraftDirty && (
                    <button type="button" className="m-pill" onClick={handleDiscardDraft}>
                      Discard
                    </button>
                  )}
                  <button type="button" className="m-pill" onClick={() => setEditorMode('preview')}>
                    Preview
                  </button>
                </div>
              </div>
            )}

            {editorMode === 'history' && (
              <div style={{ marginTop: '0.75rem' }}>
                {activeArtifact.versions.map((ver) => (
                  <article key={ver.version} className="m-art-version">
                    <div className="m-art-badges">
                      <span className="m-art-badge m-art-badge-ver">v{ver.version}</span>
                      {ver.version === activeArtifact.currentVersion && (
                        <span className="m-art-badge">Current</span>
                      )}
                    </div>
                    <div className="m-art-desc">{ver.note}</div>
                    <div className="m-art-meta">
                      {formatAttribution(ver.attribution)} · {new Date(ver.createdAt).toLocaleString()}
                    </div>
                    {ver.version !== activeArtifact.currentVersion && (
                      <div className="m-art-actions">
                        <button
                          type="button"
                          className="m-pill"
                          aria-label={
                            diffVersion === ver.version
                              ? `Hide diff for v${ver.version}`
                              : `Diff v${ver.version} vs current`
                          }
                          onClick={() => setDiffVersion(diffVersion === ver.version ? null : ver.version)}
                        >
                          {diffVersion === ver.version ? 'Hide diff' : 'Diff vs current'}
                        </button>
                        <button
                          type="button"
                          className="m-pill m-strong"
                          aria-label={`Restore v${ver.version} as v${activeArtifact.currentVersion + 1}`}
                          onClick={() => requestRestore(ver.version)}
                        >
                          Restore as v{activeArtifact.currentVersion + 1}
                        </button>
                      </div>
                    )}
                    {confirmRestoreVersion === ver.version && (
                      <div className="m-art-actions">
                        <span className="m-problem" role="alert">
                          You have unsaved edits. Restore anyway?
                        </span>
                        <button type="button" className="m-pill m-strong" onClick={() => handleRestore(ver.version)}>
                          Restore
                        </button>
                        <button type="button" className="m-pill" onClick={() => setConfirmRestoreVersion(null)}>
                          Cancel
                        </button>
                      </div>
                    )}
                    {diffVersion === ver.version && (
                      <pre className="m-art-diff" aria-label={`Diff from v${ver.version} to current`}>
                        {diffLines.map((line, i) => (
                          <div
                            key={i}
                            className={
                              line.type === 'added'
                                ? 'm-art-diff-add'
                                : line.type === 'removed'
                                  ? 'm-art-diff-rem'
                                  : undefined
                            }
                          >
                            {line.type === 'added' ? '+ ' : line.type === 'removed' ? '- ' : '  '}
                            {line.text}
                          </div>
                        ))}
                      </pre>
                    )}
                  </article>
                ))}
              </div>
            )}
          </div>
        </Sheet>
      )}
    </section>
  );
}
