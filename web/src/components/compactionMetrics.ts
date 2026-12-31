/**
 * Compaction metrics metadata for a single chat session (#48).
 * Matches the serialized JSON of `CompactionMetrics` in
 * `gateway/src/context_view/compaction_metrics.rs`.
 */
export interface CompactionMetrics {
  session_id: string;
  total_snapshots: number;
  active_snapshots: number;
  restored_snapshots: number;
  total_events_compacted: number;
  total_blobs_stored: number;
  total_bytes_offloaded: number;
  snapshots_with_token_counts: number;
  tokens_before_total: number;
  tokens_after_total: number;
  tokens_saved_total: number;
  compression_ratio: number | null;
  edited_summaries_count: number;
  reconciled: boolean;
}

const isNonNegInt = (x: unknown): x is number =>
  typeof x === 'number' && Number.isFinite(x) && Number.isInteger(x) && x >= 0;

const isSignedInt = (x: unknown): x is number =>
  typeof x === 'number' && Number.isFinite(x) && Number.isInteger(x);

const isCompressionRatio = (x: unknown): x is number | null =>
  x === null || (typeof x === 'number' && Number.isFinite(x) && x >= 0);

const n = (x: number): string => x.toLocaleString();

/**
 * Validate a raw JSON payload against the gateway's `CompactionMetrics` shape.
 * Returns `null` on any missing or malformed field (never fabricates zeros).
 */
export function parseCompactionMetrics(raw: unknown): CompactionMetrics | null {
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) return null;
  const r = raw as Record<string, unknown>;

  if (typeof r.session_id !== 'string' || r.session_id.length === 0) return null;
  if (!isNonNegInt(r.total_snapshots)) return null;
  if (!isNonNegInt(r.active_snapshots)) return null;
  if (!isNonNegInt(r.restored_snapshots)) return null;
  if (!isNonNegInt(r.total_events_compacted)) return null;
  if (!isNonNegInt(r.total_blobs_stored)) return null;
  if (!isNonNegInt(r.total_bytes_offloaded)) return null;
  if (!isNonNegInt(r.snapshots_with_token_counts)) return null;
  if (!isNonNegInt(r.tokens_before_total)) return null;
  if (!isNonNegInt(r.tokens_after_total)) return null;
  if (!isSignedInt(r.tokens_saved_total)) return null;
  if (!isCompressionRatio(r.compression_ratio)) return null;
  if (!isNonNegInt(r.edited_summaries_count)) return null;
  if (typeof r.reconciled !== 'boolean') return null;

  return {
    session_id: r.session_id,
    total_snapshots: r.total_snapshots,
    active_snapshots: r.active_snapshots,
    restored_snapshots: r.restored_snapshots,
    total_events_compacted: r.total_events_compacted,
    total_blobs_stored: r.total_blobs_stored,
    total_bytes_offloaded: r.total_bytes_offloaded,
    snapshots_with_token_counts: r.snapshots_with_token_counts,
    tokens_before_total: r.tokens_before_total,
    tokens_after_total: r.tokens_after_total,
    tokens_saved_total: r.tokens_saved_total,
    compression_ratio: r.compression_ratio,
    edited_summaries_count: r.edited_summaries_count,
    reconciled: r.reconciled,
  };
}

/** Format a signed `tokens_saved_total` value honestly. */
export function formatTokensDelta(tokensSaved: number): string {
  if (tokensSaved > 0) return `Saved ${n(tokensSaved)} tokens`;
  if (tokensSaved < 0) return `Grew by ${n(-tokensSaved)} tokens`;
  return 'No net token change';
}

/** Format a nullable compression ratio honestly. */
export function formatCompressionRatio(ratio: number | null): string {
  if (ratio === null) return 'Not enough data';
  return `${ratio.toFixed(2)}x`;
}

/**
 * Format token change for a metrics payload, avoiding a misleading
 * "No net token change" when no active snapshot has token counts.
 */
export function formatMetricsTokenChange(m: CompactionMetrics): string {
  if (m.snapshots_with_token_counts === 0 && m.total_snapshots > 0) {
    return m.active_snapshots === 0 ? 'No active token counts' : 'Token counts not recorded';
  }
  return formatTokensDelta(m.tokens_saved_total);
}

/** Concise plain-language summary line for a session's compaction metrics. */
export function compactionSummaryLine(m: CompactionMetrics): string {
  if (m.total_snapshots === 0) {
    return 'No compactions recorded in this chat.';
  }
  const noun = m.total_snapshots === 1 ? 'compaction' : 'compactions';
  const status = m.reconciled ? 'reconciled' : 'not reconciled';
  const edited =
    m.edited_summaries_count > 0
      ? `, ${n(m.edited_summaries_count)} owner-edited`
      : '';
  return `${n(m.total_snapshots)} ${noun} (${n(m.active_snapshots)} active, ${n(m.restored_snapshots)} restored${edited}) · ${status} · ${formatMetricsTokenChange(m)}`;
}
