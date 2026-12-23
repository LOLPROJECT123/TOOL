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
  filterParitySlots,
  getDesktopParityRegistry,
  nextNavIndex,
  readRecents,
  resolveInitialSlotId,
  summarizeAvailability,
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
  onBackToFirstAvailable?: () => void;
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
          <div className="dph-state-actions">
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
            {this.props.onBackToFirstAvailable && (
              <button
                type="button"
                className="dph-action-btn"
                onClick={() => {
                  this.setState({ hasError: false });
                  this.props.onBackToFirstAvailable?.();
                }}
              >
                Back to first available screen
              </button>
            )}
          </div>
        </div>
      );
    }
    return this.props.children;
  }
}

interface RecentsPanelProps {
  entry: MobileEntry;
  onPick: (itemId: string) => void;
  onRetry: () => void;
  onClose: () => void;
}

function RecentsPanel({ entry, onPick, onRetry, onClose }: RecentsPanelProps) {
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

  const handleKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      onClose();
    }
  };

  return (
    <div
      className="dph-recents-panel"
      role="region"
      aria-label={`Recent in ${entry.title}`}
      onKeyDown={handleKeyDown}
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
        <div className="dph-recents-error-wrap" role="alert">
          <p className="dph-recents-error">{state.error}</p>
          <button type="button" className="dph-action-btn" onClick={onRetry}>
            Try again
          </button>
        </div>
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
  const [filterQuery, setFilterQuery] = useState('');
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [selectedItems, setSelectedItems] = useState<Record<string, string | null>>({});
  const [recentsOpenFor, setRecentsOpenFor] = useState<string | null>(null);
  const [recentsAttempt, setRecentsAttempt] = useState(0);
  const [retryCount, setRetryCount] = useState(0);

  const navRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const drawerToggleRef = useRef<HTMLButtonElement | null>(null);
  const recentsButtonRef = useRef<HTMLButtonElement | null>(null);
  const paneTitleRef = useRef<HTMLHeadingElement | null>(null);

  const activeId =
    selection.initialScreenId === initialScreenId
      ? selection.id
      : resolveInitialSlotId(slots, initialScreenId);

  const visibleSlots = useMemo(
    () => filterParitySlots(slots, filterQuery),
    [slots, filterQuery],
  );
  const availability = useMemo(() => summarizeAvailability(slots), [slots]);
  const firstAvailableSlot = useMemo(
    () => slots.find((slot) => slot.available) ?? null,
    [slots],
  );

  const activeSlot = slots.find((slot) => slot.id === activeId) ?? slots[0] ?? null;
  const activeEntry = activeSlot?.entry ?? null;
  const activeItemId = activeSlot ? (selectedItems[activeSlot.id] ?? null) : null;
  const recentsOpen = activeSlot !== null && recentsOpenFor === activeSlot.id;

  const focusDrawerToggle = () => {
    requestAnimationFrame(() => {
      drawerToggleRef.current?.focus();
    });
  };

  const closeDrawer = (returnFocus: boolean) => {
    setDrawerOpen(false);
    if (returnFocus) focusDrawerToggle();
  };

  const closeRecents = (returnFocus: boolean) => {
    setRecentsOpenFor(null);
    if (returnFocus) {
      requestAnimationFrame(() => {
        recentsButtonRef.current?.focus();
      });
    }
  };

  const selectSlot = (id: string, moveFocusToTitle = false) => {
    setSelection({ initialScreenId, id });
    setRecentsOpenFor(null);
    if (drawerOpen) {
      setDrawerOpen(false);
      focusDrawerToggle();
      return;
    }
    if (moveFocusToTitle) {
      requestAnimationFrame(() => {
        paneTitleRef.current?.focus();
      });
    }
  };

  const handleNavKeyDown = (event: KeyboardEvent<HTMLButtonElement>, index: number) => {
    const nextIndex = nextNavIndex(index, event.key, visibleSlots.length);
    if (nextIndex === null) return;
    event.preventDefault();
    const target = visibleSlots[nextIndex];
    if (!target) return;
    setSelection({ initialScreenId, id: target.id });
    setRecentsOpenFor(null);
    navRefs.current[nextIndex]?.focus();
  };

  const handleRailKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    if (event.key === 'Escape' && drawerOpen) {
      event.preventDefault();
      closeDrawer(true);
    }
  };

  const handlePickRecent = (itemId: string) => {
    if (!activeSlot) return;
    setSelectedItems((prev) => ({ ...prev, [activeSlot.id]: itemId }));
    closeRecents(true);
  };

  const handleBackToFirstAvailable =
    firstAvailableSlot && firstAvailableSlot.id !== activeSlot?.id
      ? () => selectSlot(firstAvailableSlot.id, true)
      : undefined;

  const ActiveComponent = activeEntry?.Component ?? null;

  return (
    <section className="dph-shell" aria-label="Workspace parity hub">
      <div className="dph-mobile-bar">
        <button
          ref={drawerToggleRef}
          type="button"
          className="dph-drawer-toggle"
          aria-expanded={drawerOpen}
          aria-controls="dph-rail-panel"
          onClick={() => setDrawerOpen((prev) => !prev)}
        >
          <ParityIcon path="M4 7h16M4 12h16M4 17h16" />
          <span>Screens</span>
        </button>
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

      <nav
        id="dph-rail-panel"
        className={`dph-rail${drawerOpen ? ' is-open' : ''}`}
        aria-label="Workspace screens"
        onKeyDown={handleRailKeyDown}
      >
        <div className="dph-rail-header">
          <div className="dph-rail-heading">
            <h2 className="dph-rail-title">Workspace</h2>
            <p className="dph-summary" aria-live="polite">
              {availability.label}
            </p>
          </div>
          {onClose && (
            <button
              type="button"
              className="dph-icon-btn dph-desktop-close"
              onClick={onClose}
              aria-label="Close workspace"
              title="Close workspace"
            >
              <ParityIcon path="M6 6l12 12M18 6 6 18" />
            </button>
          )}
        </div>

        <div className="dph-filter-wrap">
          <input
            type="search"
            className="dph-filter-input"
            aria-label="Filter screens"
            placeholder="Filter screens…"
            value={filterQuery}
            onChange={(event) => setFilterQuery(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Escape' && filterQuery) {
                event.stopPropagation();
                setFilterQuery('');
              }
            }}
          />
        </div>

        {visibleSlots.length === 0 ? (
          <div className="dph-empty-filter" role="status">
            <p className="dph-state-body">No matching screens.</p>
            <button
              type="button"
              className="dph-action-btn"
              onClick={() => setFilterQuery('')}
            >
              Clear filter
            </button>
          </div>
        ) : (
          <ul className="dph-nav-list">
            {visibleSlots.map((slot, index) => {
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
        )}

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
                <h1 ref={paneTitleRef} tabIndex={-1} className="dph-pane-title">
                  {activeSlot.title}
                </h1>
                {!activeSlot.available && (
                  <span className="dph-status-pill">Unavailable</span>
                )}
              </div>

              {activeEntry?.recents && (
                <div className="dph-recents-anchor">
                  <button
                    ref={recentsButtonRef}
                    type="button"
                    className="dph-action-btn"
                    aria-expanded={recentsOpen}
                    onClick={() =>
                      setRecentsOpenFor((prev) =>
                        prev === activeSlot.id ? null : activeSlot.id,
                      )
                    }
                    onKeyDown={(event) => {
                      if (event.key === 'Escape' && recentsOpen) {
                        event.preventDefault();
                        closeRecents(true);
                      }
                    }}
                  >
                    Recent
                  </button>
                  {recentsOpen && (
                    <RecentsPanel
                      key={`${activeEntry.id}:${recentsAttempt}`}
                      entry={activeEntry}
                      onPick={handlePickRecent}
                      onRetry={() => setRecentsAttempt((count) => count + 1)}
                      onClose={() => closeRecents(true)}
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
                  onBackToFirstAvailable={handleBackToFirstAvailable}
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
