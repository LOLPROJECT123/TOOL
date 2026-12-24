/**
 * Zero-dependency helpers for screen-reader live-region queuing and nested focus-trap stacks.
 * Kept separate from `a11y.tsx` so Node unit tests can import and verify them directly.
 */

export interface AnnouncerQueueState {
  readonly queue: readonly string[];
  readonly lastMessage: string;
  readonly lastAt: number;
}

export interface AnnouncerQueueResult {
  readonly nextState: AnnouncerQueueState;
  readonly accepted: boolean;
  readonly shouldEmitNow: boolean;
  readonly delayMs: number;
}

export function createAnnouncerQueueState(): AnnouncerQueueState {
  return {
    queue: [],
    lastMessage: '',
    lastAt: 0,
  };
}

/**
 * Enqueues a screen-reader message for a politeness channel.
 * - Drops empty/whitespace-only messages.
 * - Drops exact consecutive duplicates within `dedupeWindowMs` (against either the last emitted
 *   message or the last queued message).
 * - Never drops a distinct message arriving within `minIntervalMs`; instead queues it in FIFO order
 *   so every distinct message is announced.
 */
export function enqueueAnnouncement(
  state: AnnouncerQueueState,
  rawMessage: string,
  now: number,
  options?: { readonly minIntervalMs?: number; readonly dedupeWindowMs?: number },
): AnnouncerQueueResult {
  const message = rawMessage.trim();
  if (!message) {
    return { nextState: state, accepted: false, shouldEmitNow: false, delayMs: 0 };
  }

  const minIntervalMs = options?.minIntervalMs ?? 250;
  const dedupeWindowMs = options?.dedupeWindowMs ?? 1200;

  // Dedupe against the tail of the queue if something is already waiting, otherwise against lastMessage.
  const latestComparable =
    state.queue.length > 0 ? state.queue[state.queue.length - 1] : state.lastMessage;
  if (
    latestComparable === message &&
    (state.queue.length > 0 || (state.lastAt > 0 && now - state.lastAt < dedupeWindowMs))
  ) {
    return { nextState: state, accepted: false, shouldEmitNow: false, delayMs: 0 };
  }

  const elapsed = state.lastAt > 0 ? now - state.lastAt : minIntervalMs;
  const canEmitImmediately = state.queue.length === 0 && elapsed >= minIntervalMs;

  if (canEmitImmediately) {
    return {
      nextState: {
        queue: [],
        lastMessage: message,
        lastAt: now,
      },
      accepted: true,
      shouldEmitNow: true,
      delayMs: 0,
    };
  }

  const remaining = Math.max(0, minIntervalMs - elapsed);
  return {
    nextState: {
      ...state,
      queue: [...state.queue, message],
    },
    accepted: true,
    shouldEmitNow: false,
    delayMs: remaining,
  };
}

/**
 * Pops the next message from the FIFO queue for emission.
 */
export function dequeueAnnouncement(
  state: AnnouncerQueueState,
  now: number,
): { readonly nextState: AnnouncerQueueState; readonly message: string | null } {
  if (state.queue.length === 0) {
    return { nextState: state, message: null };
  }
  const [message, ...rest] = state.queue;
  return {
    nextState: {
      queue: rest,
      lastMessage: message,
      lastAt: now,
    },
    message,
  };
}

/**
 * Decides whether a Tab / Shift+Tab press inside a focus trap should wrap
 * to the opposite end of the trap's focusable elements.
 */
export function shouldWrapFocusTrap(
  direction: 'forward' | 'backward',
  isAtEdge: boolean,
  isContainer: boolean,
  isInsideContainer: boolean,
): boolean {
  if (!isInsideContainer) return true;
  if (direction === 'backward') {
    return isAtEdge || isContainer;
  }
  return isAtEdge;
}

/**
 * Tracks a stack of active focus-trap identifiers so pressing Escape only closes
 * the topmost active panel.
 */
export interface TrapStack {
  push: (id: symbol) => void;
  remove: (id: symbol) => void;
  isTop: (id: symbol) => boolean;
  size: () => number;
}

export function createTrapStack(): TrapStack {
  const stack: symbol[] = [];
  return {
    push(id: symbol) {
      const existing = stack.indexOf(id);
      if (existing !== -1) stack.splice(existing, 1);
      stack.push(id);
    },
    remove(id: symbol) {
      const existing = stack.indexOf(id);
      if (existing !== -1) stack.splice(existing, 1);
    },
    isTop(id: symbol): boolean {
      return stack.length > 0 && stack[stack.length - 1] === id;
    },
    size(): number {
      return stack.length;
    },
  };
}
