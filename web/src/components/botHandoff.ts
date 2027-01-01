// A hand-off that the gateway runs by itself: which ones are running, what the
// page says of them, and how one is stopped or watched (docs/stop.md).

import type { StopAnswer } from '../stops';

export interface Handoff {
  id: string;
  from_bot_id: string;
  from_name: string;
  to_bot_id: string;
  to_name: string;
}

export const workingLine = (h: Handoff): string => `${h.to_name} is working on it (handed off by ${h.from_name}).`;
export const CLOSING_NOTE = "Closing this page doesn't stop it.";
export const WATCH_LOST = 'Could not confirm what became of the hand-off. Trying again.';
export const STOP_ASKED = 'Stop asked. Could not confirm yet that it stopped.';

/** The running hand-offs in a chat's read. */
export function handoffsIn(data: unknown): Handoff[] {
  const list = (data as { handoffs?: unknown } | null)?.handoffs;
  return Array.isArray(list) ? list.filter((h) => typeof h?.id === 'string') : [];
}

export async function stopHandoff(id: string): Promise<StopAnswer> {
  try {
    const res = await fetch(`/api/stops/${id}`, { method: 'POST' });
    const state = res.ok ? (await res.json())?.state : null;
    return state === 'stopped' || state === 'finished' || state === 'stopping' ? state : 'failed';
  } catch {
    return 'failed';
  }
}

/**
 * Calls `read` again and again, each time `gap` after the last one ended, so
 * that a slow answer never piles up. The returned function ends it.
 */
export function keepReading(read: () => Promise<void>, gap = 2000): () => void {
  let over = false;
  let timer: ReturnType<typeof setTimeout>;
  const next = () => {
    timer = setTimeout(async () => {
      await read();
      if (!over) next();
    }, gap);
  };
  next();
  return () => {
    over = true;
    clearTimeout(timer);
  };
}
