import {
  Component,
  Suspense,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type ReactNode,
} from 'react';
import {
  getDesktopParityRegistry,
  nextNavIndex,
  readRecents,
  resolveInitialSlotId,
  type MobileEntry,
  type ParitySlot,
  type Recent,
} from './registry.ts';
import './parity.css';

export interface DesktopParityHubProps {
  /** Screen id to open first (falls back to first available, then first canonical). */
  initialScreenId?: string;
  /** Optional callback to return to the main desktop chat view. */
  onClose?: () => void;
  /** Optional override for tests or custom embedding. */
  slots?: ParitySlot[];
  /** Optional registry discovery problems to display quietly. */
  problems?: string[];
}

function ParityIcon({ path }: { path: string }) {
  return (
    <svg
      className="dph-icon"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.9"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
    >
      <path d={path} />
    </svg>
  );
}

interface ErrorBoundaryProps {
  title: string;
  onRetry: () => void;
  children: ReactNode;
}

interface ErrorBoundaryState {
  hasError: boolean;
}

class ScreenErrorBoundary extends Component<ErrorBoundaryProps, ErrorBoundaryState> {
  state: ErrorBoundaryState = { hasError: false };

  static getDerivedStateFromError(): ErrorBoundaryState {
    return { hasError: true };
  }

  render() {
    if (this.state.hasError) {
      return (
        <div className="dph-state-card" role="alert">
          <h3 className="dph-state-title">{this.props.title} ran into a problem</h3>
          <p className="dph-state-body">
            This screen could not be displayed right now. The rest of the app is unaffected.
          </p>
          <button
            type="button"
            className="dph-action-btn"
            onClick={() => {
              this.setState({ hasError: false });
              this.props.onRetry();
            }}
          >
            Try again
          </button>
        </div>
      );
    }
    return this.props.children;
  }
}

interface RecentsPanelProps {
  entry: MobileEntry;
  onPick: (itemId: string) => void;
  onClose: () => void;
}

function RecentsPanel({ entry, onPick, onClose }: RecentsPanelProps) {
  const [state, setState] = useState<{
    loading: boolean;
    items: Recent[];
    error: string | null;
  }>({ loading: true, items: [], error: null });

  useEffect(() => {
    let stale = false;
    readRecents(entry).then(
      (items) => {
        if (!stale) setState({ loading: false, items, error: null });
      },
      () => {
        if (!stale) {
          setState({
            loading: false,
            items: [],
            error: 'Could not load recent items.',
          });
        }
      },
    );
    return () => {
      stale = true;
    };
  }, [entry]);

  return (
    <div
      className="dph-recents-panel"
      role="region"
      aria-label={`Recent in ${entry.title}`}
    >
      <div className="dph-recents-header">
        <span className="dph-recents-title">Recent in {entry.title}</span>
        <button
          type="button"
          className="dph-icon-btn"
          onClick={onClose}
          aria-label="Close recent items"
        >
          <ParityIcon path="M6 6l12 12M18 6 6 18" />
        </button>
      </div>
      {state.loading && (
        <p className="dph-recents-note" role="status">
          Loading…
        </p>
      )}
      {!state.loading && state.error && (
        <p className="dph-recents-error" role="alert">
          {state.error}
        </p>
      )}
      {!state.loading && !state.error && state.items.length === 0 && (
        <p className="dph-recents-note">Nothing recent yet.</p>
      )}
      {!state.loading && !state.error && state.items.length > 0 && (
        <ul className="dph-recents-list">
          {state.items.map((item) => (
            <li key={item.id}>
              <button
                type="button"
                className="dph-recent-item"
                onClick={() => onPick(item.id)}
              >
                {item.title}
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

/**
 * Self-contained desktop/web parity workspace that auto-discovers and mounts
 * mobile `entry.tsx` screen modules without duplicating screen logic.
 */
export function DesktopParityHub({
  initialScreenId,
  onClose,
  slots: slotsProp,
  problems: problemsProp,
}: DesktopParityHubProps) {
  const registry = useMemo(() => {
    if (slotsProp) {
      return { slots: slotsProp, problems: problemsProp ?? [] };
    }
    return getDesktopParityRegistry();
  }, [slotsProp, problemsProp]);

  const { slots, problems } = registry;
  const [selection, setSelection] = useState<{
    initialScreenId: string | undefined;
    id: string;
  }>(() => ({
    initialScreenId,
    id: resolveInitialSlotId(slots, initialScreenId),
  }));
  const [selectedItems, setSelectedItems] = useState<Record<string, string | null>>({});
  const [recentsOpenFor, setRecentsOpenFor] = useState<string | null>(null);
  const [retryCount, setRetryCount] = useState(0);
  const navRefs = useRef<Array<HTMLButtonElement | null>>([]);

  const activeId =
    selection.initialScreenId === initialScreenId
      ? selection.id
      : resolveInitialSlotId(slots, initialScreenId);

  const activeSlot = slots.find((slot) => slot.id === activeId) ?? slots[0] ?? null;
  const activeEntry = activeSlot?.entry ?? null;
  const activeItemId = activeSlot ? (selectedItems[activeSlot.id] ?? null) : null;
  const recentsOpen = activeSlot !== null && recentsOpenFor === activeSlot.id;

  const selectSlot = (id: string) => {
    setSelection({ initialScreenId, id });
    setRecentsOpenFor(null);
  };

  const handleNavKeyDown = (event: KeyboardEvent<HTMLButtonElement>, index: number) => {
    const nextIndex = nextNavIndex(index, event.key, slots.length);
    if (nextIndex === null) return;
    event.preventDefault();
    const target = slots[nextIndex];
    if (!target) return;
    selectSlot(target.id);
    navRefs.current[nextIndex]?.focus();
  };

  const handlePickRecent = (itemId: string) => {
    if (!activeSlot) return;
    setSelectedItems((prev) => ({ ...prev, [activeSlot.id]: itemId }));
    setRecentsOpenFor(null);
  };

  const ActiveComponent = activeEntry?.Component ?? null;

  return (
    <section className="dph-shell" aria-label="Workspace parity hub">
      <nav className="dph-rail" aria-label="Workspace screens">
        <div className="dph-rail-header">
          <h2 className="dph-rail-title">Workspace</h2>
          {onClose && (
            <button
              type="button"
              className="dph-icon-btn"
              onClick={onClose}
              aria-label="Close workspace"
              title="Close workspace"
            >
              <ParityIcon path="M6 6l12 12M18 6 6 18" />
            </button>
          )}
        </div>

        <ul className="dph-nav-list">
          {slots.map((slot, index) => {
            const isActive = slot.id === activeSlot?.id;
            const statusLabel = slot.available ? 'Available' : 'Not included yet';
            return (
              <li key={slot.id}>
                <button
                  ref={(el) => {
                    navRefs.current[index] = el;
                  }}
                  type="button"
                  className={`dph-nav-item${isActive ? ' is-active' : ''}`}
                  aria-current={isActive ? 'page' : undefined}
                  onClick={() => selectSlot(slot.id)}
                  onKeyDown={(event) => handleNavKeyDown(event, index)}
                >
                  <ParityIcon path={slot.icon} />
                  <span className="dph-nav-label">{slot.title}</span>
                  <span
                    className={`dph-dot${slot.available ? ' is-available' : ' is-unavailable'}`}
                    title={statusLabel}
                    aria-label={statusLabel}
                  />
                </button>
              </li>
            );
          })}
        </ul>

        {problems.length > 0 && (
          <details className="dph-problems">
            <summary className="dph-problems-summary">
              {problems.length} screen {problems.length === 1 ? 'issue' : 'issues'}
            </summary>
            <ul className="dph-problems-list">
              {problems.map((problem) => (
                <li key={problem}>{problem}</li>
              ))}
            </ul>
          </details>
        )}
      </nav>

      <main className="dph-pane">
        {activeSlot ? (
          <div className="dph-pane-inner">
            <header className="dph-pane-header">
              <div className="dph-pane-heading">
                <ParityIcon path={activeSlot.icon} />
                <h1 className="dph-pane-title">{activeSlot.title}</h1>
                {!activeSlot.available && (
                  <span className="dph-status-pill">Unavailable</span>
                )}
              </div>

              {activeEntry?.recents && (
                <div className="dph-recents-anchor">
                  <button
                    type="button"
                    className="dph-action-btn"
                    aria-expanded={recentsOpen}
                    onClick={() =>
                      setRecentsOpenFor((prev) =>
                        prev === activeSlot.id ? null : activeSlot.id,
                      )
                    }
                  >
                    Recent
                  </button>
                  {recentsOpen && (
                    <RecentsPanel
                      key={activeEntry.id}
                      entry={activeEntry}
                      onPick={handlePickRecent}
                      onClose={() => setRecentsOpenFor(null)}
                    />
                  )}
                </div>
              )}
            </header>

            <div className="dph-content">
              {!activeSlot.available || !ActiveComponent ? (
                <div className="dph-state-card" role="status">
                  <h2 className="dph-state-title">{activeSlot.title}</h2>
                  <p className="dph-state-body">Not included in this build yet.</p>
                </div>
              ) : (
                <ScreenErrorBoundary
                  key={`${activeSlot.id}:${retryCount}`}
                  title={activeSlot.title}
                  onRetry={() => setRetryCount((count) => count + 1)}
                >
                  <Suspense
                    fallback={
                      <div className="dph-loading" role="status">
                        Loading {activeSlot.title}…
                      </div>
                    }
                  >
                    <ActiveComponent key={activeSlot.id} itemId={activeItemId} />
                  </Suspense>
                </ScreenErrorBoundary>
              )}
            </div>
          </div>
        ) : (
          <div className="dph-pane-inner">
            <div className="dph-state-card" role="status">
              <p className="dph-state-body">Not included in this build yet.</p>
            </div>
          </div>
        )}
      </main>
    </section>
  );
}
