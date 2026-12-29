// Plain-language prompt-cache labels (#68). A provider that says nothing
// about its cache shows "not reported", never a made-up 0 %.
import type { PrefixReport } from '../types';

interface CacheNumbers {
  cached_tokens: number;
  cache_hit_rate: number;
  cache_write_tokens?: number;
  cache_reported?: boolean;
}

export function cacheLabel(m: CacheNumbers): string {
  if (!m.cache_reported) return 'cache not reported';
  const writes = m.cache_write_tokens ? `, ${m.cache_write_tokens} written` : '';
  return `cache ${Math.round(m.cache_hit_rate * 100)}% (${m.cached_tokens} read${writes})`;
}

const REASONS: Record<string, string> = {
  model_changed: 'model changed',
  system_changed: 'instructions changed',
  message_changed: 'an earlier message changed',
  history_shortened: 'earlier messages were removed',
};

/**
 * A saved reply's speed, with how the number is known. `source` is
 * `tok_per_sec_source`, or `engine_reported` for an engine's own figure.
 * Older replies do not say, so they get no label. A speed of 0 or none, or a
 * reply with no output tokens, was not measured.
 */
export function speedLabel(tokPerSec: number | null | undefined, source?: string | null, outputTokens?: number): string {
  if (typeof tokPerSec !== 'number' || !Number.isFinite(tokPerSec) || tokPerSec <= 0 || outputTokens === 0) {
    return 'speed: not measured';
  }
  const how =
    source === 'estimated'
      ? ' (estimated)'
      : source === 'whole_reply' || source === 'engine_reported'
        ? ' (reported)'
        : '';
  return `${tokPerSec} tok/s${how}`;
}

/**
 * A reply's first-token time, with how the number is known. `source` is the
 * gateway's `ttft_source`. A reply that came in one piece has only the time for
 * the whole reply, and an estimated time is not shown as a number.
 */
export function firstTokenLabel(ms: unknown, source?: unknown): string {
  if (source === 'estimated' || typeof ms !== 'number' || !Number.isFinite(ms) || ms < 0) {
    return 'first words: not measured';
  }
  const time = `${Math.round(ms).toLocaleString('en-US')} ms`;
  if (source === 'measured') return `first words after ${time}`;
  if (source === 'upper_bound_full_response') return `whole reply took ${time}`;
  return `${time}, timing method not recorded`;
}

export function prefixLabel(p?: {
  status?: PrefixReport['status'] | null;
  divergence_index?: number | null;
  reason?: string | null;
}): string | null {
  if (!p || !p.status) return null;
  if (p.status === 'first_request') return 'prefix: first request';
  if (p.status === 'stable') return 'prefix: reused';
  const where = p.divergence_index != null ? ` at message ${p.divergence_index + 1}` : '';
  return `prefix changed${where} (${REASONS[p.reason ?? ''] ?? 'unknown'})`;
}
