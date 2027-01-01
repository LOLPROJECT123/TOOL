export const MIN_LIVE_ELAPSED_MS = 250;
export const MIN_LIVE_CHARS = 16;
export const BYTES_PER_ESTIMATED_TOKEN = 4;
export const MAX_SANE_LIVE_TOK_PER_SEC = 100_000;

const textEncoder = new TextEncoder();

function rateSinceFirstWords(chars: number, bytes: number, firstChunkMs: number, nowMs: number): number | null {
  if (!Number.isFinite(firstChunkMs) || !Number.isFinite(nowMs)) {
    return null;
  }
  const elapsedMs = nowMs - firstChunkMs;
  if (elapsedMs <= 0 || elapsedMs < MIN_LIVE_ELAPSED_MS || chars < MIN_LIVE_CHARS) {
    return null;
  }
  const rate = bytes / BYTES_PER_ESTIMATED_TOKEN / (elapsedMs / 1000);
  if (!Number.isFinite(rate) || rate <= 0 || rate > MAX_SANE_LIVE_TOK_PER_SEC) {
    return null;
  }
  return rate;
}

export function estimateLiveTokPerSec(input: {
  text: string;
  firstChunkMs: number;
  nowMs: number;
}): number | null {
  if (typeof input.text !== 'string') return null;
  return rateSinceFirstWords(input.text.length, textEncoder.encode(input.text).byteLength, input.firstChunkMs, input.nowMs);
}

/**
 * The speed of one reply while it is written, for desktop and phone. It counts
 * from the first words, not from the request. It gives no figure for a reply
 * picked up again (its missed text arrives at once), after text was lost, or
 * for a reply that the gateway got in one piece.
 */
export function liveSpeedCounter(reattached: boolean) {
  let firstChunkMs: number | null = null;
  let chars = 0;
  let bytes = 0;
  let broken = reattached;
  return {
    add(delta: string, ttftSource: string | undefined, nowMs: number): number | null {
      firstChunkMs ??= nowMs;
      chars += delta.length;
      bytes += textEncoder.encode(delta).byteLength;
      // Only text the gateway timed as it came in: not a whole reply cut up.
      if (broken || ttftSource !== 'measured') return null;
      return rateSinceFirstWords(chars, bytes, firstChunkMs, nowMs);
    },
    /** Text was missed, so what is counted from here on says nothing. */
    lose() {
      broken = true;
    },
  };
}

export function formatLiveSpeed(tokPerSec: number | null | undefined): string | null {
  if (
    typeof tokPerSec !== 'number' ||
    !Number.isFinite(tokPerSec) ||
    tokPerSec < 0.05 ||
    tokPerSec > MAX_SANE_LIVE_TOK_PER_SEC
  ) {
    return null;
  }
  return `~${tokPerSec >= 99.95 ? Math.round(tokPerSec) : tokPerSec.toFixed(1)} tok/s (live est.)`;
}
