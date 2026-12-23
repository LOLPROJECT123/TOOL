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
      // Zoomed in: the visible area is only a part of the page. Leave it be.
      if (Math.abs(view.scale - 1) > 0.01) return;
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

/** Less than this many lines of text high: the tab bar would cover the chat. */
const SHORT_REM = 24;
/** Less than this: only the chat and the message box are left. */
const TINY_REM = 15;

/** How little height there is for the text size: enough, short or tiny. */
export function useHeight(): 'enough' | 'short' | 'tiny' {
  const [height, setHeight] = useState<'enough' | 'short' | 'tiny'>('enough');
  useEffect(() => {
    // One rem square: it changes size when the text size does.
    const probe = document.createElement('div');
    probe.style.cssText = 'position:fixed;left:0;top:0;width:1rem;height:1rem;visibility:hidden;pointer-events:none';
    document.body.append(probe);
    const view = window.visualViewport;
    const measure = () => {
      if (view && Math.abs(view.scale - 1) > 0.01) return;
      const rem = probe.getBoundingClientRect().height || 16;
      const lines = (view?.height ?? window.innerHeight) / rem;
      setHeight(lines < TINY_REM ? 'tiny' : lines < SHORT_REM ? 'short' : 'enough');
    };
    const observer = new ResizeObserver(measure);
    observer.observe(probe);
    window.addEventListener('resize', measure);
    view?.addEventListener('resize', measure);
    return () => {
      observer.disconnect();
      window.removeEventListener('resize', measure);
      view?.removeEventListener('resize', measure);
      probe.remove();
    };
  }, []);
  return height;
}

/**
 * The sign-in notice `authFetch` puts over the page. The shell shows its words
 * in its own place instead, so it covers nothing.
 */
export function useSignInNotice(): string {
  const [text, setText] = useState('');
  useEffect(() => {
    const words = new MutationObserver(() => read());
    const read = () => {
      const banner = document.getElementById('harness-pair-banner');
      words.disconnect();
      if (banner) words.observe(banner, { childList: true, characterData: true, subtree: true });
      setText(banner?.textContent ?? '');
    };
    const arrivals = new MutationObserver(read);
    arrivals.observe(document.body, { childList: true });
    read();
    return () => {
      arrivals.disconnect();
      words.disconnect();
    };
  }, []);
  return text;
}

/** False when this device refuses to store anything. */
export function storageWorks(): boolean {
  try {
    localStorage.setItem('harness-mobile-check', '1');
    localStorage.removeItem('harness-mobile-check');
    return true;
  } catch {
    return false;
  }
}

/** Draw under the notch and home bar (the CSS keeps clear of them). */
export function useWholeScreenViewport() {
  useEffect(() => {
    document
      .querySelector('meta[name="viewport"]')
      ?.setAttribute('content', 'width=device-width, initial-scale=1.0, viewport-fit=cover, interactive-widget=resizes-content');
  }, []);
}
