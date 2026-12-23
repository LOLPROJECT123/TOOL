import { useCallback, useEffect, useMemo, useState } from 'react';
import { Icon } from '../shell/icons';
import { ICONS } from '../shell/iconPaths';
import { Sheet } from '../shell/Sheet';
import { getJson, messageOf, postJson } from '../shell/reach';
import {
  ASPECT_OPTIONS,
  BACKEND_OPTIONS,
  STYLE_OPTIONS,
  backendNotice,
  costLabelFor,
  formatImageBytes,
  splitMasonry,
  svgToDataUrl,
  validatePrompt,
  type ImageAspect,
  type ImageBackend,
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
  const [localOnly, setLocalOnly] = useState<boolean>(true);
  const [loading, setLoading] = useState<boolean>(true);
  const [error, setError] = useState<string | null>(null);
  const [templatesError, setTemplatesError] = useState<string | null>(null);

  const [selectedId, setSelectedId] = useState<string | null>(itemId);
  const [editPrompt, setEditPrompt] = useState('');
  const [editAspect, setEditAspect] = useState<ImageAspect>('1:1');
  const [editStyle, setEditStyle] = useState<ImageStyle>('minimal');
  const [viewerBusy, setViewerBusy] = useState(false);
  const [viewerError, setViewerError] = useState<string | null>(null);

  const [createOpen, setCreateOpen] = useState(false);
  const [prompt, setPrompt] = useState('');
  const [aspect, setAspect] = useState<ImageAspect>('1:1');
  const [style, setStyle] = useState<ImageStyle>('minimal');
  const [backend, setBackend] = useState<ImageBackend>('local');
  const [createBusy, setCreateBusy] = useState(false);
  const [createError, setCreateError] = useState<string | null>(null);

  const loadGallery = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const data = await getJson<ImagesResponse>('/api/images', 'Could not read images.');
      setImages(data.images);
      setLocalOnly(Boolean(data.local_only));
    } catch (e) {
      setError(messageOf(e, 'Could not read images.'));
    } finally {
      setLoading(false);
    }
  }, []);

  const loadTemplates = useCallback(async () => {
    setTemplatesError(null);
    try {
      const data = await getJson<TemplatesResponse>('/api/images/templates', 'Could not read prompt templates.');
      setTemplates(data.templates);
    } catch (e) {
      setTemplatesError(messageOf(e, 'Could not read prompt templates.'));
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
    }
  }, [selected]);

  const [leftCol, rightCol] = useMemo(() => splitMasonry(images), [images]);
  const activeBackendNotice = backendNotice(backend, localOnly);

  function openCreateWith(nextPrompt = '', nextAspect: ImageAspect = '1:1', nextStyle: ImageStyle = 'minimal') {
    setPrompt(nextPrompt);
    setAspect(nextAspect);
    setStyle(nextStyle);
    setBackend('local');
    setCreateError(null);
    setCreateOpen(true);
  }

  async function handleCreate() {
    const promptIssue = validatePrompt(prompt);
    if (promptIssue) {
      setCreateError(promptIssue);
      return;
    }
    if (backend !== 'local') {
      setCreateError(backendNotice(backend, localOnly) ?? 'This backend is not available.');
      return;
    }
    setCreateBusy(true);
    setCreateError(null);
    try {
      const res = await getJson<{ image: ImageRecord }>(
        '/api/images/create',
        'Could not create image.',
        postJson({ prompt: prompt.trim(), aspect, style, backend }),
      );
      setImages((prev) => [res.image, ...prev]);
      setCreateOpen(false);
      setTab('yours');
      setSelectedId(res.image.id);
    } catch (e) {
      setCreateError(messageOf(e, 'Could not create image.'));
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
        'Could not create variations.',
        postJson({ count: 2 }),
      );
      setImages((prev) => [...res.variations, ...prev]);
      if (res.variations[0]) setSelectedId(res.variations[0].id);
    } catch (e) {
      setViewerError(messageOf(e, 'Could not create variations.'));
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
        'Could not regenerate image.',
        postJson({ prompt: selected.prompt, aspect: selected.aspect, style: selected.style }),
      );
      setImages((prev) => [res.image, ...prev.filter((img) => img.id !== res.image.id)]);
    } catch (e) {
      setViewerError(messageOf(e, 'Could not regenerate image.'));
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
        'Could not delete image.',
        { method: 'DELETE' },
      );
      setImages((prev) => prev.filter((img) => img.id !== selected.id));
      setSelectedId(null);
    } catch (e) {
      setViewerError(messageOf(e, 'Could not delete image.'));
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
        alt={img.prompt}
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
          <span>{img.aspect}</span>
          <span>·</span>
          <span>{img.cost_label}</span>
        </div>
      </div>
    </button>
  );

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: '0.75rem', paddingBottom: '1rem' }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: '0.5rem', flexWrap: 'wrap' }}>
        <div className="m-switch" role="group" aria-label="Image views" style={{ margin: 0 }}>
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
          style={{ marginLeft: 'auto' }}
        >
          <Icon path={ICONS.new} size={18} />
          <span>Create</span>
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
          {loading && !error && <p className="m-note">Loading local gallery…</p>}
          {!loading && !error && images.length === 0 && (
            <div className="m-center" style={{ padding: '2rem 1rem', gap: '0.75rem' }}>
              <p>No local images yet.</p>
              <p className="m-note" style={{ fontSize: '0.875rem' }}>
                Create a local canvas offline ($0.00) or start from a template in Discover.
              </p>
              <button type="button" className="m-pill m-strong" onClick={() => openCreateWith()}>
                Create image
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
            <span>Local starter prompts only. Offline-friendly — no hosted feed or external image URLs.</span>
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
                    <small>{tpl.category} · {tpl.aspect} · {tpl.style} · {tpl.source}</small>
                  </div>
                </button>
              </li>
            ))}
          </ul>
        </div>
      )}

      {createOpen && (
        <Sheet title="Create image" onClose={() => setCreateOpen(false)}>
          <div className="m-scroll" style={{ display: 'flex', flexDirection: 'column', gap: '0.75rem' }}>
            <label style={{ display: 'flex', flexDirection: 'column', gap: '0.25rem' }}>
              <span className="m-meta">Prompt</span>
              <textarea
                rows={3}
                value={prompt}
                onChange={(e) => setPrompt(e.target.value)}
                placeholder="Describe what to generate…"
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
                <span className="m-meta">Aspect</span>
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

            <div style={{ display: 'flex', flexDirection: 'column', gap: '0.25rem' }}>
              <span className="m-meta">Backend</span>
              <div style={{ display: 'flex', gap: '0.375rem', flexWrap: 'wrap' }}>
                {BACKEND_OPTIONS.map((opt) => (
                  <button
                    key={opt}
                    type="button"
                    className={backend === opt ? 'm-pill m-strong' : 'm-pill'}
                    aria-pressed={backend === opt}
                    onClick={() => {
                      setBackend(opt);
                      setCreateError(null);
                    }}
                  >
                    {opt === 'local' ? 'Local' : opt === 'fleet' ? 'Fleet' : 'BYOK'}
                  </button>
                ))}
              </div>
              <small style={{ color: 'var(--text-muted)' }}>Cost: {costLabelFor(backend)}</small>
            </div>

            {activeBackendNotice && (
              <div className="m-strip" style={{ fontSize: '0.875rem' }}>
                <span>{activeBackendNotice}</span>
              </div>
            )}

            {createError && <p className="m-problem">{createError}</p>}

            <button
              type="button"
              className="m-pill m-strong"
              disabled={createBusy || backend !== 'local'}
              onClick={() => void handleCreate()}
              style={{ justifyContent: 'center', width: '100%' }}
            >
              {createBusy ? 'Creating…' : `Create (${costLabelFor(backend)})`}
            </button>
          </div>
        </Sheet>
      )}

      {selected && (
        <Sheet title="Image" onClose={() => setSelectedId(null)}>
          <div className="m-scroll" style={{ display: 'flex', flexDirection: 'column', gap: '0.75rem' }}>
            <img
              src={svgToDataUrl(selected.svg)}
              alt={selected.prompt}
              style={{
                display: 'block',
                width: '100%',
                borderRadius: '0.75rem',
                border: '1px solid var(--border)',
              }}
            />

            <div className="m-meta">
              <span>{selected.aspect}</span>
              <span>·</span>
              <span>{selected.style}</span>
              <span>·</span>
              <span>{selected.cost_label}</span>
              <span>·</span>
              <span>v{selected.version}</span>
              <span>·</span>
              <span>{formatImageBytes(selected.bytes)}</span>
            </div>

            <label style={{ display: 'flex', flexDirection: 'column', gap: '0.25rem' }}>
              <span className="m-meta">Edit prompt</span>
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
                aria-label="Edit aspect"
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
                Regenerate
              </button>
              <button
                type="button"
                className="m-pill"
                disabled={viewerBusy}
                onClick={() => void handleVariations()}
              >
                Variations (2)
              </button>
              <button
                type="button"
                className="m-pill"
                disabled={viewerBusy}
                onClick={() => void handleDelete()}
                style={{ color: 'var(--danger-text)', marginLeft: 'auto' }}
              >
                Delete
              </button>
            </div>
          </div>
        </Sheet>
      )}
    </div>
  );
}
