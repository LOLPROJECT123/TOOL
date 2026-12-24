import { useEffect, useRef } from 'react';
import type { MouseEvent, PointerEvent } from 'react';

const HOLD_MS = 500;
const MOVE_PX = 10;
const SWALLOW_MS = 400;

/**
 * Press and hold (or the context menu) calls `onLong` once; the click that
 * follows is swallowed. Every use also has a visible button for the same
 * thing.
 */
export function useLongPress() {
  const press = useRef<{ timer: number; x: number; y: number; fired: boolean; down: boolean; releasedAt: number } | null>(null);

  const cancel = () => {
    if (press.current) window.clearTimeout(press.current.timer);
  };

  const release = () => {
    cancel();
    if (press.current && press.current.down) {
      press.current.down = false;
      press.current.releasedAt = performance.now();
    }
  };

  useEffect(
    () => () => {
      cancel();
      press.current = null;
    },
    [],
  );

  return (onLong: () => void, onClick: () => void) => ({
    onPointerDown: (e: PointerEvent) => {
      cancel();
      if (e.button !== 0) {
        press.current = null;
        return;
      }
      const state = { timer: 0, x: e.clientX, y: e.clientY, fired: false, down: true, releasedAt: 0 };
      state.timer = window.setTimeout(() => {
        state.fired = true;
        onLong();
      }, HOLD_MS);
      press.current = state;
    },
    onPointerMove: (e: PointerEvent) => {
      const p = press.current;
      if (p && Math.hypot(e.clientX - p.x, e.clientY - p.y) > MOVE_PX) cancel();
    },
    onPointerUp: release,
    onPointerLeave: release,
    onPointerCancel: release,
    onContextMenu: (e: MouseEvent) => {
      e.preventDefault();
      cancel();
      if (press.current?.fired) return;
      if (press.current) {
        press.current.fired = true;
        if (!press.current.down) press.current.releasedAt = performance.now();
      }
      onLong();
    },
    onClick: (e: MouseEvent) => {
      // A keyboard click (detail 0) is never part of a long press.
      const p = press.current;
      const held = e.detail !== 0 && !!p?.fired && (p.down || performance.now() - p.releasedAt < SWALLOW_MS);
      press.current = null;
      if (!held) onClick();
    },
  });
}
