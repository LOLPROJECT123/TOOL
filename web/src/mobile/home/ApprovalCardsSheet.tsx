import { useCallback, useEffect, useRef, useState } from 'react';
import { Icon } from '../shell/icons';
import { ICONS } from '../shell/iconPaths';
import { switchLayout } from '../shell/layout';
import { getJson, messageOf, postJson } from '../shell/reach';
import {
  buildDecidePayload,
  parsePhoneApprovals,
  type ApprovalDecision,
  type PhoneApprovalCard,
} from './approvalCards';

interface ApprovalCardsSheetProps {
  onClose: () => void;
  onDecided: () => void;
}

type LoadState =
  | { kind: 'loading' }
  | { kind: 'error'; message: string }
  | { kind: 'ready'; cards: PhoneApprovalCard[] };

/**
 * In-place mobile review sheet for pending approval cards.
 * Single-use codes live strictly in React component state and are cleared on
 * submit, close, and unmount.
 */
export function ApprovalCardsSheet({ onClose, onDecided }: ApprovalCardsSheetProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const mountedRef = useRef(true);
  const seqRef = useRef(0);

  const [loadState, setLoadState] = useState<LoadState>({ kind: 'loading' });
  const [codes, setCodes] = useState<Record<string, string>>({});
  const [busyId, setBusyId] = useState<string | null>(null);
  const [cardErrors, setCardErrors] = useState<Record<string, string>>({});
  const [statusMessage, setStatusMessage] = useState<string | null>(null);

  const loadApprovals = useCallback(async () => {
    const mine = ++seqRef.current;
    setLoadState({ kind: 'loading' });
    try {
      const data = await getJson<unknown>('/api/phone/approvals', 'Could not load pending approvals.');
      const parsed = parsePhoneApprovals(data);
      if (!parsed) throw new Error('unreadable');
      if (mountedRef.current && mine === seqRef.current) {
        setLoadState({ kind: 'ready', cards: parsed });
      }
    } catch (e) {
      if (mountedRef.current && mine === seqRef.current) {
        setLoadState({ kind: 'error', message: messageOf(e, 'Could not load pending approvals.') });
      }
    }
  }, []);

  useEffect(() => {
    mountedRef.current = true;
    const dialog = dialogRef.current;
    const before = document.activeElement as HTMLElement | null;
    if (dialog && !dialog.open) dialog.showModal();
    void loadApprovals();
    return () => {
      mountedRef.current = false;
      setCodes({});
      const active = document.activeElement;
      const wasInside = !active || active === document.body || !!dialog?.contains(active);
      if (dialog?.open) dialog.close();
      if (wasInside && before && before.isConnected && typeof before.focus === 'function') before.focus();
    };
  }, [loadApprovals]);

  const handleClose = useCallback(() => {
    setCodes({});
    onClose();
  }, [onClose]);

  const handleCodeChange = (cardId: string, value: string) => {
    setCodes((prev) => ({ ...prev, [cardId]: value }));
    setCardErrors((prev) => {
      if (!prev[cardId]) return prev;
      const next = { ...prev };
      delete next[cardId];
      return next;
    });
  };

  const submitDecision = async (card: PhoneApprovalCard, decision: ApprovalDecision) => {
    if (busyId) return;
    const rawCode = codes[card.id] ?? '';
    const built = buildDecidePayload(card, rawCode, decision);
    // Clear single-use code immediately on submit.
    setCodes((prev) => {
      const next = { ...prev };
      delete next[card.id];
      return next;
    });
    if (!built.ok) {
      setCardErrors((prev) => ({ ...prev, [card.id]: built.error }));
      return;
    }

    setBusyId(card.id);
    setStatusMessage(null);
    setCardErrors((prev) => {
      const next = { ...prev };
      delete next[card.id];
      return next;
    });

    try {
      await getJson<unknown>(
        `/api/phone/approvals/${encodeURIComponent(card.id)}/decide`,
        'Could not record decision. Nothing was decided.',
        postJson(built.payload),
      );
      if (!mountedRef.current) return;
      setStatusMessage(decision === 'approved' ? 'Approval recorded.' : 'Denial recorded.');
      onDecided();
      await loadApprovals();
    } catch (e) {
      if (!mountedRef.current) return;
      setCardErrors((prev) => ({
        ...prev,
        [card.id]: messageOf(e, 'Could not record decision. Nothing was decided.'),
      }));
    } finally {
      if (mountedRef.current) setBusyId(null);
    }
  };

  const cards = loadState.kind === 'ready' ? loadState.cards : [];

  return (
    <dialog
      ref={dialogRef}
      role="dialog"
      aria-modal="true"
      aria-label="Pending approvals"
      className="m-sheet"
      onCancel={(e) => {
        e.preventDefault();
        handleClose();
      }}
      onKeyDown={(e) => {
        if (e.key === 'Escape') {
          e.preventDefault();
          handleClose();
        }
      }}
      onClick={(e) => {
        if (e.target === dialogRef.current) handleClose();
      }}
    >
      <div className="m-sheet-body">
        <header className="m-sheet-head">
          <h2>Pending approvals</h2>
          <button type="button" className="m-icon" onClick={handleClose} aria-label="Close">
            <Icon path={ICONS.close} />
          </button>
        </header>

        <div className="m-scroll">
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: '0.5rem', marginBottom: '0.75rem' }}>
            <button
              type="button"
              className="m-pill"
              disabled={loadState.kind === 'loading' || busyId !== null}
              onClick={() => void loadApprovals()}
            >
              Refresh
            </button>
            <button type="button" className="m-text-button" onClick={() => switchLayout('full')}>
              Open full layout
            </button>
          </div>

          <p className="m-meta" style={{ marginBottom: '0.75rem' }}>
            Questions and secret requests are not shown here. Use the full layout for those.
          </p>

          {statusMessage && (
            <p role="status" className="m-note">
              {statusMessage}
            </p>
          )}

          {loadState.kind === 'loading' && <p>Loading pending approvals…</p>}

          {loadState.kind === 'error' && (
            <p role="alert" className="m-problem">
              {loadState.message}
            </p>
          )}

          {loadState.kind === 'ready' && cards.length === 0 && <p>No pending approvals.</p>}

          {loadState.kind === 'ready' && cards.length > 0 && (
            <ul className="m-rows" aria-label="Approval requests">
              {cards.map((card) => {
                const code = codes[card.id] ?? '';
                const hasCode = code.trim().length > 0;
                const isBusy = busyId !== null;
                const cardError = cardErrors[card.id];
                const sessionLabel = card.session.title || card.session.id;

                return (
                  <li
                    key={card.id}
                    style={{
                      border: '1px solid var(--border)',
                      borderRadius: '1rem',
                      padding: '0.75rem',
                      marginBottom: '0.75rem',
                      background: 'var(--bg-surface-subtle)',
                    }}
                  >
                    <p style={{ fontWeight: 600, marginTop: 0, overflowWrap: 'anywhere' }}>{card.summary}</p>

                    <div className="m-meta" style={{ marginBottom: '0.5rem' }}>
                      <span>Risk: {card.risk}</span>
                      <span>Chat: {sessionLabel}</span>
                      {card.workspace && <span>Workspace: {card.workspace}</span>}
                      {card.requested_by && <span>Requested by: {card.requested_by}</span>}
                      <span>Expires: {card.expires_at}</span>
                    </div>

                    {card.binding_note && (
                      <p className="m-meta" style={{ marginBottom: '0.5rem' }}>
                        {card.binding_note}
                      </p>
                    )}

                    {!card.can_approve_here && card.note && (
                      <p className="m-problem" style={{ marginBottom: '0.5rem' }}>
                        {card.note}
                      </p>
                    )}

                    <label style={{ display: 'block', marginBottom: '0.5rem' }}>
                      <span className="m-meta" style={{ display: 'block', marginBottom: '0.25rem' }}>
                        Single-use approval code
                      </span>
                      <input
                        type="password"
                        autoComplete="off"
                        autoCorrect="off"
                        autoCapitalize="none"
                        spellCheck={false}
                        placeholder="Enter approval code"
                        value={code}
                        disabled={isBusy}
                        onChange={(e) => handleCodeChange(card.id, e.target.value)}
                        style={{
                          width: '100%',
                          padding: '0.5rem 0.75rem',
                          borderRadius: '0.75rem',
                          border: '1px solid var(--border)',
                          background: 'var(--bg-surface)',
                          boxSizing: 'border-box',
                        }}
                      />
                    </label>

                    {cardError && (
                      <p role="alert" className="m-problem" style={{ marginBottom: '0.5rem' }}>
                        {cardError}
                      </p>
                    )}

                    <div style={{ display: 'flex', flexWrap: 'wrap', gap: '0.5rem' }}>
                      <button
                        type="button"
                        className="m-pill m-strong"
                        disabled={!card.can_approve_here || !hasCode || isBusy}
                        onClick={() => void submitDecision(card, 'approved')}
                      >
                        {busyId === card.id ? 'Sending…' : 'Approve'}
                      </button>
                      <button
                        type="button"
                        className="m-pill"
                        disabled={!hasCode || isBusy}
                        onClick={() => void submitDecision(card, 'denied')}
                      >
                        Deny
                      </button>
                    </div>
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      </div>
    </dialog>
  );
}
