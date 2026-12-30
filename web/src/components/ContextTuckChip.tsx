import { useEffect, useRef, useState } from 'react';
import type { EventRecord } from '../types';
import {
  MAX_SUMMARY_EDIT_BYTES,
  savedSummaryMessage,
  submitSummaryEdit,
  validateSummaryEdit,
} from './compactionSummaryEdit';
import { formatTuckBytes } from './coreHelpers';

// One chip per "tucked away" range (#34). Show them: opens each stored
// original (the gateway checks its hash first). Put back: verified restore.
// Edit summary (#145): owner-only append-only summary replacement.
// Everything stays on this computer.

interface Props {
  event: EventRecord;
  onPutBack: (snapshotId: string) => Promise<void>;
  onSummaryEdited?: (snapshotId: string, editedText: string, sessionId?: string) => Promise<void> | void;
}

type BlobState = {
  eventId: string;
  items: { id: string; seq: number; text: string }[] | null;
  verified: boolean;
  error: string | null;
};

type EditState = {
  eventId: string;
  draft: string;
  error: string | null;
};

type SaveNotice = {
  snapshotId: string;
  message: string;
  redacted: boolean;
};

// Survives <ContextTuckChip> remounting when the gateway replaces the old
// compaction_summary event with a new append-only event id (#145).
const MAX_RECENT_SAVE_NOTICES = 50;
const recentSaveNotices = new Map<string, SaveNotice>();

function rememberSaveNotice(notice: SaveNotice) {
  if (recentSaveNotices.has(notice.snapshotId)) {
    recentSaveNotices.delete(notice.snapshotId);
  }
  recentSaveNotices.set(notice.snapshotId, notice);
  while (recentSaveNotices.size > MAX_RECENT_SAVE_NOTICES) {
    const oldest = recentSaveNotices.keys().next().value;
    if (oldest === undefined) break;
    recentSaveNotices.delete(oldest);
  }
}

export function ContextTuckChip({ event, onPutBack, onSummaryEdited }: Props) {
  const p = event.payload;
  const blobIds = p.blob_ids ?? [];
  const [open, setOpen] = useState(false);
  const [blobState, setBlobState] = useState<BlobState | null>(null);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(false);
  const [editState, setEditState] = useState<EditState | null>(null);
  const [saving, setSaving] = useState(false);
  const [saveNotice, setSaveNotice] = useState<SaveNotice | null>(() =>
    p.snapshot_id ? recentSaveNotices.get(p.snapshot_id) ?? null : null,
  );
  const abortRef = useRef<AbortController | null>(null);
  const editAbortRef = useRef<AbortController | null>(null);
  const busyRef = useRef(false);
  const savingRef = useRef(false);
  const mountedRef = useRef(true);
  const reqSeqRef = useRef(0);

  const scoped = blobState?.eventId === event.id ? blobState : null;
  const items = scoped?.items ?? null;
  const verified = scoped ? scoped.verified : p.verified === true;
  const error = scoped?.error ?? null;
  const scopedEdit = editState?.eventId === event.id ? editState : null;
  const editing = scopedEdit !== null;
  const draft = scopedEdit?.draft ?? '';
  const editError = scopedEdit?.error ?? null;
  const notice =
    saveNotice && p.snapshot_id && saveNotice.snapshotId === p.snapshot_id
      ? saveNotice
      : p.snapshot_id
        ? recentSaveNotices.get(p.snapshot_id) ?? null
        : null;
  const validation = validateSummaryEdit(draft, event.session_id);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    return () => {
      abortRef.current?.abort();
      abortRef.current = null;
      editAbortRef.current?.abort();
      editAbortRef.current = null;
    };
  }, [event.id]);

  const show = async () => {
    if (open) {
      abortRef.current?.abort();
      abortRef.current = null;
      reqSeqRef.current += 1;
      setLoading(false);
      setOpen(false);
      return;
    }
    setOpen(true);
    if (items || loading || blobIds.length === 0) return;
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    const mySeq = ++reqSeqRef.current;
    const targetEventId = event.id;
    setLoading(true);
    setBlobState({ eventId: targetEventId, items: null, verified: p.verified === true, error: null });
    try {
      const out: { id: string; seq: number; text: string }[] = [];
      for (const id of blobIds) {
        const r = await fetch(`/api/context/blobs/${encodeURIComponent(id)}`, { signal: controller.signal });
        const d = await r.json().catch(() => ({}));
        if (!r.ok) throw new Error(d.error ?? `Could not open a stored message (${r.status}).`);
        out.push({ id, seq: d.blob?.seq ?? 0, text: d.payload?.text ?? '' });
      }
      if (mySeq !== reqSeqRef.current || controller.signal.aborted) return;
      setBlobState({ eventId: targetEventId, items: out, verified: true, error: null });
    } catch (e) {
      if (mySeq !== reqSeqRef.current || controller.signal.aborted) return;
      setBlobState({
        eventId: targetEventId,
        items: null,
        verified: false,
        error: e instanceof Error ? e.message : String(e),
      });
    } finally {
      if (mySeq === reqSeqRef.current) {
        abortRef.current = null;
        setLoading(false);
      }
    }
  };

  const putBack = async () => {
    if (!p.snapshot_id || busyRef.current) return;
    busyRef.current = true;
    const targetEventId = event.id;
    setBusy(true);
    setBlobState((prev) =>
      prev?.eventId === targetEventId
        ? { ...prev, error: null }
        : { eventId: targetEventId, items: null, verified: p.verified === true, error: null },
    );
    try {
      await onPutBack(p.snapshot_id);
    } catch (e) {
      setBlobState({
        eventId: targetEventId,
        items,
        verified,
        error: e instanceof Error ? e.message : String(e),
      });
    } finally {
      busyRef.current = false;
      setBusy(false);
    }
  };

  const dismissNotice = () => {
    if (p.snapshot_id) recentSaveNotices.delete(p.snapshot_id);
    setSaveNotice(null);
  };

  const startEditing = () => {
    if (!p.snapshot_id || busy || saving) return;
    recentSaveNotices.delete(p.snapshot_id);
    setEditState({ eventId: event.id, draft: p.text ?? '', error: null });
    setSaveNotice(null);
  };

  const cancelEditing = () => {
    if (saving) return;
    setEditState(null);
  };

  const saveSummary = async () => {
    if (!p.snapshot_id || savingRef.current || !validation.ok) return;
    savingRef.current = true;
    const targetSnapshotId = p.snapshot_id;
    const targetEventId = event.id;
    const controller = new AbortController();
    editAbortRef.current?.abort();
    editAbortRef.current = controller;
    setSaving(true);
    setEditState({ eventId: targetEventId, draft, error: null });
    try {
      const res = await submitSummaryEdit(targetSnapshotId, draft, event.session_id, controller.signal);
      if (!mountedRef.current || controller.signal.aborted) return;
      const savedNotice: SaveNotice = {
        snapshotId: targetSnapshotId,
        message: savedSummaryMessage(res.redacted),
        redacted: res.redacted,
      };
      rememberSaveNotice(savedNotice);
      setSaveNotice(savedNotice);
      setEditState(null);
      if (onSummaryEdited) {
        try {
          await onSummaryEdited(targetSnapshotId, res.text, res.session_id);
        } catch {
          // Save already succeeded on the gateway; keep the notice and closed editor.
        }
      }
      if (mountedRef.current && res.redacted) {
        setSaveNotice(savedNotice);
      }
    } catch (e) {
      if (!mountedRef.current || controller.signal.aborted) return;
      setEditState({ eventId: targetEventId, draft, error: e instanceof Error ? e.message : String(e) });
    } finally {
      if (editAbortRef.current === controller) {
        editAbortRef.current = null;
      }
      savingRef.current = false;
      if (mountedRef.current) {
        setSaving(false);
      }
    }
  };

  const range = p.range_seq ? `#${p.range_seq[0]}–#${p.range_seq[1]}` : p.through_seq ? `up to #${p.through_seq}` : '';

  return (
    <div className="context-tuck-chip" role="group" aria-label="Earlier messages tucked away">
      <div>
        <strong>Earlier messages tucked away to save space.</strong>{' '}
        {p.edited === true && (
          <>
            <span className="badge local">Edited by owner</span>{' '}
          </>
        )}
        <button
          type="button"
          className="btn sm"
          aria-expanded={open}
          onClick={() => void show()}
          disabled={blobIds.length === 0}
          title={blobIds.length === 0 ? 'Made by an older version: use Put back to see them.' : undefined}
        >
          {open ? 'Hide them' : 'Show them'}
        </button>{' '}
        <button type="button" className="btn sm" onClick={() => void putBack()} disabled={busy || saving || !p.snapshot_id}>
          {busy ? 'Putting back…' : 'Put back'}
        </button>{' '}
        <button type="button" className="btn sm" onClick={startEditing} disabled={busy || saving || !p.snapshot_id}>
          Edit summary
        </button>
      </div>
      <div className="mono" style={{ fontSize: '0.85em', opacity: 0.85, marginTop: 4 }}>
        {range && <span>Messages {range} · </span>}
        {typeof p.tokens_before === 'number' && typeof p.tokens_after === 'number' && (
          <span>
            {p.tokens_before} → {p.tokens_after} tokens ·{' '}
          </span>
        )}
        {typeof p.bytes_offloaded === 'number' && <span>{formatTuckBytes(p.bytes_offloaded)} kept on this computer · </span>}
        {verified ? <span title="Each stored copy matched its hash.">✓ verified</span> : <span>not verified</span>}
      </div>
      <div style={{ fontSize: '0.85em', opacity: 0.75, marginTop: 2 }}>
        {p.edited === true
          ? 'The short version below was edited by you, not written by AI.'
          : 'The short version below is the first words of each message, not written by AI.'}
      </div>
      {notice && (
        <div
          role={notice.redacted ? 'alert' : 'status'}
          aria-live="polite"
          style={{ marginTop: 6, fontSize: '0.9em', display: 'flex', alignItems: 'center', gap: 8 }}
        >
          <span>{notice.message}</span>
          <button type="button" className="btn sm" onClick={dismissNotice}>
            Dismiss
          </button>
        </div>
      )}
      {editing && (
        <div style={{ marginTop: 8 }}>
          <textarea
            aria-label="Edit compaction summary"
            value={draft}
            onChange={(e) => {
              setEditState({ eventId: event.id, draft: e.target.value, error: null });
            }}
            rows={6}
            disabled={saving}
            style={{ width: '100%', boxSizing: 'border-box', fontFamily: 'inherit' }}
          />
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginTop: 4, gap: 8 }}>
            <span className="mono" style={{ fontSize: '0.8em', opacity: validation.ok ? 0.8 : 1 }}>
              {validation.bytes} / {MAX_SUMMARY_EDIT_BYTES} bytes
            </span>
            <div style={{ display: 'flex', gap: 6 }}>
              <button type="button" className="btn sm" onClick={cancelEditing} disabled={saving}>
                Cancel
              </button>
              <button
                type="button"
                className="btn sm primary"
                onClick={() => void saveSummary()}
                disabled={saving || busy || !validation.ok}
              >
                {saving ? 'Saving…' : 'Save summary'}
              </button>
            </div>
          </div>
          {!validation.ok && (
            <div className="context-tuck-error" role="alert" style={{ marginTop: 4 }}>
              {validation.error}
            </div>
          )}
          {editError && (
            <div className="context-tuck-error" role="alert" style={{ marginTop: 4 }}>
              {editError}
            </div>
          )}
        </div>
      )}
      {error && (
        <div className="context-tuck-error" role="alert" style={{ marginTop: 6 }}>
          {error} Nothing was changed.
        </div>
      )}
      {open && loading && (
        <div role="status" aria-live="polite" className="muted-sm" style={{ marginTop: 6 }}>
          Opening stored messages…
        </div>
      )}
      {open && items && (
        <ol style={{ marginTop: 6, paddingLeft: 18 }}>
          {items.map((it) => (
            <li key={it.id} style={{ whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>
              <span className="mono">#{it.seq}</span> {it.text}
            </li>
          ))}
        </ol>
      )}
      {!open && !editing && p.text && (
        <details style={{ marginTop: 6 }}>
          <summary>Short version</summary>
          <div style={{ whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>{p.text}</div>
        </details>
      )}
    </div>
  );
}
