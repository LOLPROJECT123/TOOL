import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import type { FormEvent } from 'react';
import { MarkdownRenderer } from '../../components/MarkdownRenderer';
import { onShownAgain } from '../../components/shownAgain';
import type { SessionRecord } from '../../types';
import { Icon } from '../shell/icons';
import { ICONS } from '../shell/iconPaths';
import { changeBoard, chatCheck, getJson, onPaired, onSignOut, postJson, shortName, statusText, stillRunning } from '../shell/reach';
import { Sheet } from '../shell/Sheet';
import {
  COMPOSER_COPY,
  TEMPLATES,
  UNSAVED_WARNING_COPY,
  applyTemplateToComposer,
  buildExportMarkdown,
  clearComposerDraft,
  computeLineDiff,
  getComposerDraft,
  isComposerDraftDirty,
  kindLabel,
  newDocument,
  safeFileSlug,
  setComposerDraft,
  slideCount,
} from './artifacts';
import type { ArtifactKind, ComposerDraft } from './artifacts';
import {
  createDocument,
  dismiss,
  dismissCreate,
  dropDraft,
  library,
  readDocument,
  readList,
  readVersion,
  removeDocument,
  restoreVersion,
  savedBy,
  saveVersion,
  swapKeptForm,
  forgetCreate,
  discardKeptForm,
  typed,
  watchLibrary,
} from './library';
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

/** The most of a text that a card shows. */
const PREVIEW = 120;

// Chats being made for artifacts, and their failures. It lives as long as the
// page, not the screen.
const chats = changeBoard();

const when = (at: string) => new Date(at).toLocaleString();

export default function ArtifactsScreen() {
  const lib = useSyncExternalStore(watchLibrary, library);
  const [tab, setTab] = useState<Tab>('explore');
  const changes = useSyncExternalStore(chats.subscribe, chats.get);
  // The document whose chat the open form is waiting for.
  const chatForRef = useRef('');
  useEffect(() => () => chats.leaveScreen(), []);

  const [composerOpen, setComposerOpen] = useState(false);
  // The composer's words live with the page; this only draws them again.
  const [, setTyped] = useState(0);
  const composer = getComposerDraft() ?? EMPTY_COMPOSER;

  const mountedRef = useRef(true);
  const createGenRef = useRef(0);
  const formRef = useRef<HTMLFormElement>(null);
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
  const activeRef = useRef<string | null>(null);
  const [editorMode, setEditorMode] = useState<EditorMode>('preview');
  const [diffVersion, setDiffVersion] = useState<number | null>(null);
  const [confirmRestore, setConfirmRestore] = useState<number | null>(null);
  // The newest version when Delete was pressed.
  const [confirmDelete, setConfirmDelete] = useState<number | null>(null);
  const [copyState, setCopyState] = useState<CopyState>('idle');

  useEffect(() => {
    activeRef.current = activeId;
  }, [activeId]);

  useEffect(() => {
    let gone = false;
    void Promise.resolve().then(() => {
      if (!gone) void readList();
    });
    const stops = [
      onSignOut(() => {
        setComposerOpen(false);
        setActiveId(null);
      }),
      // A new pairing shows what TOOL holds.
      onPaired(() => void readList()),
      onShownAgain(() => {
        void readList();
        if (activeRef.current) void readDocument(activeRef.current);
      }),
    ];
    return () => {
      gone = true;
      for (const stop of stops) stop();
    };
  }, []);

  const opened = activeId ? lib.opened[activeId] : undefined;
  const draft = activeId ? lib.drafts[activeId] : undefined;
  const listed = lib.list?.find((d) => d.id === activeId);
  const activeTitle = opened?.doc.title ?? listed?.title ?? 'Document';
  const busy = activeId ? lib.busy[activeId] : undefined;
  const said = activeId ? lib.said[activeId] : undefined;
  const text = draft?.text ?? opened?.content ?? '';
  const note = draft?.note ?? '';
  // Saved by someone else since these words were begun.
  const conflict = !!draft && !!opened && draft.base !== opened.doc.version && busy === undefined;

  // What TOOL holds, and what has unsaved words but is not in that list.
  const listedIds = new Set(lib.list?.map((d) => d.id));
  const kept = Object.keys(lib.drafts)
    .filter((id) => !listedIds.has(id) && lib.opened[id])
    .map((id) => lib.opened[id].doc);
  const cards = [...(lib.list ?? []), ...kept];
  // Words of a document that is neither listed nor held as read.
  const orphans = lib.list ? Object.entries(lib.drafts).filter(([id]) => !listedIds.has(id) && !lib.opened[id]) : [];

  const updateComposer = (next: ComposerDraft) => {
    setComposerDraft(next);
    setTyped((n) => n + 1);
  };

  const openComposer = (templateId?: string) => {
    createGenRef.current += 1;
    if (templateId && !lib.creating) updateComposer(applyTemplateToComposer(composer, templateId));
    setComposerOpen(true);
  };

  const closeComposer = () => {
    // The words stay in memory and are there on reopen.
    createGenRef.current += 1;
    chats.leave(chatForRef.current);
    setComposerOpen(false);
  };

  const discardComposer = () => {
    clearComposerDraft();
    dismissCreate();
    setTyped((n) => n + 1);
  };

  const openEditor = (id: string) => {
    clearCopyTimer();
    setActiveId(id);
    setEditorMode(library().drafts[id] ? 'edit' : 'preview');
    setDiffVersion(null);
    setConfirmRestore(null);
    setConfirmDelete(null);
    setCopyState('idle');
    void readDocument(id);
  };

  const closeEditor = () => {
    clearCopyTimer();
    setActiveId(null);
  };

  const handleCreate = async (e?: FormEvent, anotherOne = false) => {
    e?.preventDefault();
    if (library().creating) return;
    const gen = ++createGenRef.current;
    const form = composer;
    const doc = await createDocument(newDocument(form), form, anotherOne);
    // Not confirmed: the sheet and its words stay.
    if (!doc) return;
    if (mountedRef.current) setTab('yours');

    if (form.alsoStartChat) {
      const name = shortName(doc.title);
      const failed = `"${name}": Artifact created, but the chat was not created`;
      chatForRef.current = doc.id;
      const words = {
        running: stillRunning('creating the chat for', name),
        failed,
        action: 'chat',
        // The document is saved; only its chat is looked for on the gateway.
        check: {
          ...chatCheck(name, doc.title),
          found: (count: number) =>
            count === 1
              ? `“${name}”: Artifact created, and its chat is in your recent chats now.`
              : `“${name}”: Artifact created, and ${count} new chats with its name are in your recent chats now.`,
          present: `“${name}”: Artifact created. A chat with its name is already in your recent chats.`,
          missing: `“${name}”: Artifact created. Its chat is not in your recent chats.`,
          unread: `“${name}”: Artifact created, but could not confirm that the chat was created. Check your recent chats.`,
        },
      };
      await chats.run(doc.id, words, async () => {
        await getJson<SessionRecord>(
          '/api/sessions',
          failed,
          postJson({
            title: doc.title,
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

    // Do not close or overwrite a newly opened or closed sheet.
    if (mountedRef.current && createGenRef.current === gen) {
      setComposerOpen(false);
      openEditor(doc.id);
    }
  };

  const chatStatus = (words: string) => (
    <p className="m-note" role="status" style={{ minHeight: 0, overflowWrap: 'anywhere' }}>
      {words}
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

  /** How a change ended, with its way out. */
  const outcome = (key: string, message: { text: string; failed: boolean }, close: () => void) => (
    <p key={key} className={message.failed ? 'm-problem' : 'm-note'} role={message.failed ? 'alert' : 'status'}>
      <span>{message.text}</span>{' '}
      <button type="button" className="m-text-button" aria-label={`Dismiss: ${message.text}`} onClick={close}>
        Dismiss
      </button>
    </p>
  );
  const createOutcome = lib.createSaid && outcome('create', lib.createSaid, dismissCreate);
  const unconfirmedList = lib.unsure.length > 0 && (
    <div>
      <p className="m-note">Not confirmed as saved:</p>
      <ul>
        {lib.unsure.map(({ key, title }) => (
          <li key={key}>
            {title}{' '}
            <button type="button" className="m-text-button" aria-label={`Forget ${title}`} onClick={() => forgetCreate(key)}>
              Forget
            </button>
          </li>
        ))}
      </ul>
    </div>
  );
  const earlierWords = lib.keptForms.map((words, at) => (
    <div key={at}>
      <p className="m-note">Earlier words for a new document are still kept:</p>
      <pre className="m-art-diff">{[words.title, words.outline].filter(Boolean).join('\n')}</pre>
      <div className="m-art-actions">
        <button
          type="button"
          className="m-pill"
          disabled={lib.creating}
          onClick={() => {
            swapKeptForm(at);
            setTyped((n) => n + 1);
          }}
        >
          Use the earlier words
        </button>
        <button type="button" className="m-pill" onClick={() => discardKeptForm(at)}>
          Discard the earlier words
        </button>
      </div>
    </div>
  ));

  const handleRestore = (version: number) => {
    if (!activeId) return;
    setConfirmRestore(null);
    setDiffVersion(null);
    void restoreVersion(activeId, version);
  };

  const requestRestore = (version: number) => {
    if (draft) setConfirmRestore(version);
    else handleRestore(version);
  };

  const handleDelete = async () => {
    const id = activeId;
    const version = confirmDelete;
    if (!id || version === null) return;
    setConfirmDelete(null);
    const gone = await removeDocument(id, activeTitle, version);
    // Only the sheet of the document that was deleted.
    if (gone) setActiveId((open) => (open === id ? null : open));
  };

  // Words typed over an older version go out under that one, with no name.
  const exportVersion = draft?.base ?? opened?.doc.version ?? 0;
  const exported = () => {
    const older = exportVersion !== opened!.doc.version;
    const doc = { ...opened!.doc, version: exportVersion };
    return buildExportMarkdown(doc, text, older ? null : savedBy(opened!.doc.updated_by), !!draft);
  };

  const handleCopy = async () => {
    if (!opened) return;
    if (!navigator.clipboard || typeof navigator.clipboard.writeText !== 'function') {
      setCopyState('failed');
      return;
    }
    clearCopyTimer();
    try {
      await navigator.clipboard.writeText(exported());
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
    if (!opened) return;
    const blob = new Blob([exported()], { type: 'text/markdown;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `${safeFileSlug(opened.doc.title)}-v${exportVersion}${draft ? '-draft' : ''}.md`;
    a.click();
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
  };

  const older = activeId && diffVersion !== null ? lib.old[`${activeId}/${diffVersion}`]?.text : undefined;
  const newest = opened?.content ?? '';
  const diffLines = useMemo(() => (older === undefined ? [] : computeLineDiff(older, newest)), [older, newest]);
  const composerDirty = isComposerDraftDirty(composer);

  return (
    <section aria-label="Artifacts">
      <div className="m-art-top">
        <div className="m-switch m-art-switch" role="group" aria-label="Artifact views">
          <button type="button" aria-pressed={tab === 'explore'} onClick={() => setTab('explore')}>
            Explore
          </button>
          <button type="button" aria-pressed={tab === 'yours'} onClick={() => setTab('yours')}>
            Yours{lib.list ? ` (${lib.list.length})` : ''}
          </button>
        </div>
        <button type="button" className="m-pill m-strong" onClick={() => openComposer()}>
          <Icon path={ICONS.new} size={18} />
          <span>Make doc / deck</span>
        </button>
      </div>

      {/* Always here, so that a screen reader hears its words change. Empty
          while a sheet, which has its own, is over the page. */}
      {chatStatus(composerOpen || activeId ? '' : statusText(changes))}
      {!composerOpen && !activeId && (
        <>
          {chatNotes}
          {createOutcome}
          {unconfirmedList}
          {earlierWords}
          {Object.entries(lib.said).map(([id, message]) => outcome(id, message, () => dismiss(id)))}
        </>
      )}
      {lib.held && !lib.list && (
        <p className="m-note" role="status">
          Your unsaved words are kept on this page and show again after you sign in. Reloading this page loses them, and
          so does opening the sign-in link in this tab: open it in a new one.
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
      ) : (
        <>
          {lib.listProblem && (
            <div>
              <p className="m-problem" role="alert">
                {lib.listProblem}
              </p>
              <button type="button" className="m-pill" disabled={lib.listReading} onClick={() => void readList()}>
                Try again
              </button>
            </div>
          )}
          {!lib.list && !lib.listProblem && <p className="m-note">Reading…</p>}
          {orphans.map(([id, words]) => (
            <div key={id}>
              <p className="m-note">Unsaved words of a document TOOL no longer lists. Copy what you want to keep.</p>
              <pre className="m-art-diff">{words.text}</pre>
              <button type="button" className="m-pill" onClick={() => dropDraft(id)}>
                Discard these words
              </button>
            </div>
          ))}
          {lib.list && cards.length === 0 && (
            <div className="m-art-empty">
              <strong>No documents yet</strong>
              <p>What you make here is saved by TOOL.</p>
              <button type="button" className="m-pill m-strong" onClick={() => openComposer()}>
                Make doc / deck
              </button>
            </div>
          )}
          <ul className="m-art-grid">
            {cards.map((doc) => {
              // Only from a text that was already read, and only if it is the newest.
              const seen = lib.opened[doc.id];
              const preview = seen?.doc.version === doc.version ? seen.content : null;
              return (
                <li key={doc.id} className="m-art-card">
                  <button type="button" className="m-art-card-btn" onClick={() => openEditor(doc.id)} aria-label={`Open ${doc.title}`}>
                    <div className="m-art-badges">
                      <span className={doc.kind === 'deck' ? 'm-art-badge m-art-badge-deck' : 'm-art-badge'}>
                        {kindLabel(doc.kind)}
                      </span>
                      <span className="m-art-badge m-art-badge-ver">v{doc.version}</span>
                      {doc.kind === 'deck' && preview !== null && <span className="m-art-badge">{slideCount(preview)} slides</span>}
                      {lib.drafts[doc.id] && <span className="m-art-badge">Unsaved changes</span>}
                      {lib.list && !listedIds.has(doc.id) && <span className="m-art-badge">No longer in TOOL</span>}
                    </div>
                    <span className="m-art-title">{doc.title}</span>
                    {preview !== null && <span className="m-art-desc">{preview.slice(0, PREVIEW)}</span>}
                    <span className="m-art-meta">
                      Saved by {savedBy(doc.updated_by)} · {when(doc.updated_at)}
                    </span>
                  </button>
                </li>
              );
            })}
          </ul>
        </>
      )}

      {composerOpen && (
        <Sheet title="Make doc or deck" onClose={closeComposer}>
          <form ref={formRef} tabIndex={-1} onSubmit={(e) => void handleCreate(e)}>
            <p className="m-note">{COMPOSER_COPY}</p>
            {composerDirty && (
              <div className="m-art-badges">
                <span className="m-art-badge">Unsaved changes</span>
                <button type="button" className="m-text-button" onClick={discardComposer} disabled={lib.creating}>
                  Discard draft
                </button>
              </div>
            )}

            <div className="m-art-field">
              <label htmlFor="m-art-tpl">Template</label>
              <select
                id="m-art-tpl"
                value={composer.templateId}
                disabled={lib.creating}
                onChange={(e) => updateComposer(applyTemplateToComposer(composer, e.target.value))}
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
                  disabled={lib.creating}
                  onChange={(e) => updateComposer({ ...composer, kind: e.target.value as ArtifactKind })}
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
                disabled={lib.creating}
                onChange={(e) =>
                  updateComposer({ ...composer, title: e.target.value, titleEdited: e.target.value.trim().length > 0 })
                }
                placeholder="e.g. Q1 roadmap"
              />
            </div>

            <div className="m-art-field">
              <label htmlFor="m-art-outline">Outline or notes</label>
              <textarea
                id="m-art-outline"
                value={composer.outline}
                disabled={lib.creating}
                onChange={(e) => updateComposer({ ...composer, outline: e.target.value })}
                placeholder="Optional key points to seed the draft"
              />
            </div>

            <label className="m-note">
              <input
                type="checkbox"
                checked={composer.alsoStartChat}
                disabled={lib.creating}
                onChange={(e) => updateComposer({ ...composer, alsoStartChat: e.target.checked })}
              />
              <span>Also create an empty Local Only chat with this title</span>
            </label>

            {createOutcome}
            {lib.createAsk === JSON.stringify(newDocument(composer)) && (
              <div>
                <p className="m-note">Press Make another one to send it anyway.</p>
                <button
                  type="button"
                  className="m-pill"
                  onClick={() => {
                    // The button goes away: the focus stays in this form.
                    formRef.current?.focus();
                    void handleCreate(undefined, true);
                  }}
                >
                  Make another one
                </button>
              </div>
            )}
            {unconfirmedList}
            {earlierWords}
            {chatStatus(statusText(changes))}
            {chatNotes}

            <div className="m-art-actions">
              <button type="submit" className="m-pill m-strong" disabled={lib.creating}>
                {lib.creating ? 'Creating…' : 'Create artifact'}
              </button>
              <button type="button" className="m-pill" onClick={closeComposer}>
                {lib.creating ? 'Close' : 'Cancel'}
              </button>
            </div>
          </form>
        </Sheet>
      )}

      {activeId && (
        <Sheet title={activeTitle} onClose={closeEditor}>
          <div className="m-scroll">
            {chatStatus(statusText(changes))}
            {chatNotes}
            {said && outcome(activeId, said, () => dismiss(activeId))}
            {lib.openProblem[activeId] && (
              <div>
                <p className="m-problem" role="alert">
                  {lib.openProblem[activeId]}
                  {opened ? ' What is shown was read earlier.' : ''}
                </p>
                <button type="button" className="m-pill" onClick={() => void readDocument(activeId)}>
                  Try again
                </button>
              </div>
            )}
            {!opened && !lib.openProblem[activeId] && <p className="m-note">Reading…</p>}

            {opened && (
              <>
                {draft && <p className="m-note">{UNSAVED_WARNING_COPY}</p>}
                <div className="m-art-badges">
                  <span className={opened.doc.kind === 'deck' ? 'm-art-badge m-art-badge-deck' : 'm-art-badge'}>
                    {kindLabel(opened.doc.kind)}
                  </span>
                  <span className="m-art-badge m-art-badge-ver">v{opened.doc.version}</span>
                  {opened.doc.kind === 'deck' && <span className="m-art-badge">{slideCount(opened.content)} slides</span>}
                  {draft && <span className="m-art-badge">Unsaved changes</span>}
                </div>
                <p className="m-art-meta">
                  Created by {savedBy(opened.doc.created_by)} · Last saved by {savedBy(opened.doc.updated_by)}
                </p>

                {conflict && (
                  <div>
                    <p className="m-problem" role="alert">
                      A newer version was saved after you began typing. Your words are under Edit. Choose which to keep.
                    </p>
                    <p className="m-art-meta">
                      Saved as version {opened.doc.version} by {savedBy(opened.doc.updated_by)}:
                    </p>
                    <pre className="m-art-diff">{opened.content}</pre>
                    <div className="m-art-actions">
                      <button
                        type="button"
                        className="m-pill m-strong"
                        onClick={() => void saveVersion(activeId, text, note.trim(), opened.doc.version)}
                      >
                        Save mine as v{opened.doc.version + 1}
                      </button>
                      <button type="button" className="m-pill" onClick={() => dropDraft(activeId)}>
                        Keep the saved version
                      </button>
                    </div>
                  </div>
                )}

                <div className="m-switch m-art-switch" role="group" aria-label="Editor view">
                  <button type="button" aria-pressed={editorMode === 'preview'} onClick={() => setEditorMode('preview')}>
                    Preview
                  </button>
                  <button type="button" aria-pressed={editorMode === 'edit'} onClick={() => setEditorMode('edit')}>
                    Edit
                  </button>
                  <button type="button" aria-pressed={editorMode === 'history'} onClick={() => setEditorMode('history')}>
                    History ({opened.versions.length})
                  </button>
                </div>

                <div className="m-art-actions">
                  <button type="button" className="m-pill" onClick={() => void handleCopy()}>
                    {copyState === 'copied' ? 'Copied' : draft ? 'Copy draft Markdown' : 'Copy Markdown'}
                  </button>
                  <button type="button" className="m-pill" onClick={handleExport}>
                    {draft ? 'Export draft .md' : 'Export .md'}
                  </button>
                  <button
                    type="button"
                    className="m-pill"
                    disabled={busy !== undefined}
                    onClick={() => setConfirmDelete(opened.doc.version)}
                  >
                    Delete
                  </button>
                </div>

                {confirmDelete !== null && (
                  <div className="m-art-actions">
                    <span className="m-problem" role="alert">
                      Delete “{opened.doc.title}” and all its versions?{draft ? ' Your unsaved words are deleted too.' : ''}{' '}
                      This cannot be undone.
                    </span>
                    <button type="button" className="m-pill m-strong" onClick={() => void handleDelete()}>
                      Delete “{shortName(opened.doc.title)}”
                    </button>
                    <button type="button" className="m-pill" onClick={() => setConfirmDelete(null)}>
                      Cancel
                    </button>
                  </div>
                )}

                {copyState === 'failed' && (
                  <p className="m-problem" role="alert">
                    Could not copy to clipboard. Select the text or use Export .md.
                  </p>
                )}

                {editorMode === 'preview' && (
                  <div className="m-art-preview" style={{ marginTop: '0.75rem' }}>
                    <MarkdownRenderer content={opened.content} />
                  </div>
                )}

                {editorMode === 'edit' && (
                  <div>
                    <div className="m-art-field">
                      <label htmlFor="m-art-body">
                        {opened.doc.kind === 'deck' ? 'Slides (separate with ---)' : 'Markdown'}
                      </label>
                      <textarea id="m-art-body" value={text} onChange={(e) => typed(activeId, e.target.value, note)} />
                    </div>
                    <div className="m-art-field">
                      <label htmlFor="m-art-note">Version note</label>
                      <input
                        id="m-art-note"
                        type="text"
                        value={note}
                        onChange={(e) => typed(activeId, text, e.target.value)}
                        placeholder="What changed?"
                      />
                    </div>
                    <div className="m-art-actions">
                      {!conflict && (
                        <button
                          type="button"
                          className="m-pill m-strong"
                          disabled={!draft || busy !== undefined}
                          onClick={() => draft && void saveVersion(activeId, text, note.trim(), draft.base)}
                        >
                          {busy ?? `Save as v${opened.doc.version + 1}`}
                        </button>
                      )}
                      {draft && (
                        <button type="button" className="m-pill" disabled={busy !== undefined} onClick={() => dropDraft(activeId)}>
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
                    {[...opened.versions].reverse().map((ver) => (
                      <article key={ver.version} className="m-art-version">
                        <div className="m-art-badges">
                          <span className="m-art-badge m-art-badge-ver">v{ver.version}</span>
                          {ver.version === opened.doc.version && <span className="m-art-badge">Current</span>}
                        </div>
                        <div className="m-art-desc">{ver.note}</div>
                        <div className="m-art-meta">
                          {savedBy(ver.made_by)} · {when(ver.made_at)}
                        </div>
                        {ver.version !== opened.doc.version && (
                          <div className="m-art-actions">
                            <button
                              type="button"
                              className="m-pill"
                              aria-label={
                                diffVersion === ver.version ? `Hide diff for v${ver.version}` : `Diff v${ver.version} vs current`
                              }
                              onClick={() => {
                                if (diffVersion === ver.version) return setDiffVersion(null);
                                setDiffVersion(ver.version);
                                void readVersion(activeId, ver.version);
                              }}
                            >
                              {diffVersion === ver.version ? 'Hide diff' : 'Diff vs current'}
                            </button>
                            <button
                              type="button"
                              className="m-pill m-strong"
                              disabled={busy !== undefined}
                              aria-label={`Restore v${ver.version} as v${opened.doc.version + 1}`}
                              onClick={() => requestRestore(ver.version)}
                            >
                              Restore as v{opened.doc.version + 1}
                            </button>
                          </div>
                        )}
                        {lib.old[`${activeId}/${ver.version}`]?.problem && (
                          <p className="m-problem" role="alert">
                            {lib.old[`${activeId}/${ver.version}`].problem}
                          </p>
                        )}
                        {confirmRestore === ver.version && (
                          <div className="m-art-actions">
                            <span className="m-problem" role="alert">
                              Your unsaved words are thrown away. Restore anyway?
                            </span>
                            <button type="button" className="m-pill m-strong" onClick={() => handleRestore(ver.version)}>
                              Restore
                            </button>
                            <button type="button" className="m-pill" onClick={() => setConfirmRestore(null)}>
                              Cancel
                            </button>
                          </div>
                        )}
                        {diffVersion === ver.version && older !== undefined && (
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
              </>
            )}
          </div>
        </Sheet>
      )}
    </section>
  );
}
