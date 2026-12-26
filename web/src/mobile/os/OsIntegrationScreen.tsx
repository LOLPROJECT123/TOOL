import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Icon } from '../shell/icons';
import { Sheet } from '../shell/Sheet';
import { getJson, messageOf } from '../shell/reach';
import { AIRPLANE_BADGE, TREATED_AS_ON, airplaneHolds, airplaneOf } from '../../components/airplane';
import { onShownAgain } from '../../components/shownAgain';
import {
  INTENT_DEFINITIONS,
  MAX_SHARE_TEXT_INPUT_LENGTH,
  MAX_SHARE_TITLE_INPUT_LENGTH,
  MAX_SHARE_URL_LENGTH,
  NOTIFICATION_ACTION_CONTRACTS,
  addWatchLaterItem,
  clearWatchLater,
  formatUntrustedShareForComposer,
  isNonNegativeWholeNumber,
  parseIntentUri,
  parseWatchLaterStorage,
  removeWatchLaterItem,
  sanitizeSharePayload,
  type DeviceScope,
  type ShareSourceKind,
  type WatchLaterItem,
} from './intents';

interface ScreenProps {
  itemId: string | null;
}

interface Lane {
  key: string;
  count: number;
}

interface PhoneApprovalSummary {
  id: string;
  summary: string;
  risk: string;
  can_approve_here: boolean;
}

const WATCH_LATER_KEY = 'harness-mobile-watch-later';

const ICON_PATHS = {
  shield: 'M12 3l7 3v6c0 4.5-3 7.5-7 9-4-1.5-7-4.5-7-9V6l7-3Z',
  link: 'M10 13a5 5 0 0 0 7.1 0l2.1-2.1a5 5 0 0 0-7.1-7.1L10.8 5M14 11a5 5 0 0 0-7.1 0l-2.1 2.1a5 5 0 0 0 7.1 7.1L13.2 19',
  share: 'M12 16V4M8 8l4-4 4 4M4 15v4a1 1 0 0 0 1 1h14a1 1 0 0 0 1-1v-4',
  bell: 'M18 8a6 6 0 0 0-12 0c0 7-3 7-3 7h18s-3 0-3-7ZM10 19a2 2 0 0 0 4 0',
  trash: 'M4 7h16M10 11v6M14 11v6M6 7l1 13a1 1 0 0 0 1 1h8a1 1 0 0 0 1-1l1-13M9 7V4h6v3',
} as const;

type WidgetCountState =
  | { kind: 'loading' }
  | { kind: 'ok'; waiting: number; working: number }
  | { kind: 'error'; message: string };

type ApprovalsState =
  | { kind: 'loading' }
  | { kind: 'ok'; items: PhoneApprovalSummary[] }
  | { kind: 'error'; message: string };

type LocalOnlyState =
  | { kind: 'loading' }
  | { kind: 'ok'; enabled: boolean; airplane: boolean }
  | { kind: 'error'; message: string };

function readInitialWatchLater(): WatchLaterItem[] {
  try {
    return parseWatchLaterStorage(localStorage.getItem(WATCH_LATER_KEY));
  } catch {
    return [];
  }
}

function isNativeTauri(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

function scopeLabel(scope: DeviceScope): string {
  switch (scope) {
    case 'read_approvals':
      return 'Read approvals';
    case 'decide_approvals':
      return 'Decide approvals';
    case 'needs_new_scope':
      return 'Needs a new narrow scope';
  }
}

export default function OsIntegrationScreen({ itemId: _itemId }: ScreenProps) {
  const [widgetState, setWidgetState] = useState<WidgetCountState>({ kind: 'loading' });
  const [approvalsState, setApprovalsState] = useState<ApprovalsState>({ kind: 'loading' });
  const [localOnlyState, setLocalOnlyState] = useState<LocalOnlyState>({ kind: 'loading' });
  const [watchLater, setWatchLater] = useState<WatchLaterItem[]>(readInitialWatchLater);
  const [storageWarning, setStorageWarning] = useState<string>('');

  // Share-sheet preview state
  const [shareOpen, setShareOpen] = useState(false);
  const [shareKind, setShareKind] = useState<ShareSourceKind>('url');
  const [shareTitle, setShareTitle] = useState('');
  const [shareUrl, setShareUrl] = useState('');
  const [shareText, setShareText] = useState('');
  const [routeNotice, setRouteNotice] = useState('');
  const [routeError, setRouteError] = useState(false);

  const mountedRef = useRef(true);
  const loadSeqRef = useRef(0);

  // Link tester sheet state
  const [validatorOpen, setValidatorOpen] = useState(false);
  const [uriInput, setUriInput] = useState('harness://intent/quick_ask');

  const nativeShell = useMemo(() => isNativeTauri(), []);

  const fetchStatus = useCallback(async () => {
    const [lanesResult, approvalsResult, localOnlyResult] = await Promise.allSettled([
      getJson<{ lanes: Lane[] }>('/api/inbox/lanes', 'Could not read waiting items.'),
      getJson<{ approvals?: PhoneApprovalSummary[] } | PhoneApprovalSummary[]>(
        '/api/phone/approvals',
        'Could not check pending approvals.',
      ),
      getJson<{ enabled?: unknown }>('/api/settings/local-only', 'Could not read Local Only setting.'),
    ]);

    const nextWidget: WidgetCountState = (() => {
      if (lanesResult.status === 'fulfilled') {
        const lanes = Array.isArray(lanesResult.value.lanes) ? lanesResult.value.lanes : [];
        const waiting = lanes.find((l) => l.key === 'waiting')?.count;
        const working = lanes.find((l) => l.key === 'working')?.count;
        if (!isNonNegativeWholeNumber(waiting) || !isNonNegativeWholeNumber(working)) {
          return { kind: 'error', message: 'Waiting count could not be read.' };
        }
        return { kind: 'ok', waiting, working };
      }
      return {
        kind: 'error',
        message: messageOf(lanesResult.reason, 'Could not read waiting items.'),
      };
    })();

    const nextApprovals: ApprovalsState = (() => {
      if (approvalsResult.status === 'fulfilled') {
        const raw = approvalsResult.value;
        if (Array.isArray(raw)) return { kind: 'ok', items: raw };
        if (raw && typeof raw === 'object' && Array.isArray(raw.approvals)) {
          return { kind: 'ok', items: raw.approvals };
        }
        return { kind: 'error', message: 'Pending approvals could not be read.' };
      }
      return {
        kind: 'error',
        message: messageOf(approvalsResult.reason, 'Could not check pending approvals.'),
      };
    })();

    const nextLocalOnly: LocalOnlyState = (() => {
      if (localOnlyResult.status === 'fulfilled') {
        const enabled = localOnlyResult.value?.enabled;
        // Held by Airplane Mode alone, the Local Only lock itself is off.
        const held = airplaneHolds(localOnlyResult.value);
        const airplane = airplaneOf(localOnlyResult.value) === 'on';
        // Without both answers it is not said to be off.
        if (typeof enabled === 'boolean' && airplaneOf(localOnlyResult.value) !== 'unreadable') return { kind: 'ok', enabled: enabled && !held, airplane };
        return { kind: 'error', message: 'Local Only setting could not be read.' };
      }
      return {
        kind: 'error',
        message: messageOf(localOnlyResult.reason, 'Could not read Local Only setting.'),
      };
    })();

    return { nextWidget, nextApprovals, nextLocalOnly };
  }, []);

  const loadStatus = useCallback(async () => {
    const seq = ++loadSeqRef.current;
    setWidgetState({ kind: 'loading' });
    setApprovalsState({ kind: 'loading' });
    setLocalOnlyState({ kind: 'loading' });
    const { nextWidget, nextApprovals, nextLocalOnly } = await fetchStatus();
    if (!mountedRef.current || seq !== loadSeqRef.current) return;
    setWidgetState(nextWidget);
    setApprovalsState(nextApprovals);
    setLocalOnlyState(nextLocalOnly);
  }, [fetchStatus]);

  useEffect(() => {
    let cancelled = false;
    mountedRef.current = true;
    void Promise.resolve().then(() => {
      if (cancelled || !mountedRef.current) return;
      void loadStatus();
    });
    return () => {
      cancelled = true;
      mountedRef.current = false;
      loadSeqRef.current += 1;
    };
  }, [loadStatus]);

  // Shown again: what was read before being away is not current.
  useEffect(() => onShownAgain(() => void loadStatus()), [loadStatus]);

  const persistWatchLater = (next: WatchLaterItem[]): boolean => {
    try {
      localStorage.setItem(WATCH_LATER_KEY, JSON.stringify(next));
      setWatchLater(next);
      setStorageWarning('');
      return true;
    } catch {
      setStorageWarning('This phone refused to save Watch Later items.');
      return false;
    }
  };

  const clearRouteFeedback = () => {
    setRouteNotice('');
    setRouteError(false);
  };

  const openShareSheet = () => {
    clearRouteFeedback();
    setShareOpen(true);
  };

  const closeShareSheet = () => {
    clearRouteFeedback();
    setShareOpen(false);
  };

  const sanitizedPreview = useMemo(
    () =>
      sanitizeSharePayload({
        kind: shareKind,
        title: shareTitle,
        url: shareKind === 'url' ? shareUrl : undefined,
        text: shareText,
      }),
    [shareKind, shareTitle, shareUrl, shareText],
  );

  const composerPrefillPreview = useMemo(
    () => formatUntrustedShareForComposer(sanitizedPreview),
    [sanitizedPreview],
  );

  const parsedUri = useMemo(() => parseIntentUri(uriInput), [uriInput]);

  const handleSaveWatchLater = () => {
    const next = addWatchLaterItem(watchLater, sanitizedPreview);
    const saved = persistWatchLater(next);
    if (saved) {
      setRouteError(false);
      setRouteNotice('Saved to Watch Later on this phone only.');
    } else {
      setRouteError(true);
      setRouteNotice('This phone refused to save this item to Watch Later.');
    }
  };

  const sectionCardStyle = {
    border: '1px solid var(--border)',
    borderRadius: '1.25rem',
    background: 'var(--bg-surface-subtle)',
    padding: '0.875rem',
    marginBottom: '0.875rem',
  } as const;

  const badgeStyle = {
    display: 'inline-block',
    padding: '0.125rem 0.5rem',
    borderRadius: '999px',
    border: '1px solid var(--border)',
    background: 'var(--bg-surface)',
    color: 'var(--text-secondary)',
    fontSize: '0.75rem',
    fontWeight: 600,
  } as const;

  const codeStyle = {
    fontFamily: 'var(--font-mono)',
    fontSize: '0.8125rem',
    color: 'var(--accent-text)',
    overflowWrap: 'anywhere',
  } as const;

  return (
    <div style={{ paddingBottom: '1.5rem' }}>
      <p style={{ color: 'var(--text-secondary)', marginTop: 0 }}>
        None of this works yet — this page shows the plan. Watch Later works on this phone only.
      </p>

      {storageWarning && (
        <p className="m-problem" role="alert">
          {storageWarning}
        </p>
      )}

      {/* Home Widget Preview */}
      <h2 className="m-subhead">Home Widget</h2>
      <section style={sectionCardStyle} aria-label="Home widget preview">
        <div
          style={{
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: '0.5rem',
            flexWrap: 'wrap',
            marginBottom: '0.5rem',
          }}
        >
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: '0.375rem', fontWeight: 600 }}>
            <Icon path={ICON_PATHS.shield} size={18} />
            Widget Preview
          </span>
          <span style={badgeStyle}>{nativeShell ? 'App shell (not wired yet)' : 'Mobile web (not available yet)'}</span>
        </div>

        <div
          style={{
            border: '1px solid var(--border)',
            borderRadius: '1rem',
            background: 'var(--bg-surface)',
            padding: '0.875rem',
            marginBottom: '0.75rem',
          }}
        >
          {widgetState.kind === 'loading' ? (
            <p style={{ margin: 0, color: 'var(--text-muted)' }}>Checking waiting items…</p>
          ) : widgetState.kind === 'error' ? (
            <p className="m-problem" role="alert" style={{ margin: 0 }}>
              {widgetState.message}
            </p>
          ) : (
            <p style={{ margin: 0 }}>
              <strong>{widgetState.waiting}</strong> waiting for you · <strong>{widgetState.working}</strong> working
            </p>
          )}
          <p role="status" style={{ margin: '0.375rem 0 0', fontSize: '0.875rem', color: 'var(--text-muted)' }}>
            Local Only lock:{' '}
            {localOnlyState.kind === 'loading'
              ? TREATED_AS_ON
              : localOnlyState.kind === 'error'
                ? `${TREATED_AS_ON}. ${localOnlyState.message}`
                : localOnlyState.enabled
                  ? 'On (read-only)'
                  : 'Off (read-only)'}
          </p>
          {localOnlyState.kind === 'ok' && localOnlyState.airplane && (
            <p style={{ margin: '0.375rem 0 0', fontSize: '0.875rem', color: 'var(--text-muted)' }}>{AIRPLANE_BADGE}</p>
          )}
        </div>

        <div style={{ display: 'flex', flexWrap: 'wrap', gap: '0.5rem' }}>
          <button type="button" className="m-pill m-strong" onClick={openShareSheet}>
            <Icon path={ICON_PATHS.share} size={18} />
            <span>Try Watch Later</span>
          </button>
          <button type="button" className="m-pill" onClick={() => void loadStatus()}>
            Refresh
          </button>
        </div>

        <p style={{ fontSize: '0.8125rem', color: 'var(--text-muted)', marginTop: '0.625rem', marginBottom: 0 }}>
          Not available yet. Home-screen widgets are not wired up on Android or iOS.
        </p>
      </section>

      {/* Shortcuts, App Intents & Tiles */}
      <h2 className="m-subhead">Shortcuts, App Intents &amp; Tiles</h2>
      <section style={sectionCardStyle} aria-label="Shortcuts and App Intents">
        <p style={{ marginTop: 0, fontSize: '0.875rem', color: 'var(--text-secondary)' }}>
          Not available yet. These links show the planned format. Links may only ask for local-only privacy and never carry sign-in details.
        </p>

        <ul className="m-rows">
          {INTENT_DEFINITIONS.map((def) => (
            <li
              key={def.action}
              style={{
                borderTop: '1px solid var(--border)',
                padding: '0.625rem 0',
              }}
            >
              <div
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: '0.5rem',
                  flexWrap: 'wrap',
                }}
              >
                <strong>{def.title}</strong>
                <span style={badgeStyle}>{scopeLabel(def.requiredScope)}</span>
              </div>
              <p style={{ margin: '0.25rem 0', fontSize: '0.875rem', color: 'var(--text-secondary)' }}>
                {def.description}
              </p>
              <div style={codeStyle}>{def.uriTemplate}</div>
              <div style={{ fontSize: '0.75rem', color: 'var(--text-muted)', marginTop: '0.25rem' }}>
                iOS: {def.iosSurface} · Android: {def.androidSurface}
              </div>
            </li>
          ))}
        </ul>

        <button
          type="button"
          className="m-pill"
          style={{ marginTop: '0.5rem' }}
          onClick={() => setValidatorOpen(true)}
        >
          <Icon path={ICON_PATHS.link} size={18} />
          <span>Test a link</span>
        </button>
      </section>

      {/* Share Sheet & Watch Later */}
      <h2 className="m-subhead">Share Sheet &amp; Watch Later</h2>
      <section style={sectionCardStyle} aria-label="Share sheet and watch later">
        <p style={{ marginTop: 0, fontSize: '0.875rem', color: 'var(--text-secondary)' }}>
          Known token shapes are removed. A link can still be private by itself. A shared link is never opened or fetched automatically.
        </p>
        <p style={{ marginTop: 0, fontSize: '0.8125rem', color: 'var(--text-muted)' }}>
          Kept on this phone only, not encrypted. Anyone who can open this browser can read it.
        </p>

        <div style={{ display: 'flex', flexWrap: 'wrap', gap: '0.5rem', marginBottom: '0.75rem' }}>
          <button type="button" className="m-pill m-strong" onClick={openShareSheet}>
            <Icon path={ICON_PATHS.share} size={18} />
            <span>Save to Watch Later</span>
          </button>
          {watchLater.length > 0 && (
            <button
              type="button"
              className="m-pill"
              onClick={() => persistWatchLater(clearWatchLater())}
            >
              Clear list
            </button>
          )}
        </div>

        {watchLater.length === 0 ? (
          <p style={{ margin: 0, fontSize: '0.875rem', color: 'var(--text-muted)' }}>
            Watch Later is empty.
          </p>
        ) : (
          <ul className="m-rows">
            {watchLater.map((item) => (
              <li
                key={item.id}
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: '0.5rem',
                  borderTop: '1px solid var(--border)',
                  padding: '0.5rem 0',
                }}
              >
                <div style={{ minWidth: 0, flex: 1 }}>
                  <div style={{ fontWeight: 600, overflowWrap: 'anywhere' }}>{item.title}</div>
                  <div style={{ fontSize: '0.75rem', color: 'var(--text-muted)', overflowWrap: 'anywhere' }}>
                    {item.kind}
                    {item.url ? ` · ${item.url}` : ''}
                  </div>
                </div>
                <button
                  type="button"
                  className="m-icon"
                  aria-label={`Remove ${item.title}`}
                  onClick={() => persistWatchLater(removeWatchLaterItem(watchLater, item.id))}
                >
                  <Icon path={ICON_PATHS.trash} size={18} />
                </button>
              </li>
            ))}
          </ul>
        )}
      </section>

      {/* Notification Actions */}
      <h2 className="m-subhead">Notifications</h2>
      <section style={sectionCardStyle} aria-label="Notification action plan">
        <div
          style={{
            display: 'flex',
            alignItems: 'center',
            gap: '0.375rem',
            fontWeight: 600,
            marginBottom: '0.375rem',
          }}
        >
          <Icon path={ICON_PATHS.bell} size={18} />
          <span>Approval notifications (planned)</span>
        </div>

        {approvalsState.kind === 'loading' ? (
          <p style={{ margin: '0 0 0.5rem', fontSize: '0.875rem', color: 'var(--text-muted)' }}>
            Checking pending approvals…
          </p>
        ) : approvalsState.kind === 'error' ? (
          <p className="m-problem" role="alert" style={{ margin: '0 0 0.5rem', fontSize: '0.875rem' }}>
            {approvalsState.message}
          </p>
        ) : (
          <p style={{ margin: '0 0 0.5rem', fontSize: '0.875rem' }}>
            <strong>{approvalsState.items.length}</strong> pending approval card
            {approvalsState.items.length === 1 ? '' : 's'} visible to this device.
          </p>
        )}

        <p style={{ marginTop: 0, fontSize: '0.8125rem', color: 'var(--text-muted)' }}>
          Notifications are off by default and not built yet. Phone pairing only covers health checks and approvals. Everything else needs a new narrow scope, and your computer sign-in is never stored on a phone.
        </p>

        <ul className="m-rows">
          {NOTIFICATION_ACTION_CONTRACTS.map((action) => (
            <li
              key={action.id}
              style={{
                borderTop: '1px solid var(--border)',
                padding: '0.5rem 0',
              }}
            >
              <div
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: '0.5rem',
                  flexWrap: 'wrap',
                }}
              >
                <strong>{action.label}</strong>
                <span style={badgeStyle}>{scopeLabel(action.requiredScope)}</span>
              </div>
              <p style={{ margin: '0.25rem 0 0', fontSize: '0.8125rem', color: 'var(--text-secondary)' }}>
                {action.notes}
              </p>
            </li>
          ))}
        </ul>
      </section>

      {/* Share-Sheet Cleaning Sheet */}
      {shareOpen && (
        <Sheet title="Save to Watch Later" onClose={closeShareSheet}>
          <div className="m-scroll">
            <div
              className="m-switch"
              role="group"
              aria-label="Share content type"
              style={{ marginBottom: '0.75rem', flexWrap: 'wrap', maxWidth: '100%', borderRadius: '1.25rem' }}
            >
              {(['url', 'text', 'file_ref'] as const).map((k) => (
                <button
                  key={k}
                  type="button"
                  aria-pressed={shareKind === k}
                  onClick={() => {
                    setShareKind(k);
                    clearRouteFeedback();
                  }}
                >
                  {k === 'file_ref' ? 'File name' : k.toUpperCase()}
                </button>
              ))}
            </div>

            <label style={{ display: 'block', marginBottom: '0.5rem', fontSize: '0.875rem', color: 'var(--text-secondary)' }}>
              Title (optional)
              <input
                type="text"
                maxLength={MAX_SHARE_TITLE_INPUT_LENGTH}
                value={shareTitle}
                onChange={(e) => {
                  setShareTitle(e.target.value);
                  clearRouteFeedback();
                }}
                placeholder="Short label"
                style={{
                  display: 'block',
                  width: '100%',
                  marginTop: '0.25rem',
                  border: '1px solid var(--border)',
                  borderRadius: '0.75rem',
                  background: 'var(--bg-surface-subtle)',
                  padding: '0.5rem 0.75rem',
                  boxSizing: 'border-box',
                }}
              />
            </label>

            {shareKind === 'url' && (
              <label style={{ display: 'block', marginBottom: '0.5rem', fontSize: '0.875rem', color: 'var(--text-secondary)' }}>
                Link
                <input
                  type="url"
                  maxLength={MAX_SHARE_URL_LENGTH}
                  value={shareUrl}
                  onChange={(e) => {
                    setShareUrl(e.target.value);
                    clearRouteFeedback();
                  }}
                  placeholder="https://example.com/page"
                  style={{
                    display: 'block',
                    width: '100%',
                    marginTop: '0.25rem',
                    border: '1px solid var(--border)',
                    borderRadius: '0.75rem',
                    background: 'var(--bg-surface-subtle)',
                    padding: '0.5rem 0.75rem',
                    boxSizing: 'border-box',
                  }}
                />
              </label>
            )}

            <label style={{ display: 'block', marginBottom: '0.5rem', fontSize: '0.875rem', color: 'var(--text-secondary)' }}>
              {shareKind === 'file_ref' ? 'File name or path' : 'Text'}
              <textarea
                rows={3}
                maxLength={MAX_SHARE_TEXT_INPUT_LENGTH}
                value={shareText}
                onChange={(e) => {
                  setShareText(e.target.value);
                  clearRouteFeedback();
                }}
                placeholder={
                  shareKind === 'file_ref' ? 'notes.md (folder paths are removed)' : 'Paste text to clean'
                }
                style={{
                  display: 'block',
                  width: '100%',
                  marginTop: '0.25rem',
                  border: '1px solid var(--border)',
                  borderRadius: '0.75rem',
                  background: 'var(--bg-surface-subtle)',
                  padding: '0.5rem 0.75rem',
                  boxSizing: 'border-box',
                }}
              />
            </label>

            <div style={sectionCardStyle}>
              <div style={{ fontWeight: 600, marginBottom: '0.25rem' }}>Cleaned preview</div>
              <div style={{ fontSize: '0.875rem', overflowWrap: 'anywhere' }}>
                <strong>{sanitizedPreview.title}</strong>
                {sanitizedPreview.urlRefused ? (
                  <div className="m-problem" role="status">This link was refused because it is too long, unsafe, or contains a secret.</div>
                ) : (
                  sanitizedPreview.url && <div>{sanitizedPreview.url}</div>
                )}
                {sanitizedPreview.text && (
                  <div style={{ color: 'var(--text-secondary)', marginTop: '0.25rem' }}>
                    {sanitizedPreview.text}
                  </div>
                )}
              </div>
              <div style={{ fontSize: '0.75rem', color: 'var(--text-muted)', marginTop: '0.375rem' }}>
                {sanitizedPreview.redactedCount > 0
                  ? `Removed ${sanitizedPreview.redactedCount} item(s): ${sanitizedPreview.redactedCategories.join(', ')}.`
                  : 'No known token shapes or hidden characters found.'}
                {' '}Known token shapes are removed. A link can still be private by itself.
              </div>
              <pre
                style={{
                  margin: '0.5rem 0 0',
                  padding: '0.5rem',
                  borderRadius: '0.5rem',
                  background: 'var(--bg-surface)',
                  border: '1px solid var(--border)',
                  fontFamily: 'var(--font-mono)',
                  fontSize: '0.75rem',
                  whiteSpace: 'pre-wrap',
                  overflowWrap: 'anywhere',
                }}
              >
                {composerPrefillPreview}
              </pre>
            </div>

            {routeNotice && (
              <p className={routeError ? 'm-problem' : 'm-note'} role={routeError ? 'alert' : 'status'}>
                {routeNotice}
              </p>
            )}

            <div style={{ display: 'flex', flexWrap: 'wrap', gap: '0.5rem' }}>
              <button type="button" className="m-pill m-strong" onClick={handleSaveWatchLater}>
                Save to Watch Later
              </button>
              <button type="button" className="m-pill" disabled>
                New Chat (not available yet)
              </button>
              <button type="button" className="m-pill" disabled>
                Library (not available yet)
              </button>
            </div>
          </div>
        </Sheet>
      )}

      {/* Link Tester Sheet */}
      {validatorOpen && (
        <Sheet title="Test a link" onClose={() => setValidatorOpen(false)}>
          <div className="m-scroll">
            <label style={{ display: 'block', marginBottom: '0.5rem', fontSize: '0.875rem', color: 'var(--text-secondary)' }}>
              Try a <span style={codeStyle}>harness://intent/…</span> link
              <input
                type="text"
                maxLength={512}
                value={uriInput}
                onChange={(e) => setUriInput(e.target.value)}
                style={{
                  display: 'block',
                  width: '100%',
                  marginTop: '0.25rem',
                  border: '1px solid var(--border)',
                  borderRadius: '0.75rem',
                  background: 'var(--bg-surface-subtle)',
                  padding: '0.5rem 0.75rem',
                  boxSizing: 'border-box',
                  fontFamily: 'var(--font-mono)',
                }}
              />
            </label>

            <div style={sectionCardStyle} role="status">
              {parsedUri.ok ? (
                <>
                  <div style={{ fontWeight: 600 }}>Accepted</div>
                  <div style={{ fontSize: '0.875rem', marginTop: '0.25rem' }}>
                    Action: <span style={codeStyle}>{parsedUri.action}</span>
                  </div>
                  <div style={{ fontSize: '0.875rem' }}>
                    Access needed: <span style={badgeStyle}>{scopeLabel(parsedUri.requiredScope)}</span>
                  </div>
                  <div style={{ fontSize: '0.8125rem', color: 'var(--text-muted)', marginTop: '0.25rem', overflowWrap: 'anywhere' }}>
                    Link: {parsedUri.normalizedUri}
                  </div>
                </>
              ) : (
                <>
                  <div className="m-problem" style={{ fontWeight: 600 }}>
                    Refused
                  </div>
                  <div className="m-problem" style={{ fontSize: '0.875rem', marginTop: '0.25rem' }}>
                    {parsedUri.reason}
                  </div>
                </>
              )}
            </div>

            <div style={{ display: 'flex', flexWrap: 'wrap', gap: '0.5rem' }}>
              <button
                type="button"
                className="m-pill"
                onClick={() => setUriInput('harness://intent/approve_pending?card_id=appr_42')}
              >
                Valid example
              </button>
              <button
                type="button"
                className="m-pill"
                onClick={() => setUriInput('harness://intent/quick_ask?token=secret123')}
              >
                Token test
              </button>
            </div>
          </div>
        </Sheet>
      )}
    </div>
  );
}
