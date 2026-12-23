// Which layout this device opens. Plain functions, no React.

export type Layout = 'mobile' | 'full';

export const LAYOUT_KEY = 'harness-layout';

export interface Device {
  /** The shorter side of the screen in CSS pixels, not of the window. */
  shortSide: number;
  /** The main pointer is a finger. */
  coarse: boolean;
  /** Running inside the Tauri app. */
  tauri: boolean;
  userAgent: string;
  touchPoints: number;
}

const isMobileSystem = (d: Device) =>
  /Android|iPhone|iPad|iPod/.test(d.userAgent) || (/Macintosh/.test(d.userAgent) && d.touchPoints > 1);

/**
 * The owner's choice wins. Else the mobile app, and Android or iOS devices
 * with a phone-sized screen, get the phone layout. The screen is measured, not
 * the window, so resizing a window changes nothing.
 */
export function chooseLayout(stored: string | null, d: Device): Layout {
  if (stored === 'mobile' || stored === 'full') return stored;
  if (d.tauri && isMobileSystem(d)) return 'mobile';
  return isMobileSystem(d) && d.coarse && d.shortSide <= 600 ? 'mobile' : 'full';
}

export function readChoice(): string | null {
  try {
    return localStorage.getItem(LAYOUT_KEY);
  } catch {
    return null;
  }
}

export function readDevice(): Device {
  return {
    shortSide: Math.min(window.screen.width, window.screen.height),
    coarse: window.matchMedia('(pointer: coarse)').matches,
    tauri: '__TAURI_INTERNALS__' in window,
    userAgent: navigator.userAgent,
    touchPoints: navigator.maxTouchPoints,
  };
}

/** Remember the choice on this device and open that layout. */
/** Sent when the choice cannot be saved, so the layout stays. */
export const NOT_SWITCHED = 'harness-layout-not-saved';

export function switchLayout(to: Layout): boolean {
  try {
    localStorage.setItem(LAYOUT_KEY, to);
  } catch {
    window.dispatchEvent(new Event(NOT_SWITCHED));
    return false;
  }
  window.location.reload();
  return true;
}
