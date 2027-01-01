import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { GatewayProblem } from '../../mobile/shell/reach';
import { fetchUsageMeter } from './api';
import { ContextNote } from './contextNote';
import { ContextRing } from './ContextRing';
import {
  compactSummary,
  contextUnknownText,
  focusAfterDismiss,
  lowForNotice,
  UNAVAILABLE_MESSAGE,
  withShownSpeed,
  type BalanceFailure,
} from './format';
import type { UsageMeterResponse } from './types';
import { UsageMeterDetails, WriteFailureNote } from './UsageMeterDetails';
import './usage-meter.css';

export interface UsageMeterStripProps {
  chatId: string | null;
  selectedModel?: string;
  selectedProvider?: string;
  /** True while a reply is streaming; avoids firing requests when sending starts. */
  sending?: boolean;
  /** Optional live estimated streaming speed (tokens/second) while sending. */
  liveTokPerSec?: number | null;
  /** Change this value (e.g. when a reply finishes) to re-fetch fresh metrics. */
  refreshKey?: number | string;
  /** Override presentation mode. Defaults to 'popover' on >=768px and 'sheet' on mobile. */
  mode?: 'sheet' | 'popover';
  /** Say in words that the context percentage is not known. */
  sayUnknownContext?: boolean;
}

function usePreferredMode(override?: 'sheet' | 'popover'): 'sheet' | 'popover' {
  const [isDesktop, setIsDesktop] = useState(() =>
    typeof window !== 'undefined' && typeof window.matchMedia === 'function'
      ? window.matchMedia('(min-width: 768px)').matches
      : false,
  );

  useEffect(() => {
    if (override || typeof window === 'undefined' || typeof window.matchMedia !== 'function') return;
    const mq = window.matchMedia('(min-width: 768px)');
    const onChange = (event: MediaQueryListEvent) => setIsDesktop(event.matches);
    mq.addEventListener('change', onChange);
    return () => mq.removeEventListener('change', onChange);
  }, [override]);

  if (override) return override;
  return isDesktop ? 'popover' : 'sheet';
}

/** While `watch`: whether the page is too low for the strip and the notice. */
function useLowForNotice(watch: boolean): boolean {
  const [low, setLow] = useState(false);
  useLayoutEffect(() => {
    if (!watch) return;
    // One rem square: it changes size when the text size does.
    const probe = document.createElement('div');
    probe.style.cssText = 'position:fixed;left:0;top:0;width:1rem;height:1rem;visibility:hidden;pointer-events:none';
    document.body.append(probe);
    const view = window.visualViewport;
    const measure = () => {
      // Zooming in with two fingers is not a lower page.
      if (view && Math.abs(view.scale - 1) > 0.01) return;
      setLow(lowForNotice(view?.height ?? window.innerHeight, probe.getBoundingClientRect().height || 16));
    };
    measure();
    const resized = new ResizeObserver(measure);
    resized.observe(probe);
    window.addEventListener('resize', measure);
    view?.addEventListener('resize', measure);
    return () => {
      resized.disconnect();
      window.removeEventListener('resize', measure);
      view?.removeEventListener('resize', measure);
      probe.remove();
    };
  }, [watch]);
  return watch && low;
}

interface MeterSnapshot {
  sid: string;
  data: UsageMeterResponse | null;
  error: string | null;
  errorStatus: number | null;
  loaded: boolean;
  /** How many replies had ended when these figures were asked for. */
  replies: number;
}

export function UsageMeterStrip({
  chatId,
  selectedModel,
  selectedProvider,
  sending = false,
  liveTokPerSec,
  refreshKey,
  mode: modeOverride,
  sayUnknownContext = false,
}: UsageMeterStripProps) {
  const [snapshot, setSnapshot] = useState<MeterSnapshot | null>(null);
  const [forbidden, setForbidden] = useState(false);
  const [open, setOpen] = useState(false);
  // Kept here, so that it outlives the details it happened in.
  const [writeFailure, setWriteFailure] = useState<BalanceFailure | null>(null);
  const mode = usePreferredMode(modeOverride);

  const triggerRef = useRef<HTMLButtonElement>(null);
  const activeChatRef = useRef<string | null>(chatId);
  const forbiddenRef = useRef(false);
  const inFlightRef = useRef(false);
  const queuedSidRef = useRef<string | null>(null);
  const dirtyWhileHiddenRef = useRef(false);
  const prevSendingRef = useRef(sending);
  const mountedRef = useRef(true);
  // Counts the replies that ended: figures read before that are of an earlier one.
  const [turn, setTurn] = useState({ sending, replies: 0 });
  if (turn.sending !== sending) setTurn({ sending, replies: sending ? turn.replies : turn.replies + 1 });
  const repliesRef = useRef(0);

  // Before the effects that fetch.
  useEffect(() => {
    repliesRef.current = turn.replies;
  }, [turn.replies]);

  useEffect(() => {
    activeChatRef.current = chatId;
  }, [chatId]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const requestMeter = useCallback(function runFetch(sid: string) {
    if (!sid || forbiddenRef.current) return;
    if (typeof document !== 'undefined' && document.hidden) {
      dirtyWhileHiddenRef.current = true;
      return;
    }
    if (inFlightRef.current) {
      // Keep at most one queued follow-up request.
      queuedSidRef.current = sid;
      return;
    }

    inFlightRef.current = true;
    dirtyWhileHiddenRef.current = false;
    const replies = repliesRef.current;
    fetchUsageMeter(sid)
      .then((res) => {
        if (!mountedRef.current || activeChatRef.current !== sid) return;
        setSnapshot({ sid, data: res, error: null, errorStatus: null, loaded: true, replies });
      })
      .catch((err) => {
        if (!mountedRef.current) return;
        const status = err instanceof GatewayProblem ? err.status : 0;
        if (status === 403) {
          forbiddenRef.current = true;
          queuedSidRef.current = null;
          setForbidden(true);
          setOpen(false);
          return;
        }
        if (activeChatRef.current !== sid) return;
        const message = err instanceof Error ? err.message : UNAVAILABLE_MESSAGE;
        // Preserve the last successful answer for this chat on transient errors.
        setSnapshot((prev) => ({
          sid,
          data: prev && prev.sid === sid ? prev.data : null,
          error: message,
          errorStatus: status,
          loaded: true,
          replies: prev && prev.sid === sid ? prev.replies : replies,
        }));
      })
      .finally(() => {
        inFlightRef.current = false;
        const next = queuedSidRef.current;
        queuedSidRef.current = null;
        if (mountedRef.current && next && !forbiddenRef.current && next === activeChatRef.current) {
          runFetch(next);
        }
      });
  }, []);

  // Load when chat changes (never on initial send start).
  useEffect(() => {
    if (!chatId || forbiddenRef.current) return;
    requestMeter(chatId);
  }, [chatId, requestMeter]);

  // Refresh when a reply finishes (sending transitions true -> false).
  useEffect(() => {
    const wasSending = prevSendingRef.current;
    prevSendingRef.current = sending;
    if (wasSending && !sending && chatId && !forbiddenRef.current) {
      requestMeter(chatId);
    }
  }, [sending, chatId, requestMeter]);

  // Refresh when caller explicitly bumps refreshKey while idle.
  useEffect(() => {
    if (refreshKey === undefined || sending || !chatId || forbiddenRef.current) return;
    requestMeter(chatId);
    // Intentionally excludes `sending` so starting a send never triggers a fetch.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [refreshKey]);

  // When returning to a visible tab, flush any refresh skipped while hidden.
  useEffect(() => {
    if (typeof document === 'undefined') return;
    const onVisibility = () => {
      if (!document.hidden && dirtyWhileHiddenRef.current && activeChatRef.current && !forbiddenRef.current) {
        requestMeter(activeChatRef.current);
      }
    };
    document.addEventListener('visibilitychange', onVisibility);
    return () => document.removeEventListener('visibilitychange', onVisibility);
  }, [requestMeter]);

  // On a low page the strip gives the notice its room.
  const givesRoom = useLowForNotice(writeFailure !== null && !open);

  // The strip can be hidden while the notice shows, so it takes the focus once
  // the notice has gone, not while Dismiss is pressed.
  const dismissedIn = useRef<string | null>(null);
  useEffect(() => {
    if (writeFailure || dismissedIn.current === null) return;
    focusAfterDismiss(triggerRef.current, dismissedIn.current, chatId);
    dismissedIn.current = null;
  }, [writeFailure, chatId]);

  if (!chatId || forbidden) {
    return null;
  }

  const sameSession = snapshot !== null && snapshot.sid === chatId;
  const data = sameSession ? snapshot.data : null;
  const error = sameSession ? snapshot.error : null;
  const errorStatus = sameSession ? snapshot.errorStatus : null;
  const loading = !sameSession || !snapshot.loaded;

  const shown = withShownSpeed(data, {
    sending,
    readSinceReply: sameSession && snapshot.replies === turn.replies,
    selectedModel,
    selectedProvider,
  });
  const summary = compactSummary(shown.data, { selectedModel, selectedProvider }, { sending, liveTokPerSec });
  const note = sayUnknownContext ? contextUnknownText(data, { selectedModel, selectedProvider }) : null;
  // One short word after a failed read: it must fit at 320px with large text.
  // Not "No usage", which would claim that nothing was used.
  const fallbackLabel = error ? 'Unknown' : loading ? 'Usage' : 'Usage details';

  return (
    <div className="um-anchor" data-gives-room={givesRoom || undefined}>
      <button
        ref={triggerRef}
        type="button"
        className="um-strip"
        aria-expanded={open}
        aria-haspopup="dialog"
        onClick={() => setOpen((prev) => !prev)}
      >
        <ContextRing percent={summary.ring} size={18} strokeWidth={2.2} />
        <span className="um-strip-pills">
          <span className="um-sr-only">Usage and context: </span>
          {/* First, so that it is never one of those dropped for room. */}
          <ContextNote text={note} />
          {summary.pills.length > 0 ? (
            summary.pills.map((pill) => (
              <span
                key={pill.id}
                className={`um-strip-pill um-strip-pill-${pill.kind}`}
                title={pill.title}
              >
                {pill.text}
                <span className="um-sr-only"> ({pill.srKind}), </span>
              </span>
            ))
          ) : (
            !note && <span className="um-strip-muted">{fallbackLabel}</span>
          )}
        </span>
        {/* Outside the values, so it is never one of those dropped for room. */}
        {error && data && (
          <span className="um-strip-stale" title={error}>
            stale
            <span className="um-sr-only"> — refresh failed</span>
          </span>
        )}
        <span className="um-sr-only">. Open details.</span>
      </button>

      {writeFailure && !open && (
        <WriteFailureNote
          failure={writeFailure}
          onDismiss={() => {
            dismissedIn.current = chatId;
            setWriteFailure(null);
          }}
        />
      )}

      {open && (
        <UsageMeterDetails
          mode={mode}
          data={shown.data}
          speedNote={shown.speedNote}
          loading={loading}
          error={error}
          errorStatus={errorStatus}
          selectedModel={selectedModel}
          selectedProvider={selectedProvider}
          triggerRef={triggerRef}
          onRetry={() => {
            if (activeChatRef.current) requestMeter(activeChatRef.current);
          }}
          onUpdated={(provider) => {
            setWriteFailure((failure) => (failure?.provider === provider ? null : failure));
            if (activeChatRef.current) requestMeter(activeChatRef.current);
          }}
          writeFailure={writeFailure}
          onWriteFailed={setWriteFailure}
          onDismissFailure={() => setWriteFailure(null)}
          onClose={() => setOpen(false)}
        />
      )}
    </div>
  );
}
