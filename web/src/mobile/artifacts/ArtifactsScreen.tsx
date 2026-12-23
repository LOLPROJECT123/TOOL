import { useMemo, useState } from 'react';
import type { FormEvent } from 'react';
import { MarkdownRenderer } from '../../components/MarkdownRenderer';
import type { SessionRecord } from '../../types';
import { Icon } from '../shell/icons';
import { ICONS } from '../shell/iconPaths';
import { getJson, messageOf, postJson } from '../shell/reach';
import { Sheet } from '../shell/Sheet';
import {
  TEMPLATES,
  USER_LOCAL_ATTRIBUTION,
  buildExportMarkdown,
  computeLineDiff,
  createArtifact,
  currentContent,
  formatAttribution,
  getSessionArtifacts,
  kindLabel,
  restoreVersion,
  safeFileSlug,
  saveNewVersion,
  setSessionArtifacts,
  slideCount,
} from './artifacts';
import type { Artifact, ArtifactKind } from './artifacts';
import './artifacts.css';

type Tab = 'explore' | 'yours';
type EditorMode = 'preview' | 'edit' | 'history';

export default function ArtifactsScreen() {
  const [tab, setTab] = useState<Tab>('explore');
  const [artifacts, setArtifacts] = useState<Artifact[]>(() => getSessionArtifacts());

  const [composerOpen, setComposerOpen] = useState(false);
  const [selectedTemplateId, setSelectedTemplateId] = useState<string>('doc-brief');
  const [draftKind, setDraftKind] = useState<ArtifactKind>('doc');
  const [draftTitle, setDraftTitle] = useState('');
  const [draftOutline, setDraftOutline] = useState('');
  const [alsoStartChat, setAlsoStartChat] = useState(false);
  const [composerProblem, setComposerProblem] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);

  const [activeId, setActiveId] = useState<string | null>(null);
  const [editorMode, setEditorMode] = useState<EditorMode>('preview');
  const [editText, setEditText] = useState('');
  const [editNote, setEditNote] = useState('');
  const [diffVersion, setDiffVersion] = useState<number | null>(null);
  const [copied, setCopied] = useState(false);

  const updateArtifacts = (next: Artifact[]) => {
    setSessionArtifacts(next);
    setArtifacts(next);
  };

  const activeArtifact = useMemo(
    () => artifacts.find((a) => a.id === activeId) ?? null,
    [artifacts, activeId],
  );

  const openComposer = (templateId: string) => {
    setSelectedTemplateId(templateId);
    const tpl = TEMPLATES.find((t) => t.id === templateId);
    if (tpl) {
      setDraftKind(tpl.kind);
      setDraftTitle(tpl.defaultTitle);
    } else {
      setDraftTitle('');
    }
    setDraftOutline('');
    setAlsoStartChat(false);
    setComposerProblem(null);
    setComposerOpen(true);
  };

  const openEditor = (artifact: Artifact) => {
    setActiveId(artifact.id);
    setEditorMode('preview');
    setEditText(currentContent(artifact));
    setEditNote('');
    setDiffVersion(null);
    setCopied(false);
  };

  const handleCreate = async (e: FormEvent) => {
    e.preventDefault();
    setCreating(true);
    setComposerProblem(null);

    try {
      const created = createArtifact({
        templateId: selectedTemplateId === 'blank' ? null : selectedTemplateId,
        kind: draftKind,
        title: draftTitle,
        outline: draftOutline,
        attribution: USER_LOCAL_ATTRIBUTION,
      });

      if (alsoStartChat) {
        await getJson<SessionRecord>(
          '/api/sessions',
          'Created the local artifact, but could not start a draft chat.',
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
      }

      updateArtifacts([created, ...artifacts]);
      setComposerOpen(false);
      setTab('yours');
      openEditor(created);
    } catch (err) {
      setComposerProblem(messageOf(err, 'Could not create artifact.'));
    } finally {
      setCreating(false);
    }
  };

  const handleSaveVersion = () => {
    if (!activeArtifact) return;
    const updated = saveNewVersion(activeArtifact, {
      content: editText,
      note: editNote,
      attribution: USER_LOCAL_ATTRIBUTION,
    });
    updateArtifacts(artifacts.map((a) => (a.id === updated.id ? updated : a)));
    setEditNote('');
    setEditorMode('preview');
  };

  const handleRestore = (version: number) => {
    if (!activeArtifact) return;
    const updated = restoreVersion(activeArtifact, version, USER_LOCAL_ATTRIBUTION);
    updateArtifacts(artifacts.map((a) => (a.id === updated.id ? updated : a)));
    setEditText(currentContent(updated));
    setDiffVersion(null);
    setEditorMode('preview');
  };

  const handleCopy = async () => {
    if (!activeArtifact) return;
    try {
      await navigator.clipboard.writeText(buildExportMarkdown(activeArtifact));
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1600);
    } catch {
      setCopied(false);
    }
  };

  const handleExport = () => {
    if (!activeArtifact) return;
    const md = buildExportMarkdown(activeArtifact);
    const blob = new Blob([md], { type: 'text/markdown;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `${safeFileSlug(activeArtifact.title)}-v${activeArtifact.currentVersion}.md`;
    a.click();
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
        <div className="m-switch" role="group" aria-label="Artifact views">
          <button type="button" aria-pressed={tab === 'explore'} onClick={() => setTab('explore')}>
            Explore
          </button>
          <button type="button" aria-pressed={tab === 'yours'} onClick={() => setTab('yours')}>
            Yours ({artifacts.length})
          </button>
        </div>
        <button type="button" className="m-pill m-strong" onClick={() => openComposer('doc-brief')}>
          <Icon path={ICONS.new} size={18} />
          <span>Make doc / deck</span>
        </button>
      </div>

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
                <button type="button" className="m-pill" onClick={() => openComposer(tpl.id)}>
                  Use template
                </button>
              </li>
            ))}
          </ul>
        </>
      ) : artifacts.length === 0 ? (
        <div className="m-art-empty">
          <strong>No artifacts yet</strong>
          <p>Start from a local template or blank doc/deck. Items stay in memory for this session; export Markdown to keep a copy.</p>
          <button type="button" className="m-pill m-strong" onClick={() => openComposer('doc-brief')}>
            Make doc / deck
          </button>
        </div>
      ) : (
        <>
          <p className="m-note">Kept in memory for this session. Use Export .md to save a copy.</p>
          <ul className="m-art-grid">
            {artifacts.map((art) => (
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
                  </div>
                  <span className="m-art-title">{art.title}</span>
                  <span className="m-art-meta">Edited by {formatAttribution(art.lastEditedBy)}</span>
                </button>
              </li>
            ))}
          </ul>
        </>
      )}

      {composerOpen && (
        <Sheet title="Make doc or deck" onClose={() => setComposerOpen(false)}>
          <form onSubmit={(e) => void handleCreate(e)}>
            <div className="m-art-field">
              <label htmlFor="m-art-tpl">Template</label>
              <select
                id="m-art-tpl"
                value={selectedTemplateId}
                onChange={(e) => {
                  const val = e.target.value;
                  setSelectedTemplateId(val);
                  const tpl = TEMPLATES.find((t) => t.id === val);
                  if (tpl) setDraftKind(tpl.kind);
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

            {selectedTemplateId === 'blank' && (
              <div className="m-art-field">
                <label htmlFor="m-art-kind">Kind</label>
                <select
                  id="m-art-kind"
                  value={draftKind}
                  onChange={(e) => setDraftKind(e.target.value as ArtifactKind)}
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
                value={draftTitle}
                onChange={(e) => setDraftTitle(e.target.value)}
                placeholder="e.g. Q1 roadmap"
              />
            </div>

            <div className="m-art-field">
              <label htmlFor="m-art-outline">Outline or notes</label>
              <textarea
                id="m-art-outline"
                value={draftOutline}
                onChange={(e) => setDraftOutline(e.target.value)}
                placeholder="Optional key points to seed the draft"
              />
            </div>

            <label className="m-note">
              <input
                type="checkbox"
                checked={alsoStartChat}
                onChange={(e) => setAlsoStartChat(e.target.checked)}
              />
              <span>Also create a Local Only chat thread for this draft</span>
            </label>

            {composerProblem && (
              <p className="m-problem" role="alert">
                {composerProblem}
              </p>
            )}

            <div className="m-art-actions">
              <button type="submit" className="m-pill m-strong" disabled={creating}>
                {creating ? 'Creating…' : 'Create artifact'}
              </button>
              <button type="button" className="m-pill" onClick={() => setComposerOpen(false)}>
                Cancel
              </button>
            </div>
          </form>
        </Sheet>
      )}

      {activeArtifact && (
        <Sheet title={activeArtifact.title} onClose={() => setActiveId(null)}>
          <div className="m-scroll">
            <div className="m-art-badges">
              <span className={activeArtifact.kind === 'deck' ? 'm-art-badge m-art-badge-deck' : 'm-art-badge'}>
                {kindLabel(activeArtifact.kind)}
              </span>
              <span className="m-art-badge m-art-badge-ver">v{activeArtifact.currentVersion}</span>
              {activeArtifact.kind === 'deck' && (
                <span className="m-art-badge">{slideCount(activeText)} slides</span>
              )}
            </div>
            <p className="m-art-meta">
              Created by {formatAttribution(activeArtifact.createdBy)} · Last edited by{' '}
              {formatAttribution(activeArtifact.lastEditedBy)}
            </p>

            <div className="m-switch" role="group" aria-label="Editor view">
              <button type="button" aria-pressed={editorMode === 'preview'} onClick={() => setEditorMode('preview')}>
                Preview
              </button>
              <button
                type="button"
                aria-pressed={editorMode === 'edit'}
                onClick={() => {
                  setEditText(activeText);
                  setEditorMode('edit');
                }}
              >
                Edit
              </button>
              <button type="button" aria-pressed={editorMode === 'history'} onClick={() => setEditorMode('history')}>
                History ({activeArtifact.versions.length})
              </button>
            </div>

            <div className="m-art-actions">
              <button type="button" className="m-pill" onClick={() => void handleCopy()}>
                {copied ? 'Copied' : 'Copy Markdown'}
              </button>
              <button type="button" className="m-pill" onClick={handleExport}>
                Export .md
              </button>
            </div>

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
                    onChange={(e) => setEditText(e.target.value)}
                  />
                </div>
                <div className="m-art-field">
                  <label htmlFor="m-art-note">Version note</label>
                  <input
                    id="m-art-note"
                    type="text"
                    value={editNote}
                    onChange={(e) => setEditNote(e.target.value)}
                    placeholder="What changed?"
                  />
                </div>
                <div className="m-art-actions">
                  <button type="button" className="m-pill m-strong" onClick={handleSaveVersion}>
                    Save as v{activeArtifact.currentVersion + 1}
                  </button>
                  <button type="button" className="m-pill" onClick={() => setEditorMode('preview')}>
                    Cancel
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
                          onClick={() => setDiffVersion(diffVersion === ver.version ? null : ver.version)}
                        >
                          {diffVersion === ver.version ? 'Hide diff' : 'Diff vs current'}
                        </button>
                        <button type="button" className="m-pill m-strong" onClick={() => handleRestore(ver.version)}>
                          Restore as v{activeArtifact.currentVersion + 1}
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
