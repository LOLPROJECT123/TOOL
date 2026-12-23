import { useEffect, useState } from 'react';
import type { ThemeChoice } from './MoreScreen';

const THEME_KEY = 'harness-mobile-theme';
/** A keyboard takes more height than a browser's own bars. */
const KEYBOARD_PX = 150;

const stored = (): ThemeChoice => {
  try {
    const value = localStorage.getItem(THEME_KEY);
    return value === 'light' || value === 'dark' ? value : 'system';
  } catch {
    return 'system';
  }
};

export function useTheme(): [ThemeChoice, (t: ThemeChoice) => void] {
  const [choice, setChoice] = useState(stored);
  useEffect(() => {
    const dark = window.matchMedia('(prefers-color-scheme: dark)');
    const apply = () => {
      const theme = choice === 'system' ? (dark.matches ? 'dark' : 'light') : choice;
      document.documentElement.setAttribute('data-theme', theme);
    };
    apply();
    try {
      localStorage.setItem(THEME_KEY, choice);
    } catch {
      /* private mode */
    }
    dark.addEventListener('change', apply);
    return () => dark.removeEventListener('change', apply);
  }, [choice]);
  return [choice, setChoice];
}

/** Keeps the shell inside the visible area. True while the keyboard is up. */
export function useKeyboard(): boolean {
  const [open, setOpen] = useState(false);
  useEffect(() => {
    const view = window.visualViewport;
    if (!view) return;
    let fullest = view.height;
    let width = view.width;
    const measure = () => {
      // Turning the device starts the comparison again.
      if (view.width !== width) {
        width = view.width;
        fullest = view.height;
      }
      fullest = Math.max(fullest, view.height);
      const typing = !!document.activeElement?.matches('textarea, input:not([type="checkbox"]):not([type="radio"])');
      document.documentElement.style.setProperty('--m-height', `${view.height}px`);
      document.documentElement.style.setProperty('--m-top', `${view.offsetTop}px`);
      setOpen(typing && fullest - view.height > KEYBOARD_PX);
    };
    measure();
    view.addEventListener('resize', measure);
    view.addEventListener('scroll', measure);
    document.addEventListener('focusout', measure);
    return () => {
      view.removeEventListener('resize', measure);
      view.removeEventListener('scroll', measure);
      document.removeEventListener('focusout', measure);
    };
  }, []);
  return open;
}

/** Draw under the notch and home bar (the CSS keeps clear of them). */
export function useWholeScreenViewport() {
  useEffect(() => {
    document
      .querySelector('meta[name="viewport"]')
      ?.setAttribute('content', 'width=device-width, initial-scale=1.0, viewport-fit=cover, interactive-widget=resizes-content');
  }, []);
}
