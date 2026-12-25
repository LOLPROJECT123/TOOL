import { useEffect, useId, useRef } from 'react';
import type { ReactNode } from 'react';
import { Icon } from './icons';
import { ICONS } from './iconPaths';

/** A panel over the screen. The browser's dialog traps focus and takes Escape. */
export function Sheet({ title, onClose, side, children }: { title: string; onClose: () => void; side?: boolean; children: ReactNode }) {
  const ref = useRef<HTMLDialogElement>(null);
  const heading = useId();
  useEffect(() => {
    const dialog = ref.current;
    const before = document.activeElement as HTMLElement | null;
    if (dialog && !dialog.open) dialog.showModal();
    return () => {
      const active = document.activeElement;
      const wasInside = !active || active === document.body || !!dialog?.contains(active);
      if (dialog?.open) dialog.close();
      if (wasInside && before && before.isConnected && typeof before.focus === 'function') before.focus();
    };
  }, []);
  return (
    <dialog
      ref={ref}
      className={side ? 'm-sheet m-side' : 'm-sheet'}
      aria-labelledby={heading}
      onCancel={(e) => {
        e.preventDefault();
        onClose();
      }}
      onClick={(e) => {
        // A tap on the dimmed area outside the panel.
        if (e.target === ref.current) onClose();
      }}
    >
      <div className="m-sheet-body">
        <header className="m-sheet-head">
          <h2 id={heading}>{title}</h2>
          <button type="button" className="m-icon" onClick={onClose} aria-label="Close">
            <Icon path={ICONS.close} />
          </button>
        </header>
        {children}
      </div>
    </dialog>
  );
}
