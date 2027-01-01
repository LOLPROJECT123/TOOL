import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import { Icon } from '../shell/icons';
import { ICONS } from '../shell/iconPaths';
import { Sheet } from '../shell/Sheet';
import Sources from './Sources';
import { changeBoard, failuresFor, followDraft, getJson, listCheck, messageOf, postJson, shortName, statusText, stillRunning, type ListCheck } from '../shell/reach';
import {
  ASPECT_OPTIONS,
  NO_IMAGE_MODEL_NOTE,
  PATTERN_LABEL,
  STYLE_OPTIONS,
  formatImageBytes,
  splitMasonry,
  svgToDataUrl,
  validatePrompt,
  type ImageAspect,
  type ImageRecord,
  type ImageStyle,
  type ImagesResponse,
  type PromptTemplate,
  type TemplatesResponse,
} from './logic';

interface ScreenProps {
  itemId: string | null;
}

type ViewTab = 'yours' | 'discover';

const isImageRecord = (v: unknown): v is ImageRecord =>
  Boolean(
    v &&
      typeof v === 'object' &&
      typeof (v as ImageRecord).id === 'string' &&
      typeof (v as ImageRecord).svg === 'string',
  );

/** The words and choices of a pattern form. */
interface Words {
  prompt: string;
  aspect: ImageAspect;
  style: ImageStyle;
}

/** A pattern's words and shape, as sent and as listed. */
const patternContent = (p: { prompt: string; aspect: string; style: string }) =>
  JSON.stringify([p.prompt, p.aspect, p.style]);

async function readPatterns(readMs?: number): Promise<ImageRecord[]> {
  const data = await getJson<ImagesResponse>('/api/images', 'Could not read patterns.', undefined, readMs);
  if (!Array.isArray(data?.images) || !data.images.every(isImageRecord)) throw new Error('unreadable patterns');
  return data.images;
}

/** Variations are the new patterns made from this one. */
const variationsCheck = (name: string, id: string): ListCheck => ({
  content: id,
  read: async (readMs) => (await readPatterns(readMs)).map((image) => ({ id: image.id, content: image.parent_id ?? '' })),
  found: (count) =>
    count === 1 ? `A new variation of “${name}” is in the list now.` : `${count} new variations of “${name}” are in the list now.`,
  present: `Variations of “${name}” are already in the list.`,
  missing: `No variations of “${name}” are in the list. You can try again.`,
  unread: `Could not confirm that variations of “${name}” were made. Check the list before you try again.`,
  ask: `Make them anyway? The list could not be read, so there may be variations of “${name}” already. Press the button again to send it.`,
});

// Changes in flight and failed, by pattern ('new' is the one being made).
// It lives as long as the page, not the screen.
const board = changeBoard<Words>();

export default function ImagesScreen({ itemId }: ScreenProps) {
  const [tab, setTab] = useState<ViewTab>('yours');
  const [images, setImages] = useState<ImageRecord[]>([]);
  const [templates, setTemplates] = useState<PromptTemplate[]>([]);
  const [loading, setLoading] = useState<boolean>(true);
  const [error, setError] = useState<string | null>(null);
  const [templatesError, setTemplatesError] = useState<string | null>(null);

  const [selectedId, setSelectedId] = useState<string | null>(itemId);
  const [editPrompt, setEditPrompt] = useState('');
  const [editAspect, setEditAspect] = useState<ImageAspect>('1:1');
  const [editStyle, setEditStyle] = useState<ImageStyle>('minimal');
  const [viewerError, setViewerError] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);

  const [createOpen, setCreateOpen] = useState(false);
  const [prompt, setPrompt] = useState('');
  const [aspect, setAspect] = useState<ImageAspect>('1:1');
  const [style, setStyle] = useState<ImageStyle>('minimal');
  const [createError, setCreateError] = useState<string | null>(null);

  const changes = useSyncExternalStore(board.subscribe, board.get);
  const createChange = changes.running.new;
  const createBusy = createChange !== undefined && !createChange.left;

  const mountedRef = useRef(true);
  const gallerySeqRef = useRef(0);
  const templatesSeqRef = useRef(0);
  const createGenRef = useRef(0);
  const viewerGenRef = useRef(0);
  const selectedIdRef = useRef<string | null>(selectedId);

  useEffect(() => {
    const before = selectedIdRef.current;
    if (before !== selectedId) {
      viewerGenRef.current += 1;
      if (before) board.leave(before);
    }
    selectedIdRef.current = selectedId;
  }, [selectedId]);

  const loadGallery = useCallback(async () => {
    const seq = gallerySeqRef.current + 1;
    gallerySeqRef.current = seq;
    setLoading(true);
    setError(null);
    try {
      const data = await getJson<ImagesResponse>('/api/images', 'Could not read patterns.');
      if (seq !== gallerySeqRef.current || !mountedRef.current) return;
      if (!data || !Array.isArray(data.images) || !data.images.every(isImageRecord)) {
        setError('Could not read patterns.');
        return;
      }
      setImages(data.images);
    } catch (e) {
      if (seq !== gallerySeqRef.current || !mountedRef.current) return;
      setError(messageOf(e, 'Could not read patterns.'));
    } finally {
      if (seq === gallerySeqRef.current && mountedRef.current) {
        setLoading(false);
      }
    }
  }, []);

  const loadTemplates = useCallback(async () => {
    const seq = templatesSeqRef.current + 1;
    templatesSeqRef.current = seq;
    setTemplatesError(null);
    try {
      const data = await getJson<TemplatesResponse>('/api/images/templates', 'Could not read starter words.');
      if (seq !== templatesSeqRef.current || !mountedRef.current) return;
      if (!data || !Array.isArray(data.templates)) {
        setTemplatesError('Could not read starter words.');
        return;
      }
      setTemplates(data.templates);
    } catch (e) {
      if (seq !== templatesSeqRef.current || !mountedRef.current) return;
      setTemplatesError(messageOf(e, 'Could not read starter words.'));
    }
  }, []);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      gallerySeqRef.current += 1;
      templatesSeqRef.current += 1;
    };
  }, []);

  useEffect(() => {
    let cancelled = false;
    void Promise.resolve().then(() => {
      if (cancelled || !mountedRef.current) return;
      void loadGallery();
      void loadTemplates();
    });
    return () => {
      cancelled = true;
    };
  }, [loadGallery, loadTemplates]);

  useEffect(() => {
    const unwatch = board.watch(() => void loadGallery());
    return () => {
      unwatch();
      board.leaveScreen();
    };
  }, [loadGallery]);

  const [prevItemId, setPrevItemId] = useState<string | null>(itemId);
  if (itemId !== prevItemId) {
    setPrevItemId(itemId);
    if (itemId) setSelectedId(itemId);
  }

  const selected = useMemo(
    () => images.find((img) => img.id === selectedId) ?? null,
    [images, selectedId],
  );

  const selectedKey = selected ? `${selected.id}:${selected.version}` : null;
  const [prevSelectedKey, setPrevSelectedKey] = useState<string | null>(null);
  // What the edit fields were filled with, so later typing is told apart.
  const [filled, setFilled] = useState<{ id: string; prompt: string; aspect: ImageAspect; style: ImageStyle } | null>(null);
  // The viewer shows kept words, so closing it gives them up like other unsaved words.
  const [fromKept, setFromKept] = useState(false);
  const createFromKeptRef = useRef(false);
  if (selectedKey !== prevSelectedKey) {
    setPrevSelectedKey(selectedKey);
    if (selected) {
      const saved = {
        id: selected.id,
        prompt: selected.prompt,
        aspect: (ASPECT_OPTIONS.includes(selected.aspect as ImageAspect) ? selected.aspect : '1:1') as ImageAspect,
        style: (STYLE_OPTIONS.includes(selected.style as ImageStyle) ? selected.style : 'minimal') as ImageStyle,
      };
      const typed = { id: selected.id, prompt: editPrompt, aspect: editAspect, style: editStyle };
      // A newly opened viewer gets the words kept from a failed save.
      const next =
        filled?.id === selected.id ? followDraft(typed, filled, saved) : { ...saved, ...board.draft(selected.id) };
      if (filled?.id !== selected.id) setFromKept(board.draft(selected.id) !== undefined);
      setFilled(saved);
      setEditPrompt(next.prompt);
      setEditAspect(next.aspect);
      setEditStyle(next.style);
      setViewerError(null);
      setConfirmDelete(false);
    } else {
      setFilled(null);
    }
  }
  const viewerChange = selected ? changes.running[selected.id] : undefined;
  const viewerBusy = viewerChange !== undefined;

  const [leftCol, rightCol] = useMemo(() => splitMasonry(images), [images]);

  function openCreateWith(starter?: Words) {
    createGenRef.current += 1;
    board.seen('new');
    const kept = starter ? undefined : board.draft('new');
    createFromKeptRef.current = kept !== undefined;
    const next: Words = starter ?? kept ?? { prompt: '', aspect: '1:1', style: 'minimal' };
    setPrompt(next.prompt);
    setAspect(next.aspect);
    setStyle(next.style);
    setCreateError(null);
    setCreateOpen(true);
  }

  function closeCreate() {
    createGenRef.current += 1;
    board.leave('new');
    if (createFromKeptRef.current) board.forget('new');
    setCreateError(null);
    setCreateOpen(false);
  }

  function openViewer(id: string) {
    viewerGenRef.current += 1;
    setViewerError(null);
    setConfirmDelete(false);
    setSelectedId(id);
  }

  function closeViewer() {
    viewerGenRef.current += 1;
    if (fromKept && selectedId) board.forget(selectedId);
    setViewerError(null);
    setConfirmDelete(false);
    setSelectedId(null);
  }

  async function handleCreate() {
    const promptIssue = validatePrompt(prompt);
    if (promptIssue) {
      setCreateError(promptIssue);
      return;
    }
    const gen = createGenRef.current;
    setCreateError(null);
    const name = shortName(prompt);
    const failed = `Could not make pattern "${name}"`;
    await board.run(
      'new',
      {
        running: stillRunning('making', name),
        failed,
        action: 'create',
        same: prompt.trim(),
        check: listCheck(name, 'the list', patternContent({ prompt: prompt.trim(), aspect, style }), async (readMs) =>
          (await readPatterns(readMs)).map((image) => ({ id: image.id, content: patternContent(image) })),
        ),
        lost: () => {
          if (createGenRef.current === gen) setCreateOpen(false);
        },
      },
      async () => {
        const res = await getJson<{ image: ImageRecord }>(
          '/api/images/create',
          failed,
          postJson({ prompt: prompt.trim(), aspect, style, backend: 'local' }),
        );
        if (!isImageRecord(res?.image)) throw new Error('unreadable pattern');
        setImages((prev) => [res.image, ...prev]);
        // Read again: a list asked for earlier and answered later would drop it.
        void loadGallery();
        if (createGenRef.current === gen) {
          setCreateOpen(false);
          setTab('yours');
          openViewer(res.image.id);
        }
      },
      () => (createGenRef.current === gen ? setCreateError : null),
      { prompt, aspect, style },
    );
  }

  /** One change of a saved pattern. A failure after closing names it on the page. */
  async function changePattern(
    target: ImageRecord,
    doing: string,
    what: string,
    send: (failed: string, here: () => boolean) => Promise<void>,
    words?: Words,
    /** For a change that makes new patterns: how to find them after a lost answer. */
    check?: (name: string, id: string) => ListCheck,
  ) {
    const gen = viewerGenRef.current;
    const here = () => viewerGenRef.current === gen && selectedIdRef.current === target.id;
    const name = shortName(target.prompt);
    const failed = `Could not ${what} "${name}"`;
    setViewerError(null);
    await board.run(
      target.id,
      { running: stillRunning(doing, name), failed, action: what, check: check?.(name, target.id) },
      () => send(failed, here),
      () => (here() ? setViewerError : null),
      words,
    );
  }

  async function handleEditSave() {
    if (!selected) return;
    const issue = validatePrompt(editPrompt);
    if (issue) {
      setViewerError(issue);
      return;
    }
    const target = selected;
    await changePattern(target, 'saving', 'save', async (failed) => {
      const res = await getJson<{ image: ImageRecord }>(
        `/api/images/${encodeURIComponent(target.id)}/edit`,
        failed,
        postJson({ prompt: editPrompt.trim(), aspect: editAspect, style: editStyle }),
      );
      if (!isImageRecord(res?.image)) throw new Error('unreadable pattern');
      setImages((prev) => [res.image, ...prev.filter((img) => img.id !== res.image.id)]);
    }, { prompt: editPrompt, aspect: editAspect, style: editStyle });
  }

  async function handleVariations() {
    if (!selected) return;
    const target = selected;
    await changePattern(target, 'making variations of', 'make variations of', async (failed, here) => {
      const res = await getJson<{ variations: ImageRecord[] }>(
        `/api/images/${encodeURIComponent(target.id)}/variations`,
        failed,
        postJson({ count: 2 }),
      );
      if (!Array.isArray(res?.variations) || !res.variations.every(isImageRecord)) {
        throw new Error('unreadable patterns');
      }
      setImages((prev) => [...res.variations, ...prev]);
      if (res.variations[0] && here()) openViewer(res.variations[0].id);
    }, undefined, variationsCheck);
  }

  async function handleRegenerate() {
    if (!selected) return;
    const target = selected;
    await changePattern(target, 'redrawing', 'redraw', async (failed) => {
      const res = await getJson<{ image: ImageRecord }>(
        `/api/images/${encodeURIComponent(target.id)}/edit`,
        failed,
        postJson({ prompt: target.prompt, aspect: target.aspect, style: target.style }),
      );
      if (!isImageRecord(res?.image)) throw new Error('unreadable pattern');
      setImages((prev) => [res.image, ...prev.filter((img) => img.id !== res.image.id)]);
    });
  }

  async function handleDelete() {
    if (!selected) return;
    const target = selected;
    await changePattern(target, 'deleting', 'delete', async (failed, here) => {
      await getJson<{ deleted: boolean }>(`/api/images/${encodeURIComponent(target.id)}`, failed, {
        method: 'DELETE',
      });
      setImages((prev) => prev.filter((img) => img.id !== target.id));
      if (here()) closeViewer();
    });
  }

  const renderCard = (img: ImageRecord) => (
    <button
      key={img.id}
      type="button"
      onClick={() => openViewer(img.id)}
      style={{
        display: 'flex',
        flexDirection: 'column',
        width: '100%',
        padding: 0,
        border: '1px solid var(--border)',
        borderRadius: '1rem',
        background: 'var(--bg-surface)',
        overflow: 'hidden',
        textAlign: 'left',
        marginBottom: '0.625rem',
      }}
    >
      <img
        src={svgToDataUrl(img.svg)}
        alt={`${PATTERN_LABEL}: ${img.prompt}`}
        style={{ display: 'block', width: '100%', height: 'auto' }}
      />
      <div style={{ padding: '0.5rem 0.625rem', width: '100%' }}>
        <div
          style={{
            fontSize: '0.875rem',
            color: 'var(--text-primary)',
            overflowWrap: 'anywhere',
          }}
        >
          {img.prompt}
        </div>
        <div className="m-meta" style={{ marginTop: '0.25rem' }}>
          <span>{PATTERN_LABEL}</span>
          <span>·</span>
          <span>{img.aspect}</span>
        </div>
      </div>
    </button>
  );

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: '0.75rem', paddingBottom: '1rem' }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: '0.5rem', flexWrap: 'wrap' }}>
        <div
          className="m-switch"
          role="group"
          aria-label="Pattern views"
          style={{ margin: 0, flexWrap: 'wrap', maxWidth: '100%' }}
        >
          <button
            type="button"
            aria-pressed={tab === 'yours'}
            onClick={() => setTab('yours')}
          >
            Yours
          </button>
          <button
            type="button"
            aria-pressed={tab === 'discover'}
            onClick={() => setTab('discover')}
          >
            Discover
          </button>
        </div>
        <button
          type="button"
          className="m-pill m-strong"
          onClick={() => openCreateWith()}
          style={{ marginLeft: 'auto', maxWidth: '100%' }}
        >
          <Icon path={ICONS.new} size={18} />
          <span>Make a pattern</span>
        </button>
      </div>

      {/* Always here, so that a screen reader hears its words change. */}
      <p className="m-note" role="status" style={{ minHeight: 0, margin: 0, overflowWrap: 'anywhere' }}>
        {statusText(changes)}
      </p>
      {Object.entries(changes.failed).map(([key, text]) => (
        <div key={key} className="m-strip">
          <span className="m-problem" role={board.role(key)}>{text}</span>
          <button type="button" className="m-pill" aria-label={`Dismiss: ${text}`} onClick={() => board.dismiss(key)}>
            Dismiss
          </button>
        </div>
      ))}

      {tab === 'yours' && (
        <>
          {error && (
            <div className="m-strip" role="alert">
              <span className="m-problem">{error}</span>
              <button type="button" className="m-pill" onClick={() => void loadGallery()}>
                Retry
              </button>
            </div>
          )}
          {loading && !error && <p className="m-note">Loading local patterns…</p>}
          {!loading && !error && images.length === 0 && (
            <div className="m-center" style={{ padding: '2rem 1rem', gap: '0.75rem' }}>
              <p>No patterns yet.</p>
              <p className="m-note" style={{ fontSize: '0.875rem' }}>
                {NO_IMAGE_MODEL_NOTE}
              </p>
              <button type="button" className="m-pill m-strong" onClick={() => openCreateWith()}>
                Make a pattern
              </button>
            </div>
          )}
          {images.length > 0 && (
            <div
              style={{
                display: 'grid',
                gridTemplateColumns: 'repeat(2, minmax(0, 1fr))',
                gap: '0.625rem',
                alignItems: 'start',
              }}
            >
              <div>{leftCol.map(renderCard)}</div>
              <div>{rightCol.map(renderCard)}</div>
            </div>
          )}
        </>
      )}

      {tab === 'discover' && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: '0.75rem' }}>
          <div className="m-strip" style={{ fontSize: '0.875rem', color: 'var(--text-secondary)' }}>
            <span>Starter patterns made for TOOL, and pictures from folders you add. No hosted feed or external image URLs.</span>
          </div>
          {templatesError && (
            <div className="m-strip" role="alert">
              <span className="m-problem">{templatesError}</span>
              <button type="button" className="m-pill" onClick={() => void loadTemplates()}>
                Retry
              </button>
            </div>
          )}
          <ul className="m-rows" style={{ display: 'flex', flexDirection: 'column', gap: '0.5rem' }}>
            {templates.map((tpl) => (
              <li key={tpl.id}>
                <button
                  type="button"
                  className="m-row"
                  style={{ border: '1px solid var(--border)', background: 'var(--bg-surface)' }}
                  onClick={() => openCreateWith({ prompt: tpl.prompt, aspect: tpl.aspect, style: tpl.style })}
                >
                  <div style={{ display: 'flex', flexDirection: 'column', gap: '0.25rem', minWidth: 0, flex: 1 }}>
                    <strong style={{ fontSize: '0.95rem' }}>{tpl.title}</strong>
                    <span style={{ fontSize: '0.875rem', color: 'var(--text-secondary)' }}>{tpl.prompt}</span>
                    <small>{tpl.aspect} · {tpl.style} · {tpl.source}</small>
                  </div>
                </button>
              </li>
            ))}
          </ul>
          <Sources />
        </div>
      )}

      {createOpen && (
        <Sheet title="Make a pattern" onClose={closeCreate}>
          <div className="m-scroll" style={{ display: 'flex', flexDirection: 'column', gap: '0.75rem' }}>
            <div className="m-strip" style={{ fontSize: '0.875rem', color: 'var(--text-secondary)' }}>
              <span>{NO_IMAGE_MODEL_NOTE}</span>
            </div>

            <label style={{ display: 'flex', flexDirection: 'column', gap: '0.25rem' }}>
              <span className="m-meta">Words on the pattern</span>
              <textarea
                rows={3}
                value={prompt}
                onChange={(e) => setPrompt(e.target.value)}
                placeholder="Type a short label or note…"
                style={{
                  width: '100%',
                  border: '1px solid var(--border)',
                  borderRadius: '0.75rem',
                  background: 'var(--bg-surface-subtle)',
                  padding: '0.625rem 0.75rem',
                  color: 'var(--text-primary)',
                }}
              />
            </label>

            <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(min(8rem, 100%), 1fr))', gap: '0.5rem' }}>
              <label style={{ display: 'flex', flexDirection: 'column', gap: '0.25rem', minWidth: 0 }}>
                <span className="m-meta">Shape</span>
                <select
                  value={aspect}
                  onChange={(e) => setAspect(e.target.value as ImageAspect)}
                  style={{
                    width: '100%',
                    minWidth: 0,
                    border: '1px solid var(--border)',
                    borderRadius: '0.75rem',
                    background: 'var(--bg-surface-subtle)',
                    padding: '0 0.75rem',
                    color: 'var(--text-primary)',
                  }}
                >
                  {ASPECT_OPTIONS.map((opt) => (
                    <option key={opt} value={opt}>{opt}</option>
                  ))}
                </select>
              </label>

              <label style={{ display: 'flex', flexDirection: 'column', gap: '0.25rem', minWidth: 0 }}>
                <span className="m-meta">Style</span>
                <select
                  value={style}
                  onChange={(e) => setStyle(e.target.value as ImageStyle)}
                  style={{
                    width: '100%',
                    minWidth: 0,
                    border: '1px solid var(--border)',
                    borderRadius: '0.75rem',
                    background: 'var(--bg-surface-subtle)',
                    padding: '0 0.75rem',
                    color: 'var(--text-primary)',
                  }}
                >
                  {STYLE_OPTIONS.map((opt) => (
                    <option key={opt} value={opt}>{opt}</option>
                  ))}
                </select>
              </label>
            </div>

            <p className={createError ? 'm-problem' : 'm-hidden'} role="alert">{createError}</p>
            {failuresFor(changes, 'new').map(([key, text]) => (
              <p key={key} className="m-problem" role={board.role(key)}>{text}</p>
            ))}
            <p className="m-note" role="status" style={{ minHeight: 0, margin: 0, overflowWrap: 'anywhere' }}>
              {createChange?.left ? createChange.text : ''}
            </p>

            <button
              type="button"
              className="m-pill m-strong"
              disabled={createChange !== undefined}
              onClick={() => void handleCreate()}
              style={{ justifyContent: 'center', width: '100%' }}
            >
              {createBusy ? 'Drawing…' : 'Make a pattern'}
            </button>
          </div>
        </Sheet>
      )}

      {selected && (
        <Sheet title="Pattern" onClose={closeViewer}>
          <div className="m-scroll" style={{ display: 'flex', flexDirection: 'column', gap: '0.75rem' }}>
            <img
              src={svgToDataUrl(selected.svg)}
              alt={`${PATTERN_LABEL}: ${selected.prompt}`}
              style={{
                display: 'block',
                width: '100%',
                borderRadius: '0.75rem',
                border: '1px solid var(--border)',
              }}
            />

            <div className="m-meta">
              <span>{PATTERN_LABEL}</span>
              <span>·</span>
              <span>{selected.aspect}</span>
              <span>·</span>
              <span>{selected.style}</span>
              <span>·</span>
              <span>v{selected.version}</span>
              <span>·</span>
              <span>{formatImageBytes(selected.bytes)}</span>
            </div>

            <label style={{ display: 'flex', flexDirection: 'column', gap: '0.25rem' }}>
              <span className="m-meta">Edit words</span>
              <textarea
                rows={2}
                value={editPrompt}
                onChange={(e) => setEditPrompt(e.target.value)}
                style={{
                  width: '100%',
                  border: '1px solid var(--border)',
                  borderRadius: '0.75rem',
                  background: 'var(--bg-surface-subtle)',
                  padding: '0.625rem 0.75rem',
                  color: 'var(--text-primary)',
                }}
              />
            </label>

            <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(min(8rem, 100%), 1fr))', gap: '0.5rem' }}>
              <select
                aria-label="Edit shape"
                value={editAspect}
                onChange={(e) => setEditAspect(e.target.value as ImageAspect)}
                style={{
                  width: '100%',
                  minWidth: 0,
                  border: '1px solid var(--border)',
                  borderRadius: '0.75rem',
                  background: 'var(--bg-surface-subtle)',
                  padding: '0 0.75rem',
                  color: 'var(--text-primary)',
                }}
              >
                {ASPECT_OPTIONS.map((opt) => (
                  <option key={opt} value={opt}>{opt}</option>
                ))}
              </select>
              <select
                aria-label="Edit style"
                value={editStyle}
                onChange={(e) => setEditStyle(e.target.value as ImageStyle)}
                style={{
                  width: '100%',
                  minWidth: 0,
                  border: '1px solid var(--border)',
                  borderRadius: '0.75rem',
                  background: 'var(--bg-surface-subtle)',
                  padding: '0 0.75rem',
                  color: 'var(--text-primary)',
                }}
              >
                {STYLE_OPTIONS.map((opt) => (
                  <option key={opt} value={opt}>{opt}</option>
                ))}
              </select>
            </div>

            <p className={viewerError ? 'm-problem' : 'm-hidden'} role="alert">{viewerError}</p>
            {failuresFor(changes, selected.id).map(([key, text]) => (
              <p key={key} className="m-problem" role={board.role(key)}>{text}</p>
            ))}
            <p className="m-note" role="status" style={{ minHeight: 0, margin: 0, overflowWrap: 'anywhere' }}>
              {viewerChange?.left ? viewerChange.text : ''}
            </p>

            <div style={{ display: 'flex', flexWrap: 'wrap', gap: '0.5rem' }}>
              <button
                type="button"
                className="m-pill m-strong"
                disabled={viewerBusy}
                onClick={() => void handleEditSave()}
              >
                Save edit
              </button>
              <button
                type="button"
                className="m-pill"
                disabled={viewerBusy}
                onClick={() => void handleRegenerate()}
              >
                Redraw
              </button>
              <button
                type="button"
                className="m-pill"
                disabled={viewerBusy}
                onClick={() => void handleVariations()}
              >
                Variations (2)
              </button>
              {!confirmDelete ? (
                <button
                  type="button"
                  className="m-pill"
                  disabled={viewerBusy}
                  onClick={() => setConfirmDelete(true)}
                  style={{ color: 'var(--danger-text)', marginLeft: 'auto' }}
                >
                  Delete
                </button>
              ) : (
                <div style={{ display: 'flex', gap: '0.375rem', flexWrap: 'wrap', marginLeft: 'auto' }}>
                  <button
                    type="button"
                    className="m-pill"
                    disabled={viewerBusy}
                    onClick={() => setConfirmDelete(false)}
                  >
                    Cancel
                  </button>
                  <button
                    type="button"
                    className="m-pill"
                    disabled={viewerBusy}
                    onClick={() => void handleDelete()}
                    style={{ color: 'var(--danger-text)', fontWeight: 600 }}
                  >
                    Confirm delete
                  </button>
                </div>
              )}
            </div>
          </div>
        </Sheet>
      )}
    </div>
  );
}
