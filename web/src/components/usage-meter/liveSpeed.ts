export const MIN_LIVE_ELAPSED_MS = 250;
export const MIN_LIVE_CHARS = 16;
export const BYTES_PER_ESTIMATED_TOKEN = 4;
export const MAX_SANE_LIVE_TOK_PER_SEC = 100_000;

const textEncoder = new TextEncoder();

export function estimateLiveTokPerSec(input: {
  text: string;
  firstChunkMs: number;
  nowMs: number;
}): number | null {
  if (!Number.isFinite(input.firstChunkMs) || !Number.isFinite(input.nowMs)) {
    return null;
  }
  const elapsedMs = input.nowMs - input.firstChunkMs;
  if (elapsedMs <= 0 || elapsedMs < MIN_LIVE_ELAPSED_MS) {
    return null;
  }
  if (typeof input.text !== 'string' || input.text.length < MIN_LIVE_CHARS) {
    return null;
  }
  const estimatedTokens = textEncoder.encode(input.text).byteLength / BYTES_PER_ESTIMATED_TOKEN;
  const rate = estimatedTokens / (elapsedMs / 1000);
  if (!Number.isFinite(rate) || rate <= 0 || rate > MAX_SANE_LIVE_TOK_PER_SEC) {
    return null;
  }
  return rate;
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
