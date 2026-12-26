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
import {
  createAnnouncerQueueState,
  createTrapStack,
  dequeueAnnouncement,
  enqueueAnnouncement,
  shouldWrapFocusTrap,
  type AnnouncerQueueState,
} from './a11yHelpers.ts';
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

const activeTrapStack = createTrapStack();

export interface SkipLinkProps {
  /** Target element id (with or without leading `#`). Defaults to `#main-content`. */
  readonly href?: string;
  /** Optional custom label; defaults to localized `a11y.skipToMain`. */
  readonly label?: string;
  readonly className?: string;
}

/**
 * Skip-navigation link targeting `#main-content` (host page must provide that element id).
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
  /** Minimum ms between consecutive announcements on the same channel. */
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
 * App-level polite & assertive screen-reader announcer.
 * Drops exact consecutive duplicates within `dedupeWindowMs`, and FIFO-queues distinct
 * messages arriving within `minIntervalMs` so none are dropped.
 */
export function AnnouncerProvider({ children }: AnnouncerProviderProps) {
  const [politeMessage, setPoliteMessage] = useState('');
  const [assertiveMessage, setAssertiveMessage] = useState('');

  const queuesRef = useRef<Record<LivePoliteness, AnnouncerQueueState>>({
    polite: createAnnouncerQueueState(),
    assertive: createAnnouncerQueueState(),
  });
  const timersRef = useRef<Record<LivePoliteness, ReturnType<typeof setTimeout> | null>>({
    polite: null,
    assertive: null,
  });

  const emitMessage = useCallback((politeness: LivePoliteness, message: string) => {
    const updater = (current: string) => (current === message ? `${message}\u200B` : message);
    if (politeness === 'assertive') {
      setAssertiveMessage(updater);
    } else {
      setPoliteMessage(updater);
    }
  }, []);

  const scheduleDrain = useCallback(
    (politeness: LivePoliteness, delayMs: number, minIntervalMs: number) => {
      const tick = () => {
        timersRef.current[politeness] = null;
        const { nextState, message } = dequeueAnnouncement(
          queuesRef.current[politeness],
          Date.now(),
        );
        queuesRef.current[politeness] = nextState;
        if (message !== null) {
          emitMessage(politeness, message);
        }
        if (nextState.queue.length > 0) {
          timersRef.current[politeness] = setTimeout(tick, minIntervalMs);
        }
      };
      if (timersRef.current[politeness] !== null) return;
      timersRef.current[politeness] = setTimeout(tick, delayMs);
    },
    [emitMessage],
  );

  useEffect(() => {
    const timers = timersRef.current;
    const queues = queuesRef.current;
    return () => {
      if (timers.polite !== null) {
        clearTimeout(timers.polite);
        timers.polite = null;
      }
      if (timers.assertive !== null) {
        clearTimeout(timers.assertive);
        timers.assertive = null;
      }
      queues.polite = createAnnouncerQueueState();
      queues.assertive = createAnnouncerQueueState();
    };
  }, []);

  const announce = useCallback(
    (rawMessage: string, options?: AnnounceOptions) => {
      const politeness: LivePoliteness = options?.politeness ?? 'polite';
      const minIntervalMs = options?.minIntervalMs ?? DEFAULT_MIN_INTERVAL_MS;
      const dedupeWindowMs = options?.dedupeWindowMs ?? DEFAULT_DEDUPE_WINDOW_MS;

      const result = enqueueAnnouncement(
        queuesRef.current[politeness],
        rawMessage,
        Date.now(),
        { minIntervalMs, dedupeWindowMs },
      );
      queuesRef.current[politeness] = result.nextState;

      if (!result.accepted) return;

      if (result.shouldEmitNow) {
        emitMessage(politeness, rawMessage.trim());
      } else {
        scheduleDrain(politeness, result.delayMs, minIntervalMs);
      }
    },
    [emitMessage, scheduleDrain],
  );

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

function isElementVisible(el: HTMLElement): boolean {
  if (el.hasAttribute('hidden') || el.hasAttribute('disabled')) {
    return false;
  }
  if (typeof el.matches === 'function' && el.matches(':disabled')) {
    return false;
  }
  if (el.closest('[hidden], [aria-hidden="true"], [inert]')) {
    return false;
  }
  if (typeof window !== 'undefined' && typeof window.getComputedStyle === 'function') {
    const style = window.getComputedStyle(el);
    if (style.display === 'none' || style.visibility === 'hidden') {
      return false;
    }
  }
  if (typeof el.getClientRects === 'function' && el.getClientRects().length === 0) {
    return false;
  }
  return true;
}

function getFocusableElements(container: HTMLElement): HTMLElement[] {
  return Array.from(container.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR)).filter(
    isElementVisible,
  );
}

/**
 * Traps keyboard focus inside `containerRef` while `active` is true.
 * - Moves focus into the container on open (if focus is currently outside).
 * - Filters out hidden/invisible elements (`hidden`, `aria-hidden`, `display: none`,
 *   `visibility: hidden`, or zero client rects).
 * - Maintains a stack of active traps so `Escape` only invokes `onEscape` on the topmost panel.
 * - Cycles Tab / Shift+Tab between first and last visible focusable descendants.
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

    const trapId = Symbol('focus-trap');
    activeTrapStack.push(trapId);

    const previouslyFocused = document.activeElement;
    previousFocusRef.current =
      previouslyFocused instanceof HTMLElement ? previouslyFocused : null;

    let addedTempTabIndex = false;
    const hadTabIndexAttr = container.hasAttribute('tabindex');
    const prevTabIndexAttr = hadTabIndexAttr ? container.getAttribute('tabindex') : null;

    const ensureContainerFocusable = () => {
      if (!container.hasAttribute('tabindex')) {
        container.tabIndex = -1;
        addedTempTabIndex = true;
      }
    };

    if (!container.contains(document.activeElement)) {
      const focusable = getFocusableElements(container);
      if (focusable.length > 0) {
        focusable[0].focus();
      } else {
        ensureContainerFocusable();
        container.focus();
      }
    }

    const handleKeyDown = (event: KeyboardEvent) => {
      if (!activeTrapStack.isTop(trapId)) return;

      if (event.key === 'Escape') {
        // While text is being composed, Escape ends that and nothing else.
        if (event.isComposing || event.keyCode === 229) return;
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
        ensureContainerFocusable();
        container.focus();
        return;
      }

      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      const current = document.activeElement;

      const isContainer = current === container;
      const isInside = container.contains(current);
      if (event.shiftKey) {
        if (shouldWrapFocusTrap('backward', current === first, isContainer, isInside)) {
          event.preventDefault();
          last.focus();
        }
      } else if (shouldWrapFocusTrap('forward', current === last, isContainer, isInside)) {
        event.preventDefault();
        first.focus();
      }
    };

    document.addEventListener('keydown', handleKeyDown);
    return () => {
      activeTrapStack.remove(trapId);
      document.removeEventListener('keydown', handleKeyDown);
      if (addedTempTabIndex) {
        if (prevTabIndexAttr === null) {
          container.removeAttribute('tabindex');
        } else {
          container.setAttribute('tabindex', prevTabIndexAttr);
        }
      }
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
