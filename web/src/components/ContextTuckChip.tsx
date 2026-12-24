import { useEffect, useRef, useState } from 'react';
import type { EventRecord } from '../types';
import { formatTuckBytes } from './coreHelpers';

// One chip per "tucked away" range (#34). Show them: opens each stored
// original (the gateway checks its hash first). Put back: verified restore.
// Everything stays on this computer.

interface Props {
  event: EventRecord;
  onPutBack: (snapshotId: string) => Promise<void>;
}

type BlobState = {
  eventId: string;
  items: { id: string; seq: number; text: string }[] | null;
  verified: boolean;
  error: string | null;
};

export function ContextTuckChip({ event, onPutBack }: Props) {
  const p = event.payload;
  const blobIds = p.blob_ids ?? [];
  const [open, setOpen] = useState(false);
  const [blobState, setBlobState] = useState<BlobState | null>(null);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(false);
  const abortRef = useRef<AbortController | null>(null);
  const busyRef = useRef(false);
  const reqSeqRef = useRef(0);

  const scoped = blobState?.eventId === event.id ? blobState : null;
  const items = scoped?.items ?? null;
  const verified = scoped ? scoped.verified : p.verified === true;
  const error = scoped?.error ?? null;

  useEffect(() => {
    return () => {
      abortRef.current?.abort();
      abortRef.current = null;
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

  const range = p.range_seq ? `#${p.range_seq[0]}–#${p.range_seq[1]}` : p.through_seq ? `up to #${p.through_seq}` : '';

  return (
    <div className="context-tuck-chip" role="group" aria-label="Earlier messages tucked away">
      <div>
        <strong>Earlier messages tucked away to save space.</strong>{' '}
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
        <button type="button" className="btn sm" onClick={() => void putBack()} disabled={busy || !p.snapshot_id}>
          {busy ? 'Putting back…' : 'Put back'}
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
        The short version below is the first words of each message, not written by AI.
      </div>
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
      {!open && p.text && (
        <details style={{ marginTop: 6 }}>
          <summary>Short version</summary>
          <div style={{ whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>{p.text}</div>
        </details>
      )}
    </div>
  );
}
