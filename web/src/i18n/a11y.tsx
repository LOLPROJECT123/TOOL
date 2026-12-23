import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode,
  type RefObject,
} from 'react';
import { getNextRovingIndex, useI18n } from './index.ts';
import type { RovingOrientation, TextDirection } from './types.ts';

// oxlint-disable-next-line react/only-export-components
export { getNextRovingIndex };

const FOCUSABLE_SELECTOR = [
  'a[href]',
  'button:not([disabled])',
  'input:not([disabled]):not([type="hidden"])',
  'select:not([disabled])',
  'textarea:not([disabled])',
  '[tabindex]:not([tabindex="-1"])',
].join(', ');

export interface SkipLinkProps {
  /** Target element id (with or without leading `#`). Defaults to `#main-content`. */
  readonly href?: string;
  /** Optional custom label; defaults to localized `a11y.skipToMain`. */
  readonly label?: string;
  readonly className?: string;
}

/**
 * WCAG 2.4.1 Bypass Blocks skip link.
 * Visually hidden until focused via keyboard; minimum 44x44px hit target when shown.
 */
export function SkipLink({ href = '#main-content', label, className }: SkipLinkProps) {
  const { t } = useI18n();
  const normalizedHref = href.startsWith('#') ? href : `#${href}`;
  const classes = className ? `skip-link ${className}` : 'skip-link';

  return (
    <a className={classes} href={normalizedHref}>
      {label ?? t('a11y.skipToMain')}
    </a>
  );
}

export type LivePoliteness = 'polite' | 'assertive';

export interface LiveRegionProps {
  readonly message: string;
  readonly politeness?: LivePoliteness;
  readonly className?: string;
}

/**
 * Screen-reader-only ARIA live region for status and alert announcements.
 */
export function LiveRegion({
  message,
  politeness = 'polite',
  className,
}: LiveRegionProps) {
  const classes = className ? `sr-only ${className}` : 'sr-only';
  return (
    <div
      className={classes}
      role={politeness === 'assertive' ? 'alert' : 'status'}
      aria-live={politeness}
      aria-atomic="true"
    >
      {message}
    </div>
  );
}

export interface AnnounceOptions {
  readonly politeness?: LivePoliteness;
  /** Minimum ms between announcements on the same channel (prevents timer spam). */
  readonly minIntervalMs?: number;
  /** Suppress identical consecutive messages within this window (ms). */
  readonly dedupeWindowMs?: number;
}

export interface AnnouncerContextValue {
  readonly announce: (message: string, options?: AnnounceOptions) => void;
}

const DEFAULT_MIN_INTERVAL_MS = 250;
const DEFAULT_DEDUPE_WINDOW_MS = 1200;

const AnnouncerContext = createContext<AnnouncerContextValue>({
  announce: () => {},
});

export interface AnnouncerProviderProps {
  readonly children: ReactNode;
}

/**
 * App-level polite & assertive screen-reader announcer with deduplication and throttling.
 */
export function AnnouncerProvider({ children }: AnnouncerProviderProps) {
  const [politeMessage, setPoliteMessage] = useState('');
  const [assertiveMessage, setAssertiveMessage] = useState('');

  const lastStateRef = useRef<
    Record<LivePoliteness, { message: string; at: number }>
  >({
    polite: { message: '', at: 0 },
    assertive: { message: '', at: 0 },
  });

  const announce = useCallback((rawMessage: string, options?: AnnounceOptions) => {
    const message = rawMessage.trim();
    if (!message) return;

    const politeness: LivePoliteness = options?.politeness ?? 'polite';
    const minIntervalMs = options?.minIntervalMs ?? DEFAULT_MIN_INTERVAL_MS;
    const dedupeWindowMs = options?.dedupeWindowMs ?? DEFAULT_DEDUPE_WINDOW_MS;
    const now = Date.now();
    const prev = lastStateRef.current[politeness];

    if (prev.message === message && now - prev.at < dedupeWindowMs) {
      return;
    }
    if (prev.at > 0 && now - prev.at < minIntervalMs) {
      return;
    }

    lastStateRef.current[politeness] = { message, at: now };

    if (politeness === 'assertive') {
      setAssertiveMessage((current) => (current === message ? `${message}\u200B` : message));
    } else {
      setPoliteMessage((current) => (current === message ? `${message}\u200B` : message));
    }
  }, []);

  const value = useMemo<AnnouncerContextValue>(() => ({ announce }), [announce]);

  return (
    <AnnouncerContext.Provider value={value}>
      {children}
      <LiveRegion message={politeMessage} politeness="polite" />
      <LiveRegion message={assertiveMessage} politeness="assertive" />
    </AnnouncerContext.Provider>
  );
}

/**
 * Hook returning `announce(message, options?)` for polite/assertive screen-reader updates.
 */
// oxlint-disable-next-line react/only-export-components
export function useAnnouncer(): AnnouncerContextValue {
  return useContext(AnnouncerContext);
}

function getFocusableElements(container: HTMLElement): HTMLElement[] {
  return Array.from(container.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR)).filter(
    (el) => !el.hasAttribute('disabled') && el.getAttribute('aria-hidden') !== 'true',
  );
}

/**
 * Traps keyboard focus inside `containerRef` while `active` is true.
 * - Moves focus into the container on open (if focus is currently outside).
 * - Cycles Tab / Shift+Tab between first and last focusable descendants.
 * - Calls `onEscape` when Escape is pressed.
 * - Restores focus to the previously focused element on close.
 */
// oxlint-disable-next-line react/only-export-components
export function useFocusTrap(
  containerRef: RefObject<HTMLElement | null>,
  active: boolean,
  onEscape?: () => void,
): void {
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const onEscapeRef = useRef(onEscape);

  useEffect(() => {
    onEscapeRef.current = onEscape;
  }, [onEscape]);

  useEffect(() => {
    if (!active || typeof document === 'undefined') return;
    const container = containerRef.current;
    if (!container) return;

    const previouslyFocused = document.activeElement;
    previousFocusRef.current =
      previouslyFocused instanceof HTMLElement ? previouslyFocused : null;

    if (!container.contains(document.activeElement)) {
      const focusable = getFocusableElements(container);
      const target = focusable[0] ?? container;
      target.focus();
    }

    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        if (onEscapeRef.current) {
          event.preventDefault();
          event.stopPropagation();
          onEscapeRef.current();
        }
        return;
      }

      if (event.key !== 'Tab') return;

      const focusable = getFocusableElements(container);
      if (focusable.length === 0) {
        event.preventDefault();
        container.focus();
        return;
      }

      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      const current = document.activeElement;

      if (event.shiftKey) {
        if (current === first || !container.contains(current)) {
          event.preventDefault();
          last.focus();
        }
      } else if (current === last || !container.contains(current)) {
        event.preventDefault();
        first.focus();
      }
    };

    document.addEventListener('keydown', handleKeyDown);
    return () => {
      document.removeEventListener('keydown', handleKeyDown);
      const restoreTarget = previousFocusRef.current;
      previousFocusRef.current = null;
      if (restoreTarget && restoreTarget.isConnected) {
        restoreTarget.focus();
      }
    };
  }, [containerRef, active]);
}

/**
 * Handles ArrowLeft/Right/Up/Down, Home, and End for roving tabindex groups
 * (tabs, segmented controls, toolbars). RTL-aware for horizontal arrows.
 * Returns the next focus index if handled, or `null` otherwise.
 */
// oxlint-disable-next-line react/only-export-components
export function rovingTabIndexKeyDown(
  event: Pick<ReactKeyboardEvent, 'key' | 'preventDefault'>,
  currentIndex: number,
  count: number,
  orientation: RovingOrientation = 'horizontal',
  dir: TextDirection = 'ltr',
): number | null {
  const nextIndex = getNextRovingIndex(event.key, currentIndex, count, orientation, dir);
  if (nextIndex !== null) {
    event.preventDefault();
  }
  return nextIndex;
}
