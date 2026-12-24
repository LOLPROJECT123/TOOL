import React, { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useLongPress } from '../../mobile/shell/useLongPress.ts';
import { clampToolbarPosition, parseQuoteShortcut, sanitizeQuoteWithMeta } from './logic.ts';
import type { MessageRef, QuoteAuthor, SelectionSnapshot, ToolbarPosition } from './types.ts';
import './quote-side.css';

const DEFAULT_TOOLBAR_SIZE = { width: 292, height: 52 };

function isMacPlatform(): boolean {
  if (typeof navigator === 'undefined') return false;
  return /mac|iphone|ipad|ipod/i.test(navigator.platform || navigator.userAgent || '');
}

function isEditableElement(node: Node | null): boolean {
  const el = node instanceof HTMLElement ? node : node?.parentElement ?? null;
  if (!el) return false;
  return (
    el.isContentEditable ||
    Boolean(el.closest('input, textarea, select, [contenteditable]:not([contenteditable="false"])'))
  );
}

function signatureOf(snapshot: SelectionSnapshot): string {
  return `${snapshot.messageId}::${snapshot.text}`;
}

function findMessageElement(node: Node | null, container: HTMLElement): HTMLElement | null {
  const el = node instanceof HTMLElement ? node : node?.parentElement ?? null;
  if (!el) return null;
  const messageEl = el.closest<HTMLElement>('[data-message-id]');
  if (!messageEl || !container.contains(messageEl)) return null;
  return messageEl;
}

function parseAuthor(raw: string | undefined): QuoteAuthor {
  if (raw === 'user' || raw === 'assistant' || raw === 'system') return raw;
  return 'assistant';
}

function isCoarsePointer(): boolean {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return false;
  return window.matchMedia('(pointer: coarse)').matches;
}

function isRectVisibleIn(rect: DOMRect, bounds: { top: number; bottom: number; left: number; right: number }): boolean {
  return (
    rect.bottom > bounds.top &&
    rect.top < bounds.bottom &&
    rect.right > bounds.left &&
    rect.left < bounds.right
  );
}

function readSelectionSnapshot(container: HTMLElement): SelectionSnapshot | null {
  if (isEditableElement(document.activeElement)) return null;

  const sel = window.getSelection();
  if (!sel || sel.rangeCount === 0 || sel.isCollapsed) return null;

  const range = sel.getRangeAt(0);
  if (isEditableElement(range.startContainer) || isEditableElement(range.endContainer)) {
    return null;
  }

  const startMsg = findMessageElement(range.startContainer, container);
  const endMsg = findMessageElement(range.endContainer, container);
  if (!startMsg || !endMsg || startMsg !== endMsg) return null;

  const { text, shortened } = sanitizeQuoteWithMeta(sel.toString());
  if (!text) return null;

  const rect = range.getBoundingClientRect();
  if (rect.width === 0 && rect.height === 0) return null;

  const viewportBounds = {
    top: 0,
    left: 0,
    right: window.innerWidth,
    bottom: window.innerHeight,
  };
  const containerRect = container.getBoundingClientRect();
  if (!isRectVisibleIn(rect, viewportBounds) || !isRectVisibleIn(rect, containerRect)) {
    return null;
  }

  const messageId = startMsg.dataset.messageId?.trim() ?? '';
  if (!messageId) return null;

  const messageLabel = startMsg.dataset.messageLabel?.trim() || 'Message';
  const author = parseAuthor(startMsg.dataset.messageAuthor);

  return {
    messageId,
    messageLabel,
    author,
    text,
    ...(shortened ? { shortened: true } : {}),
    rect: {
      top: rect.top,
      left: rect.left,
      width: rect.width,
      height: rect.height,
    },
  };
}

export interface UseMessageSelectionOptions {
  onQuote: (snapshot: SelectionSnapshot) => void;
  onSideQuestion: (snapshot: SelectionSnapshot) => void;
  disabled?: boolean;
}

/**
 * Tracks text selections strictly inside `[data-message-id]` elements within
 * `containerRef`, exposing a clamped floating snapshot and handling
 * `Ctrl+L` / `Cmd+L` (Quote), `Ctrl+E` / `Cmd+E` (Side Question), and `Escape`.
 */
// oxlint-disable-next-line react/only-export-components
export function useMessageSelection(
  containerRef: React.RefObject<HTMLElement | null>,
  { onQuote, onSideQuestion, disabled = false }: UseMessageSelectionOptions,
) {
  const [selection, setSelection] = useState<SelectionSnapshot | null>(null);
  const [prevDisabled, setPrevDisabled] = useState(disabled);
  const selectionRef = useRef<SelectionSnapshot | null>(null);
  const dismissedSigRef = useRef<string | null>(null);

  if (prevDisabled !== disabled) {
    setPrevDisabled(disabled);
    if (disabled) {
      setSelection(null);
    }
  }

  useEffect(() => {
    selectionRef.current = disabled ? null : selection;
    if (disabled) {
      dismissedSigRef.current = null;
    }
  }, [disabled, selection]);

  const clearSelection = useCallback(() => {
    const current = selectionRef.current;
    if (current) {
      dismissedSigRef.current = signatureOf(current);
    }
    setSelection(null);
  }, []);

  useEffect(() => {
    if (disabled) {
      return;
    }

    const update = (event?: Event) => {
      const container = containerRef.current;
      if (!container) {
        setSelection(null);
        return;
      }
      const next = readSelectionSnapshot(container);
      if (!next) {
        if (event?.type === 'selectionchange') {
          dismissedSigRef.current = null;
        }
        setSelection(null);
        return;
      }
      const nextSig = signatureOf(next);
      if (dismissedSigRef.current !== null) {
        if (nextSig === dismissedSigRef.current) {
          return;
        }
        if (event?.type === 'selectionchange') {
          dismissedSigRef.current = null;
        } else {
          return;
        }
      }
      setSelection(next);
    };

    const handleKeyDown = (e: KeyboardEvent) => {
      if (isEditableElement(e.target as Node | null) || isEditableElement(document.activeElement)) {
        return;
      }

      const current = selectionRef.current;
      if (!current) return;

      if (e.key === 'Escape') {
        dismissedSigRef.current = signatureOf(current);
        setSelection(null);
        return;
      }

      const action = parseQuoteShortcut(e);
      if (!action) return;

      // Only handle shortcuts while a non-empty message selection is active.
      e.preventDefault();
      dismissedSigRef.current = signatureOf(current);
      if (action === 'quote') {
        onQuote(current);
      } else {
        onSideQuestion(current);
      }
      setSelection(null);
    };

    document.addEventListener('selectionchange', update);
    document.addEventListener('mouseup', update);
    document.addEventListener('keyup', update);
    document.addEventListener('keydown', handleKeyDown);
    window.addEventListener('resize', update);
    window.addEventListener('scroll', update, true);

    return () => {
      document.removeEventListener('selectionchange', update);
      document.removeEventListener('mouseup', update);
      document.removeEventListener('keyup', update);
      document.removeEventListener('keydown', handleKeyDown);
      window.removeEventListener('resize', update);
      window.removeEventListener('scroll', update, true);
    };
  }, [containerRef, disabled, onQuote, onSideQuestion]);

  return { selection: disabled ? null : selection, clearSelection };
}

export interface SelectionToolbarProps {
  selection: SelectionSnapshot | null;
  onQuote: (snapshot: SelectionSnapshot) => void;
  onSideQuestion: (snapshot: SelectionSnapshot) => void;
  onDismiss: () => void;
}

export const SelectionToolbar: React.FC<SelectionToolbarProps> = ({
  selection,
  onQuote,
  onSideQuestion,
  onDismiss,
}) => {
  const toolbarRef = useRef<HTMLDivElement>(null);
  const quoteBtnRef = useRef<HTMLButtonElement>(null);
  const sideBtnRef = useRef<HTMLButtonElement>(null);
  const [position, setPosition] = useState<ToolbarPosition>({
    top: 8,
    left: 8,
    placement: 'above',
  });

  const mac = isMacPlatform();
  const coarsePointer = isCoarsePointer();
  const quoteShortcut = mac ? '⌘L' : 'Ctrl+L';
  const sideShortcut = mac ? '⌘E' : 'Ctrl+E';

  useLayoutEffect(() => {
    if (!selection) return;
    const measured = toolbarRef.current?.getBoundingClientRect();
    const size =
      measured && measured.width > 0 && measured.height > 0
        ? { width: measured.width, height: measured.height }
        : DEFAULT_TOOLBAR_SIZE;
    setPosition(
      clampToolbarPosition(
        selection.rect,
        size,
        {
          width: window.innerWidth,
          height: window.innerHeight,
        },
        undefined,
        undefined,
        coarsePointer,
      ),
    );
  }, [selection, coarsePointer]);

  if (!selection) return null;

  const handleToolbarKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      onDismiss();
      return;
    }
    if (e.key === 'ArrowRight' || e.key === 'ArrowLeft') {
      e.preventDefault();
      if (document.activeElement === quoteBtnRef.current) {
        sideBtnRef.current?.focus();
      } else {
        quoteBtnRef.current?.focus();
      }
    }
  };

  return (
    <div
      ref={toolbarRef}
      role="toolbar"
      aria-label="Selection actions"
      className="qs-toolbar"
      data-placement={position.placement}
      style={{ top: `${position.top}px`, left: `${position.left}px` }}
      onKeyDown={handleToolbarKeyDown}
    >
      <button
        ref={quoteBtnRef}
        type="button"
        className="qs-toolbar-btn"
        aria-label={coarsePointer ? 'Quote selection' : `Quote selection (${quoteShortcut})`}
        onMouseDown={(e) => e.preventDefault()}
        onClick={() => {
          onQuote(selection);
          onDismiss();
        }}
      >
        <span>Quote</span>
        {!coarsePointer && <kbd className="qs-kbd">{quoteShortcut}</kbd>}
      </button>
      <button
        ref={sideBtnRef}
        type="button"
        className="qs-toolbar-btn"
        aria-label={
          coarsePointer
            ? 'Side Question about selection'
            : `Side Question about selection (${sideShortcut})`
        }
        onMouseDown={(e) => e.preventDefault()}
        onClick={() => {
          onSideQuestion(selection);
          onDismiss();
        }}
      >
        <span>Side Question</span>
        {!coarsePointer && <kbd className="qs-kbd">{sideShortcut}</kbd>}
      </button>
    </div>
  );
};

export interface UseMessageLongPressOptions {
  onOpenMenu: (message: MessageRef) => void;
  onTap?: () => void;
}

/**
 * Reuses `useLongPress` so mobile press-and-hold (or context menu) opens the
 * accessible Quote / Side Question sheet for a message.
 *
 * Important: Do NOT attach this directly to selectable message text nodes, or
 * press-and-hold will interfere with native OS text selection. Attach it to a
 * message header/meta bar instead.
 */
// oxlint-disable-next-line react/only-export-components
export function useMessageLongPress(
  message: MessageRef,
  { onOpenMenu, onTap }: UseMessageLongPressOptions,
) {
  const bind = useLongPress();
  return bind(
    () => onOpenMenu(message),
    () => onTap?.(),
  );
}

export interface MessageQuoteActionsProps {
  message: MessageRef;
  onQuote: (message: MessageRef) => void;
  onSideQuestion: (message: MessageRef) => void;
}

/**
 * Compact visible action buttons providing full keyboard and non-long-press
 * parity for quoting or opening a side question about a message.
 */
export const MessageQuoteActions: React.FC<MessageQuoteActionsProps> = ({
  message,
  onQuote,
  onSideQuestion,
}) => {
  const label = message.messageLabel || 'message';
  return (
    <div className="qs-msg-actions" role="group" aria-label={`Actions for ${label}`}>
      <button
        type="button"
        className="qs-btn"
        aria-label={`Quote ${label}`}
        onClick={() => onQuote(message)}
      >
        Quote
      </button>
      <button
        type="button"
        className="qs-btn"
        aria-label={`Side question about ${label}`}
        onClick={() => onSideQuestion(message)}
      >
        Side question
      </button>
    </div>
  );
};
