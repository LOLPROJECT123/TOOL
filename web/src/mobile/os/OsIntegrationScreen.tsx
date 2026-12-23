import { useCallback, useEffect, useMemo, useState } from 'react';
import { Icon } from '../shell/icons';
import { Sheet } from '../shell/Sheet';
import { getJson, messageOf } from '../shell/reach';
import {
  INTENT_DEFINITIONS,
  NOTIFICATION_ACTION_CONTRACTS,
  addWatchLaterItem,
  clearWatchLater,
  formatUntrustedShareForComposer,
  parseIntentUri,
  parseWatchLaterStorage,
  removeWatchLaterItem,
  sanitizeSharePayload,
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
const WIDGET_PRIVACY_KEY = 'harness-mobile-widget-local-only';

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

function readInitialWatchLater(): WatchLaterItem[] {
  try {
    return parseWatchLaterStorage(localStorage.getItem(WATCH_LATER_KEY));
  } catch {
    return [];
  }
}

function readInitialLocalOnly(): boolean {
  try {
    return localStorage.getItem(WIDGET_PRIVACY_KEY) !== 'false';
  } catch {
    return true;
  }
}

function isNativeTauri(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

export default function OsIntegrationScreen({ itemId: _itemId }: ScreenProps) {
  const [widgetState, setWidgetState] = useState<WidgetCountState>({ kind: 'loading' });
  const [approvalsState, setApprovalsState] = useState<ApprovalsState>({ kind: 'loading' });
  const [localOnly, setLocalOnly] = useState<boolean>(readInitialLocalOnly);
  const [watchLater, setWatchLater] = useState<WatchLaterItem[]>(readInitialWatchLater);
  const [storageWarning, setStorageWarning] = useState<string>('');

  // Share-sheet preview state
  const [shareOpen, setShareOpen] = useState(false);
  const [shareKind, setShareKind] = useState<ShareSourceKind>('url');
  const [shareTitle, setShareTitle] = useState('');
  const [shareUrl, setShareUrl] = useState('');
  const [shareText, setShareText] = useState('');
  const [routeNotice, setRouteNotice] = useState('');

  // Deep-link validator sheet state
  const [validatorOpen, setValidatorOpen] = useState(false);
  const [uriInput, setUriInput] = useState('harness://intent/quick_ask');

  const nativeShell = useMemo(() => isNativeTauri(), []);

  const fetchStatus = useCallback(async () => {
    const [lanesResult, approvalsResult] = await Promise.allSettled([
      getJson<{ lanes: Lane[] }>('/api/inbox/lanes', 'Could not read waiting items.'),
      getJson<{ approvals?: PhoneApprovalSummary[] } | PhoneApprovalSummary[]>(
        '/api/phone/approvals',
        'Could not check pending approvals.',
      ),
    ]);

    const nextWidget: WidgetCountState = (() => {
      if (lanesResult.status === 'fulfilled') {
        const lanes = Array.isArray(lanesResult.value.lanes) ? lanesResult.value.lanes : [];
        const waiting = lanes.find((l) => l.key === 'waiting')?.count;
        const working = lanes.find((l) => l.key === 'working')?.count;
        if (waiting === undefined || working === undefined) {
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

    return { nextWidget, nextApprovals };
  }, []);

  const loadStatus = useCallback(async () => {
    setWidgetState({ kind: 'loading' });
    setApprovalsState({ kind: 'loading' });
    const { nextWidget, nextApprovals } = await fetchStatus();
    setWidgetState(nextWidget);
    setApprovalsState(nextApprovals);
  }, [fetchStatus]);

  useEffect(() => {
    let stale = false;
    void fetchStatus().then(({ nextWidget, nextApprovals }) => {
      if (!stale) {
        setWidgetState(nextWidget);
        setApprovalsState(nextApprovals);
      }
    });
    return () => {
      stale = true;
    };
  }, [fetchStatus]);

  const updateLocalOnly = (next: boolean) => {
    setLocalOnly(next);
    try {
      localStorage.setItem(WIDGET_PRIVACY_KEY, String(next));
      setStorageWarning('');
    } catch {
      setStorageWarning('This device refused to save your preference.');
    }
  };

  const persistWatchLater = (next: WatchLaterItem[]) => {
    setWatchLater(next);
    try {
      localStorage.setItem(WATCH_LATER_KEY, JSON.stringify(next));
      setStorageWarning('');
    } catch {
      setStorageWarning('This device refused to save Watch Later items.');
    }
  };

  const sanitizedPreview = useMemo(
    () =>
      sanitizeSharePayload({
        kind: shareKind,
        title: shareTitle,
        url: shareKind === 'url' ? shareUrl : undefined,
        text: shareText,
        localOnly,
      }),
    [shareKind, shareTitle, shareUrl, shareText, localOnly],
  );

  const parsedUri = useMemo(() => parseIntentUri(uriInput), [uriInput]);

  const handleSaveWatchLater = () => {
    const next = addWatchLaterItem(watchLater, sanitizedPreview);
    persistWatchLater(next);
    setRouteNotice('Saved sanitized reference to Watch Later.');
  };

  const composerPrefillPreview = useMemo(
    () => formatUntrustedShareForComposer(sanitizedPreview),
    [sanitizedPreview],
  );

  const handleRouteNewChat = () => {
    const mode = sanitizedPreview.localOnly ? 'Local Only' : 'Standard';
    setRouteNotice(`Ready to prefill a new ${mode} chat as untrusted_share (never auto-sent, nothing stored on device).`);
  };

  const handleRouteLibrary = () => {
    setRouteNotice('Library routing is prepared; full upload happens on your paired computer.');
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
        Connect home widgets, shortcuts, share sheets, and notification actions using the same device scopes and pairing as your gateway. No account or paywall required.
      </p>

      {storageWarning && (
        <p className="m-problem" role="status">
          {storageWarning}
        </p>
      )}

      {/* Home Widget Preview & Config */}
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
            Harness Widget Preview
          </span>
          <span style={badgeStyle}>{nativeShell ? 'Tauri app shell' : 'Mobile web (PWA)'}</span>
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
            <p className="m-problem" style={{ margin: 0 }}>
              {widgetState.message}
            </p>
          ) : (
            <p style={{ margin: 0 }}>
              <strong>{widgetState.waiting}</strong> waiting for you · <strong>{widgetState.working}</strong> working
            </p>
          )}
          <p style={{ margin: '0.375rem 0 0', fontSize: '0.875rem', color: 'var(--text-muted)' }}>
            Privacy: {localOnly ? 'Local Only (no external fetch)' : 'Standard (owner-selected providers)'}
          </p>
        </div>

        <label className="kv-row" style={{ marginBottom: '0.5rem' }}>
          <input
            type="checkbox"
            checked={localOnly}
            onChange={(e) => updateLocalOnly(e.target.checked)}
          />
          <span>Default widget &amp; share capture to Local Only</span>
        </label>

        <div style={{ display: 'flex', flexWrap: 'wrap', gap: '0.5rem' }}>
          <button type="button" className="m-pill m-strong" onClick={() => setShareOpen(true)}>
            <Icon path={ICON_PATHS.share} size={18} />
            <span>Quick capture</span>
          </button>
          <button type="button" className="m-pill" onClick={() => void loadStatus()}>
            Refresh count
          </button>
        </div>

        <p style={{ fontSize: '0.8125rem', color: 'var(--text-muted)', marginTop: '0.625rem', marginBottom: 0 }}>
          {nativeShell
            ? 'Native home-screen widgets require the platform Xcode (WidgetKit) or Android AppWidget target described in mobile-shell/.'
            : 'Plain mobile web cannot install native OS widgets. This preview reflects what the native Tauri/iOS/Android widget contract displays.'}
        </p>
      </section>

      {/* Shortcuts / App Intents & Quick Settings Tiles */}
      <h2 className="m-subhead">Shortcuts, App Intents &amp; Tiles</h2>
      <section style={sectionCardStyle} aria-label="Shortcuts and App Intents">
        <p style={{ marginTop: 0, fontSize: '0.875rem', color: 'var(--text-secondary)' }}>
          Every deep link uses <span style={codeStyle}>harness://intent/…</span> with zero auth tokens in the URL.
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
                <span style={badgeStyle}>scope: {def.requiredScope}</span>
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
          <span>Test deep-link validator</span>
        </button>
      </section>

      {/* Share-Sheet Target & Watch Later Queue */}
      <h2 className="m-subhead">Share Sheet &amp; Watch Later</h2>
      <section style={sectionCardStyle} aria-label="Share sheet and watch later">
        <p style={{ marginTop: 0, fontSize: '0.875rem', color: 'var(--text-secondary)' }}>
          Shared text, links, and file names are sanitized before routing. Secrets, hidden characters, and full paths are stripped. Watch Later never stores chat transcripts or secrets.
        </p>

        <div style={{ display: 'flex', flexWrap: 'wrap', gap: '0.5rem', marginBottom: '0.75rem' }}>
          <button type="button" className="m-pill m-strong" onClick={() => setShareOpen(true)}>
            <Icon path={ICON_PATHS.share} size={18} />
            <span>Preview share payload</span>
          </button>
          {watchLater.length > 0 && (
            <button
              type="button"
              className="m-pill"
              onClick={() => persistWatchLater(clearWatchLater())}
            >
              Clear queue
            </button>
          )}
        </div>

        {watchLater.length === 0 ? (
          <p style={{ margin: 0, fontSize: '0.875rem', color: 'var(--text-muted)' }}>
            Watch Later is empty. Save a sanitized link or note reference to review later.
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
                    {item.kind} · {item.localOnly ? 'Local Only' : 'Standard'}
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

      {/* Notification Reply / Approve Bridge */}
      <h2 className="m-subhead">Notification Actions</h2>
      <section style={sectionCardStyle} aria-label="Notification action bridge">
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
          <span>Exact-hash approval bridge</span>
        </div>

        {approvalsState.kind === 'loading' ? (
          <p style={{ margin: '0 0 0.5rem', fontSize: '0.875rem', color: 'var(--text-muted)' }}>
            Checking pending approvals…
          </p>
        ) : approvalsState.kind === 'error' ? (
          <p className="m-problem" style={{ margin: '0 0 0.5rem', fontSize: '0.875rem' }}>
            {approvalsState.message}
          </p>
        ) : (
          <p style={{ margin: '0 0 0.5rem', fontSize: '0.875rem' }}>
            <strong>{approvalsState.items.length}</strong> pending approval card
            {approvalsState.items.length === 1 ? '' : 's'} visible to this device.
          </p>
        )}

        <p style={{ marginTop: 0, fontSize: '0.8125rem', color: 'var(--text-muted)' }}>
          Push payloads never carry secrets, approval codes, full file paths, or chat transcripts. Actions use the same device scopes and pairing as the gateway. No push relay ships yet.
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
                <span style={badgeStyle}>scope: {action.requiredScope}</span>
              </div>
              <div style={codeStyle}>{action.endpoint}</div>
              <p style={{ margin: '0.25rem 0 0', fontSize: '0.8125rem', color: 'var(--text-secondary)' }}>
                {action.notes}
              </p>
            </li>
          ))}
        </ul>
      </section>

      {/* Share-Sheet Sanitizer Sheet */}
      {shareOpen && (
        <Sheet title="Share to Harness" onClose={() => setShareOpen(false)}>
          <div className="m-scroll">
            <div className="m-switch" role="group" aria-label="Share content type" style={{ marginBottom: '0.75rem' }}>
              {(['url', 'text', 'file_ref'] as const).map((k) => (
                <button
                  key={k}
                  type="button"
                  aria-pressed={shareKind === k}
                  onClick={() => {
                    setShareKind(k);
                    setRouteNotice('');
                  }}
                >
                  {k === 'file_ref' ? 'File ref' : k.toUpperCase()}
                </button>
              ))}
            </div>

            <label style={{ display: 'block', marginBottom: '0.5rem', fontSize: '0.875rem', color: 'var(--text-secondary)' }}>
              Title (optional)
              <input
                type="text"
                value={shareTitle}
                onChange={(e) => setShareTitle(e.target.value)}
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
                Shared link
                <input
                  type="url"
                  value={shareUrl}
                  onChange={(e) => setShareUrl(e.target.value)}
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
              {shareKind === 'file_ref' ? 'File name or path' : 'Text snippet'}
              <textarea
                rows={3}
                value={shareText}
                onChange={(e) => setShareText(e.target.value)}
                placeholder={
                  shareKind === 'file_ref' ? 'notes.md (full paths are stripped)' : 'Paste text to sanitize'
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
              <div style={{ fontWeight: 600, marginBottom: '0.25rem' }}>Sanitized preview</div>
              <div style={{ fontSize: '0.875rem', overflowWrap: 'anywhere' }}>
                <strong>{sanitizedPreview.title}</strong>
                {sanitizedPreview.url && <div>{sanitizedPreview.url}</div>}
                {sanitizedPreview.text && (
                  <div style={{ color: 'var(--text-secondary)', marginTop: '0.25rem' }}>
                    {sanitizedPreview.text}
                  </div>
                )}
              </div>
              <div style={{ fontSize: '0.75rem', color: 'var(--text-muted)', marginTop: '0.375rem' }}>
                {sanitizedPreview.redactedCount > 0
                  ? `Stripped ${sanitizedPreview.redactedCount} sensitive item(s): ${sanitizedPreview.redactedCategories.join(', ')}.`
                  : 'No secrets or hidden characters detected.'}
                {sanitizedPreview.localOnly ? ' Local Only enforced.' : ''}
                {' '}Tagged as untrusted_share (prefill only, never auto-sent).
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
              <p className="m-note" role="status">
                {routeNotice}
              </p>
            )}

            <div style={{ display: 'flex', flexWrap: 'wrap', gap: '0.5rem' }}>
              <button type="button" className="m-pill m-strong" onClick={handleSaveWatchLater}>
                Save to Watch Later
              </button>
              <button type="button" className="m-pill" onClick={handleRouteNewChat}>
                Route to New Chat
              </button>
              <button type="button" className="m-pill" onClick={handleRouteLibrary}>
                Save to Library
              </button>
            </div>
          </div>
        </Sheet>
      )}

      {/* Deep-Link Validator Sheet */}
      {validatorOpen && (
        <Sheet title="Deep-Link Validator" onClose={() => setValidatorOpen(false)}>
          <div className="m-scroll">
            <label style={{ display: 'block', marginBottom: '0.5rem', fontSize: '0.875rem', color: 'var(--text-secondary)' }}>
              Test a <span style={codeStyle}>harness://intent/…</span> URI
              <input
                type="text"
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
                    Required scope: <span style={codeStyle}>{parsedUri.requiredScope}</span>
                  </div>
                  <div style={{ fontSize: '0.8125rem', color: 'var(--text-muted)', marginTop: '0.25rem', overflowWrap: 'anywhere' }}>
                    Normalized: {parsedUri.normalizedUri}
                  </div>
                </>
              ) : (
                <>
                  <div className="m-problem" style={{ fontWeight: 600 }}>
                    Rejected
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
