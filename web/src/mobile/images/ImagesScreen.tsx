import { useCallback, useEffect, useMemo, useState } from 'react';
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

  const loadGallery = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const data = await getJson<ImagesResponse>('/api/images', 'Could not read patterns.');
      setImages(data.images);
    } catch (e) {
      setError(messageOf(e, 'Could not read patterns.'));
    } finally {
      setLoading(false);
    }
  }, []);

  const loadTemplates = useCallback(async () => {
    setTemplatesError(null);
    try {
      const data = await getJson<TemplatesResponse>('/api/images/templates', 'Could not read starter words.');
      setTemplates(data.templates);
    } catch (e) {
      setTemplatesError(messageOf(e, 'Could not read starter words.'));
    }
  }, []);

  useEffect(() => {
    void loadGallery();
    void loadTemplates();
  }, [loadGallery, loadTemplates]);

  useEffect(() => {
    if (itemId) setSelectedId(itemId);
  }, [itemId]);

  const selected = useMemo(
    () => images.find((img) => img.id === selectedId) ?? null,
    [images, selectedId],
  );

  useEffect(() => {
    if (selected) {
      setEditPrompt(selected.prompt);
      setEditAspect((ASPECT_OPTIONS.includes(selected.aspect as ImageAspect) ? selected.aspect : '1:1') as ImageAspect);
      setEditStyle((STYLE_OPTIONS.includes(selected.style as ImageStyle) ? selected.style : 'minimal') as ImageStyle);
      setViewerError(null);
      setConfirmDelete(false);
    }
  }, [selected]);

  const [leftCol, rightCol] = useMemo(() => splitMasonry(images), [images]);

  function openCreateWith(nextPrompt = '', nextAspect: ImageAspect = '1:1', nextStyle: ImageStyle = 'minimal') {
    setPrompt(nextPrompt);
    setAspect(nextAspect);
    setStyle(nextStyle);
    setCreateError(null);
    setCreateOpen(true);
  }

  async function handleCreate() {
    const promptIssue = validatePrompt(prompt);
    if (promptIssue) {
      setCreateError(promptIssue);
      return;
    }
    setCreateBusy(true);
    setCreateError(null);
    try {
      const res = await getJson<{ image: ImageRecord }>(
        '/api/images/create',
        'Could not make pattern.',
        postJson({ prompt: prompt.trim(), aspect, style, backend: 'local' }),
      );
      setImages((prev) => [res.image, ...prev]);
      setCreateOpen(false);
      setTab('yours');
      setSelectedId(res.image.id);
    } catch (e) {
      setCreateError(messageOf(e, 'Could not make pattern.'));
    } finally {
      setCreateBusy(false);
    }
  }

  async function handleEditSave() {
    if (!selected) return;
    const issue = validatePrompt(editPrompt);
    if (issue) {
      setViewerError(issue);
      return;
    }
    setViewerBusy(true);
    setViewerError(null);
    try {
      const res = await getJson<{ image: ImageRecord }>(
        `/api/images/${encodeURIComponent(selected.id)}/edit`,
        'Could not save edit.',
        postJson({ prompt: editPrompt.trim(), aspect: editAspect, style: editStyle }),
      );
      setImages((prev) => [res.image, ...prev.filter((img) => img.id !== res.image.id)]);
    } catch (e) {
      setViewerError(messageOf(e, 'Could not save edit.'));
    } finally {
      setViewerBusy(false);
    }
  }

  async function handleVariations() {
    if (!selected) return;
    setViewerBusy(true);
    setViewerError(null);
    try {
      const res = await getJson<{ variations: ImageRecord[] }>(
        `/api/images/${encodeURIComponent(selected.id)}/variations`,
        'Could not make variations.',
        postJson({ count: 2 }),
      );
      setImages((prev) => [...res.variations, ...prev]);
      if (res.variations[0]) setSelectedId(res.variations[0].id);
    } catch (e) {
      setViewerError(messageOf(e, 'Could not make variations.'));
    } finally {
      setViewerBusy(false);
    }
  }

  async function handleRegenerate() {
    if (!selected) return;
    setViewerBusy(true);
    setViewerError(null);
    try {
      const res = await getJson<{ image: ImageRecord }>(
        `/api/images/${encodeURIComponent(selected.id)}/edit`,
        'Could not redraw pattern.',
        postJson({ prompt: selected.prompt, aspect: selected.aspect, style: selected.style }),
      );
      setImages((prev) => [res.image, ...prev.filter((img) => img.id !== res.image.id)]);
    } catch (e) {
      setViewerError(messageOf(e, 'Could not redraw pattern.'));
    } finally {
      setViewerBusy(false);
    }
  }

  async function handleDelete() {
    if (!selected) return;
    setViewerBusy(true);
    setViewerError(null);
    try {
      await getJson<{ deleted: boolean }>(
        `/api/images/${encodeURIComponent(selected.id)}`,
        'Could not delete pattern.',
        { method: 'DELETE' },
      );
      setImages((prev) => prev.filter((img) => img.id !== selected.id));
      setSelectedId(null);
      setConfirmDelete(false);
    } catch (e) {
      setViewerError(messageOf(e, 'Could not delete pattern.'));
    } finally {
      setViewerBusy(false);
    }
  }

  const renderCard = (img: ImageRecord) => (
    <button
      key={img.id}
      type="button"
      onClick={() => setSelectedId(img.id)}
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
            overflow: 'hidden',
            textOverflow: 'ellipsis',
            whiteSpace: 'nowrap',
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
          {templatesError && <p className="m-problem">{templatesError}</p>}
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
        <Sheet title="Make a pattern" onClose={() => setCreateOpen(false)}>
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

            <div style={{ display: 'grid', gridTemplateColumns: 'repeat(2, minmax(0, 1fr))', gap: '0.5rem' }}>
              <label style={{ display: 'flex', flexDirection: 'column', gap: '0.25rem' }}>
                <span className="m-meta">Shape</span>
                <select
                  value={aspect}
                  onChange={(e) => setAspect(e.target.value as ImageAspect)}
                  style={{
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

              <label style={{ display: 'flex', flexDirection: 'column', gap: '0.25rem' }}>
                <span className="m-meta">Style</span>
                <select
                  value={style}
                  onChange={(e) => setStyle(e.target.value as ImageStyle)}
                  style={{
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

            {createError && <p className="m-problem">{createError}</p>}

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
        <Sheet title="Pattern" onClose={() => setSelectedId(null)}>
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

            <div style={{ display: 'grid', gridTemplateColumns: 'repeat(2, minmax(0, 1fr))', gap: '0.5rem' }}>
              <select
                aria-label="Edit shape"
                value={editAspect}
                onChange={(e) => setEditAspect(e.target.value as ImageAspect)}
                style={{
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

            {viewerError && <p className="m-problem">{viewerError}</p>}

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
