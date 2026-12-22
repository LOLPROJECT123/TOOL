import { useState } from 'react';
import type { EventRecord } from '../types';

// One chip per "tucked away" range (#34). Show them: opens each stored
// original (the gateway checks its hash first). Put back: verified restore.
// Everything stays on this computer.

function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / (1024 * 1024)).toFixed(1)} MB`;
}

interface Props {
  event: EventRecord;
  onPutBack: (snapshotId: string) => Promise<void>;
}

export function ContextTuckChip({ event, onPutBack }: Props) {
  const p = event.payload;
  const blobIds = p.blob_ids ?? [];
  const [open, setOpen] = useState(false);
  const [items, setItems] = useState<{ seq: number; text: string }[] | null>(null);
  const [verified, setVerified] = useState<boolean>(p.verified === true);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const show = async () => {
    if (open) {
      setOpen(false);
      return;
    }
    setOpen(true);
    if (items || blobIds.length === 0) return;
    setError(null);
    try {
      const out: { seq: number; text: string }[] = [];
      for (const id of blobIds) {
        const r = await fetch(`/api/context/blobs/${encodeURIComponent(id)}`);
        const d = await r.json().catch(() => ({}));
        if (!r.ok) throw new Error(d.error ?? `Could not open a stored message (${r.status}).`);
        out.push({ seq: d.blob?.seq ?? 0, text: d.payload?.text ?? '' });
      }
      setItems(out);
      setVerified(true);
    } catch (e) {
      setVerified(false);
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const putBack = async () => {
    if (!p.snapshot_id) return;
    setBusy(true);
    setError(null);
    try {
      await onPutBack(p.snapshot_id);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const range = p.range_seq ? `#${p.range_seq[0]}–#${p.range_seq[1]}` : p.through_seq ? `up to #${p.through_seq}` : '';

  return (
    <div className="context-tuck-chip" role="group" aria-label="Earlier messages tucked away">
      <div>
        <strong>Earlier messages tucked away to save space.</strong>{' '}
        <button className="btn sm" onClick={show} disabled={blobIds.length === 0} title={blobIds.length === 0 ? 'Made by an older version: use Put back to see them.' : undefined}>
          {open ? 'Hide them' : 'Show them'}
        </button>{' '}
        <button className="btn sm" onClick={putBack} disabled={busy || !p.snapshot_id}>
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
        {typeof p.bytes_offloaded === 'number' && <span>{formatBytes(p.bytes_offloaded)} kept on this computer · </span>}
        {verified ? <span title="Each stored copy matched its hash.">✓ verified</span> : <span>not verified</span>}
      </div>
      <div style={{ fontSize: '0.85em', opacity: 0.75, marginTop: 2 }}>
        The short version below is the first words of each message, not written by AI.
      </div>
      {error && (
        <div className="badge" role="alert" style={{ marginTop: 6 }}>
          {error} Nothing was changed.
        </div>
      )}
      {open && items && (
        <ol style={{ marginTop: 6, paddingLeft: 18 }}>
          {items.map((it) => (
            <li key={it.seq} style={{ whiteSpace: 'pre-wrap' }}>
              <span className="mono">#{it.seq}</span> {it.text}
            </li>
          ))}
        </ol>
      )}
      {!open && p.text && (
        <details style={{ marginTop: 6 }}>
          <summary>Short version</summary>
          <div style={{ whiteSpace: 'pre-wrap' }}>{p.text}</div>
        </details>
      )}
    </div>
  );
}
