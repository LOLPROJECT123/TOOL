import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Icon } from '../shell/icons';
import { ICONS } from '../shell/iconPaths';
import { Sheet } from '../shell/Sheet';
import { getJson, messageOf, postJson } from '../shell/reach';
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
  const [viewerBusy, setViewerBusy] = useState(false);
  const [viewerError, setViewerError] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);

  const [createOpen, setCreateOpen] = useState(false);
  const [prompt, setPrompt] = useState('');
  const [aspect, setAspect] = useState<ImageAspect>('1:1');
  const [style, setStyle] = useState<ImageStyle>('minimal');
  const [createBusy, setCreateBusy] = useState(false);
  const [createError, setCreateError] = useState<string | null>(null);

  const mountedRef = useRef(true);
  const gallerySeqRef = useRef(0);
  const templatesSeqRef = useRef(0);
  const createGenRef = useRef(0);
  const viewerGenRef = useRef(0);
  const selectedIdRef = useRef<string | null>(selectedId);

  useEffect(() => {
    if (selectedIdRef.current !== selectedId) {
      viewerGenRef.current += 1;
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
  if (selectedKey !== prevSelectedKey) {
    setPrevSelectedKey(selectedKey);
    if (selected) {
      setEditPrompt(selected.prompt);
      setEditAspect((ASPECT_OPTIONS.includes(selected.aspect as ImageAspect) ? selected.aspect : '1:1') as ImageAspect);
      setEditStyle((STYLE_OPTIONS.includes(selected.style as ImageStyle) ? selected.style : 'minimal') as ImageStyle);
      setViewerError(null);
      setConfirmDelete(false);
    }
  }

  const [leftCol, rightCol] = useMemo(() => splitMasonry(images), [images]);

  function openCreateWith(nextPrompt = '', nextAspect: ImageAspect = '1:1', nextStyle: ImageStyle = 'minimal') {
    createGenRef.current += 1;
    setPrompt(nextPrompt);
    setAspect(nextAspect);
    setStyle(nextStyle);
    setCreateBusy(false);
    setCreateError(null);
    setCreateOpen(true);
  }

  function closeCreate() {
    createGenRef.current += 1;
    setCreateBusy(false);
    setCreateError(null);
    setCreateOpen(false);
  }

  function openViewer(id: string) {
    viewerGenRef.current += 1;
    setViewerBusy(false);
    setViewerError(null);
    setConfirmDelete(false);
    setSelectedId(id);
  }

  function closeViewer() {
    viewerGenRef.current += 1;
    setViewerBusy(false);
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
    setCreateBusy(true);
    setCreateError(null);
    try {
      const res = await getJson<{ image: ImageRecord }>(
        '/api/images/create',
        'Could not make pattern.',
        postJson({ prompt: prompt.trim(), aspect, style, backend: 'local' }),
      );
      if (!mountedRef.current) return;
      if (!isImageRecord(res?.image)) {
        if (createGenRef.current === gen) setCreateError('Could not make pattern.');
        return;
      }
      setImages((prev) => [res.image, ...prev]);
      if (createGenRef.current === gen) {
        setCreateOpen(false);
        setTab('yours');
        openViewer(res.image.id);
      }
    } catch (e) {
      if (!mountedRef.current) return;
      if (createGenRef.current === gen) setCreateError(messageOf(e, 'Could not make pattern.'));
    } finally {
      if (mountedRef.current && createGenRef.current === gen) {
        setCreateBusy(false);
      }
    }
  }

  async function handleEditSave() {
    if (!selected) return;
    const issue = validatePrompt(editPrompt);
    if (issue) {
      setViewerError(issue);
      return;
    }
    const targetId = selected.id;
    const gen = viewerGenRef.current;
    setViewerBusy(true);
    setViewerError(null);
    try {
      const res = await getJson<{ image: ImageRecord }>(
        `/api/images/${encodeURIComponent(targetId)}/edit`,
        'Could not save edit.',
        postJson({ prompt: editPrompt.trim(), aspect: editAspect, style: editStyle }),
      );
      if (!mountedRef.current) return;
      if (!isImageRecord(res?.image)) {
        if (viewerGenRef.current === gen && selectedIdRef.current === targetId) setViewerError('Could not save edit.');
        return;
      }
      setImages((prev) => [res.image, ...prev.filter((img) => img.id !== res.image.id)]);
    } catch (e) {
      if (!mountedRef.current) return;
      if (viewerGenRef.current === gen && selectedIdRef.current === targetId) {
        setViewerError(messageOf(e, 'Could not save edit.'));
      }
    } finally {
      if (mountedRef.current && viewerGenRef.current === gen && selectedIdRef.current === targetId) {
        setViewerBusy(false);
      }
    }
  }

  async function handleVariations() {
    if (!selected) return;
    const targetId = selected.id;
    const gen = viewerGenRef.current;
    setViewerBusy(true);
    setViewerError(null);
    try {
      const res = await getJson<{ variations: ImageRecord[] }>(
        `/api/images/${encodeURIComponent(targetId)}/variations`,
        'Could not make variations.',
        postJson({ count: 2 }),
      );
      if (!mountedRef.current) return;
      if (!res || !Array.isArray(res.variations) || !res.variations.every(isImageRecord)) {
        if (viewerGenRef.current === gen && selectedIdRef.current === targetId) {
          setViewerError('Could not make variations.');
        }
        return;
      }
      setImages((prev) => [...res.variations, ...prev]);
      if (res.variations[0] && viewerGenRef.current === gen && selectedIdRef.current === targetId) {
        openViewer(res.variations[0].id);
      }
    } catch (e) {
      if (!mountedRef.current) return;
      if (viewerGenRef.current === gen && selectedIdRef.current === targetId) {
        setViewerError(messageOf(e, 'Could not make variations.'));
      }
    } finally {
      if (mountedRef.current && viewerGenRef.current === gen && selectedIdRef.current === targetId) {
        setViewerBusy(false);
      }
    }
  }

  async function handleRegenerate() {
    if (!selected) return;
    const targetId = selected.id;
    const gen = viewerGenRef.current;
    setViewerBusy(true);
    setViewerError(null);
    try {
      const res = await getJson<{ image: ImageRecord }>(
        `/api/images/${encodeURIComponent(targetId)}/edit`,
        'Could not redraw pattern.',
        postJson({ prompt: selected.prompt, aspect: selected.aspect, style: selected.style }),
      );
      if (!mountedRef.current) return;
      if (!isImageRecord(res?.image)) {
        if (viewerGenRef.current === gen && selectedIdRef.current === targetId) {
          setViewerError('Could not redraw pattern.');
        }
        return;
      }
      setImages((prev) => [res.image, ...prev.filter((img) => img.id !== res.image.id)]);
    } catch (e) {
      if (!mountedRef.current) return;
      if (viewerGenRef.current === gen && selectedIdRef.current === targetId) {
        setViewerError(messageOf(e, 'Could not redraw pattern.'));
      }
    } finally {
      if (mountedRef.current && viewerGenRef.current === gen && selectedIdRef.current === targetId) {
        setViewerBusy(false);
      }
    }
  }

  async function handleDelete() {
    if (!selected) return;
    const targetId = selected.id;
    const gen = viewerGenRef.current;
    setViewerBusy(true);
    setViewerError(null);
    try {
      await getJson<{ deleted: boolean }>(
        `/api/images/${encodeURIComponent(targetId)}`,
        'Could not delete pattern.',
        { method: 'DELETE' },
      );
      if (!mountedRef.current) return;
      setImages((prev) => prev.filter((img) => img.id !== targetId));
      if (viewerGenRef.current === gen && selectedIdRef.current === targetId) {
        closeViewer();
      }
    } catch (e) {
      if (!mountedRef.current) return;
      if (viewerGenRef.current === gen && selectedIdRef.current === targetId) {
        setViewerError(messageOf(e, 'Could not delete pattern.'));
      }
    } finally {
      if (mountedRef.current && viewerGenRef.current === gen && selectedIdRef.current === targetId) {
        setViewerBusy(false);
      }
    }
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
            <span>Local starter patterns only. Offline-friendly — no hosted feed or external image URLs.</span>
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
                  onClick={() => openCreateWith(tpl.prompt, tpl.aspect, tpl.style)}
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

            {createError && <p className="m-problem" role="alert">{createError}</p>}

            <button
              type="button"
              className="m-pill m-strong"
              disabled={createBusy}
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

            {viewerError && <p className="m-problem" role="alert">{viewerError}</p>}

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
