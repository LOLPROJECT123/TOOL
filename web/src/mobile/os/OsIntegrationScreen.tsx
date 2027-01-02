import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Icon } from '../shell/icons';
import { Sheet } from '../shell/Sheet';
import { GatewayProblem, READ_MS, SIGNED_OUT, UNREACHABLE, getJson, messageOf, onSignOut, problemText } from '../shell/reach';
import { AIRPLANE_BADGE, TREATED_AS_ON, airplaneHolds, airplaneOf } from '../../components/airplane';
import { onShownAgain } from '../../components/shownAgain';
import {
  INTENT_DEFINITIONS,
  MAX_SHARE_TEXT_INPUT_LENGTH,
  MAX_SHARE_TITLE_INPUT_LENGTH,
  MAX_SHARE_URL_LENGTH,
  NOTIFICATION_ACTION_CONTRACTS,
  PLATFORM_WIRING_STATUS,
  addWatchLaterItem,
  clearWatchLater,
  formatUntrustedShareForComposer,
  isNonNegativeWholeNumber,
  parseIntentUri,
  parseOsIntentEnvelope,
  parseWatchLaterStorage,
  removeWatchLaterItem,
  sanitizeSharePayload,
  type DeviceScope,
  type ShareSourceKind,
  type WatchLaterItem,
} from './intents';

declare global {
  interface Window {
    __harnessOsIntentBridge?: {
      takePendingIntentJson?: () => string | null;
    };
    __harnessNotifyOsIntent?: () => void;
    __harnessReceiveOsIntent?: (raw: unknown) => void;
    __harnessPendingOsIntent?: unknown;
  }
}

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
  | { kind: 'error'; message: string }
  /** This device may not read it: said instead of counts and lock. */
  | { kind: 'elsewhere' };

const ON_THE_COMPUTER =
  'Waiting items and the Local Only lock are not shown on this device. On the computer running TOOL, in the full layout, waiting items are in the Terminal tab under “Needs you”, and the lock is in Settings → Privacy → Local Only lock.';

type ApprovalsState =
  | { kind: 'loading' }
  | { kind: 'ok'; items: PhoneApprovalSummary[] }
  | { kind: 'error'; message: string };

type LocalOnlyState =
  | { kind: 'loading' }
  | { kind: 'ok'; enabled: boolean; airplane: boolean }
  | { kind: 'error'; message: string };

/** The waiting and working counts, or that this is a paired phone. */
async function readCounts(): Promise<WidgetCountState> {
  const otherwise = 'Could not read waiting items.';
  const limit = AbortSignal.timeout(READ_MS);
  try {
    const res = await fetch('/api/inbox/lanes', { signal: limit });
    const data = await res.json().catch(() => null);
    if (limit.aborted) return { kind: 'error', message: UNREACHABLE };
    const said = (data as { error?: unknown } | null)?.error;
    // A 403 is also how a wrong address is refused, with the reason why.
    if (res.status === 403 && typeof said === 'string' && said) {
      return /^(Phone tokens|This phone)/.test(said) ? { kind: 'elsewhere' } : { kind: 'error', message: said };
    }
    if (!res.ok || data === null) return { kind: 'error', message: problemText(res.status, data, otherwise) };
    const lanes: Lane[] = Array.isArray(data.lanes) ? data.lanes : [];
    const waiting = lanes.find((l) => l.key === 'waiting')?.count;
    const working = lanes.find((l) => l.key === 'working')?.count;
    if (!isNonNegativeWholeNumber(waiting) || !isNonNegativeWholeNumber(working)) {
      return { kind: 'error', message: 'Waiting count could not be read.' };
    }
    return { kind: 'ok', waiting, working };
  } catch {
    return { kind: 'error', message: UNREACHABLE };
  }
}

async function readApprovals(): Promise<{ state: ApprovalsState; status: number | null }> {
  const otherwise = 'Could not check pending approvals.';
  try {
    const raw = await getJson<{ approvals?: PhoneApprovalSummary[] } | PhoneApprovalSummary[]>('/api/phone/approvals', otherwise);
    const items = Array.isArray(raw) ? raw : raw?.approvals;
    return {
      state: Array.isArray(items) ? { kind: 'ok', items } : { kind: 'error', message: 'Pending approvals could not be read.' },
      status: null,
    };
  } catch (e) {
    return {
      state: { kind: 'error', message: messageOf(e, otherwise) },
      status: e instanceof GatewayProblem ? e.status : null,
    };
  }
}

async function readLock(): Promise<LocalOnlyState> {
  const otherwise = 'Could not read Local Only setting.';
  try {
    const got = await getJson<{ enabled?: unknown }>('/api/settings/local-only', otherwise);
    const enabled = got?.enabled;
    // Held by Airplane Mode alone, the Local Only lock itself is off.
    const held = airplaneHolds(got);
    const airplane = airplaneOf(got) === 'on';
    // Without both answers it is not said to be off.
    if (typeof enabled === 'boolean' && airplaneOf(got) !== 'unreadable') return { kind: 'ok', enabled: enabled && !held, airplane };
    return { kind: 'error', message: 'Local Only setting could not be read.' };
  } catch (e) {
    return { kind: 'error', message: messageOf(e, otherwise) };
  }
}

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
  // The gateway refused this phone the owner's lists: they are not asked for
  // again until a sign-out, a new pairing or a 401.
  const refusedRef = useRef(false);
  const signInRef = useRef(0);
  // Link tester sheet state
  const [validatorOpen, setValidatorOpen] = useState(false);
  const [uriInput, setUriInput] = useState('harness://intent/quick_ask');
  const [osIntentNotice, setOsIntentNotice] = useState('');

  const nativeShell = useMemo(() => isNativeTauri(), []);

  useEffect(() => {
    if (typeof window === 'undefined') return;
    const handleEnvelope = (raw: unknown) => {
      const parsed = parseOsIntentEnvelope(raw);
      if (!parsed.ok) {
        setOsIntentNotice(`Ignored OS intent: ${parsed.reason}`);
        return;
      }
      if (parsed.kind === 'intent_uri') {
        const { action, normalizedUri, params } = parsed.intent;
        setUriInput(normalizedUri);
        if (action === 'share_to_harness' || action === 'watch_later') {
          const nextKind = params.kind;
          if (nextKind === 'text' || nextKind === 'url' || nextKind === 'file_ref') {
            setShareKind(nextKind);
          }
          setRouteNotice('');
          setRouteError(false);
          setShareOpen(true);
          setOsIntentNotice(`Opened from OS shortcut (${action}). Review before saving.`);
        } else {
          setOsIntentNotice(`Opened from OS intent (${action}). No action was run automatically.`);
        }
        return;
      }
      const { share } = parsed;
      setShareKind(share.kind);
      setShareTitle(share.title);
      setShareText(share.text);
      setShareUrl(share.url ?? '');
      setRouteNotice('');
      setRouteError(false);
      setShareOpen(true);
      setOsIntentNotice('Shared item received for preview. Review before saving or sending.');
    };

    const pullFromBridge = () => {
      const json = window.__harnessOsIntentBridge?.takePendingIntentJson?.();
      if (typeof json === 'string' && json.length > 0) {
        handleEnvelope(json);
      }
    };

    const previousReceive = window.__harnessReceiveOsIntent;
    const previousNotify = window.__harnessNotifyOsIntent;
    window.__harnessReceiveOsIntent = handleEnvelope;
    window.__harnessNotifyOsIntent = pullFromBridge;

    pullFromBridge();
    if (window.__harnessPendingOsIntent !== undefined) {
      const pending = window.__harnessPendingOsIntent;
      window.__harnessPendingOsIntent = undefined;
      handleEnvelope(pending);
    }

    return () => {
      if (window.__harnessReceiveOsIntent === handleEnvelope) {
        if (previousReceive) {
          window.__harnessReceiveOsIntent = previousReceive;
        } else {
          delete window.__harnessReceiveOsIntent;
        }
      }
      if (window.__harnessNotifyOsIntent === pullFromBridge) {
        if (previousNotify) {
          window.__harnessNotifyOsIntent = previousNotify;
        } else {
          delete window.__harnessNotifyOsIntent;
        }
      }
    };
  }, []);

  const showSignedOut = useCallback(() => {
    setWidgetState({ kind: 'error', message: SIGNED_OUT });
    setLocalOnlyState({ kind: 'error', message: SIGNED_OUT });
  }, []);

  // Forgets a refusal, and takes back the words that came with it.
  const signedOutHere = useCallback(() => {
    signInRef.current += 1;
    if (!refusedRef.current) return;
    refusedRef.current = false;
    showSignedOut();
  }, [showSignedOut]);

  useEffect(() => onSignOut(signedOutHere), [signedOutHere]);

  // Each part is shown as it arrives. Only the lock waits, for the list alone.
  const loadStatus = useCallback(async () => {
    const seq = ++loadSeqRef.current;
    const late = () => !mountedRef.current || seq !== loadSeqRef.current;
    const signIn = signInRef.current;
    setApprovalsState({ kind: 'loading' });

    const approvals = readApprovals().then(({ state, status }) => {
      if (late()) return;
      setApprovalsState(state);
      if (status === 401) signedOutHere();
    });

    if (!refusedRef.current) {
      setWidgetState({ kind: 'loading' });
      setLocalOnlyState({ kind: 'loading' });
      const counts = await readCounts();
      if (late()) return;
      if (counts.kind === 'elsewhere') {
        if (signIn !== signInRef.current) return showSignedOut();
        refusedRef.current = true;
        setWidgetState(counts);
        return;
      }
      setWidgetState(counts);
      const lock = await readLock();
      if (!late()) setLocalOnlyState(lock);
    }
    await approvals;
  }, [signedOutHere, showSignedOut]);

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
        Android static shortcuts, Quick Settings tile, plain-text share target, home widget provider, and explicit immutable notification contract are wired in the Android shell (pending Android SDK build and device verification). iOS WidgetKit, App Intents, Share Extension, and UNNotification targets remain pending macOS/Xcode. Watch Later works on this phone only.
      </p>

      {osIntentNotice && (
        <p className="m-note" role="status">
          {osIntentNotice}
        </p>
      )}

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
          <span style={badgeStyle}>
            {nativeShell
              ? PLATFORM_WIRING_STATUS.widget.androidWired && !PLATFORM_WIRING_STATUS.widget.iosWired
                ? 'Android wired in source · iOS pending'
                : 'App shell (not wired yet)'
              : 'Mobile web (Android wired in source)'}
          </span>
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
          {widgetState.kind === 'elsewhere' ? null : widgetState.kind === 'loading' ? (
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
          {/* Always there, so that a change of its words is announced. */}
          <p
            role="status"
            style={
              widgetState.kind === 'elsewhere'
                ? { margin: 0 }
                : { margin: '0.375rem 0 0', fontSize: '0.875rem', color: 'var(--text-muted)' }
            }
          >
            {widgetState.kind === 'elsewhere'
              ? ON_THE_COMPUTER
              : `Local Only lock: ${
                  localOnlyState.kind === 'loading'
                    ? TREATED_AS_ON
                    : localOnlyState.kind === 'error'
                      ? `${TREATED_AS_ON}. ${localOnlyState.message}`
                      : localOnlyState.enabled
                        ? 'On (read-only)'
                        : 'Off (read-only)'
                }`}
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
          Android home widget provider is wired in source with a neutral status label and explicit immutable intents (not compiled or device-verified yet; requires Android SDK). iOS WidgetKit remains pending macOS/Xcode.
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
          Notifications are off by default with no push or hosted service required. Android&apos;s explicit immutable notification action contract is wired in source (not compiled or device-verified yet; requires Android SDK). iOS UNNotification remains pending macOS/Xcode. Phone pairing only covers health checks and approvals; everything else needs a new narrow scope, and your computer sign-in is never stored on a phone.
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
