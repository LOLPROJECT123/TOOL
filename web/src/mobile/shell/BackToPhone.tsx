import { switchLayout } from './layout';

/** Shown over the full layout only after the owner left the phone layout. */
export function BackToPhone() {
  return (
    <button
      type="button"
      onClick={() => switchLayout('mobile')}
      style={{
        position: 'fixed',
        right: 12,
        bottom: 'calc(72px + env(safe-area-inset-bottom, 0px))',
        zIndex: 1000,
        minHeight: 44,
        padding: '8px 16px',
        borderRadius: 999,
        border: '1px solid var(--border-strong)',
        background: 'var(--bg-surface)',
        color: 'var(--text-primary)',
        boxShadow: 'var(--shadow-md)',
      }}
    >
      Phone layout
    </button>
  );
}
