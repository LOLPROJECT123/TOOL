import { useEffect, useRef, useState } from 'react';
import { onShownAgain } from '../shownAgain';
import { READ_MS } from '../../mobile/shell/reach';
import { ErrorStateCard } from './ErrorStateCard';
import {
  ERROR_STATE_PRESETS,
  TOTAL_STEPS,
  createInitialReadiness,
  isOnboardingDismissed,
  nextStep,
  parseHealthResult,
  parseLocalOnlyResult,
  parseStartingModelResult,
  prevStep,
  resolveReadinessError,
  setOnboardingDismissed,
  type ErrorStateKey,
  type GatewayStatus,
  type LocalOnlyStatus,
  type ReadinessCheck,
  type StartingModelStatus,
  type StepIndex,
} from './logic';
import { AIRPLANE_BADGE } from '../airplane';
import './onboarding.css';

export interface FirstLaunchFlowProps {
  /** Called when the user chooses "Start a new chat". */
  onStartChat?: () => void;
  /** Called when the user chooses "Review pending approvals". */
  onReviewApprovals?: () => void;
  /** Called when the user chooses "Explore models". */
  onOpenModels?: () => void;
  /** Called when the user finishes the flow. */
  onComplete?: () => void;
  /** Called when the user skips or dismisses the flow. */
  onDismiss?: () => void;
  /** When true, ignores the saved dismissed flag (e.g. reopened from Settings). */
  forceOpen?: boolean;
  /** Optional className for layout integration. */
  className?: string;
}

interface RawResponse {
  status: number;
  ok: boolean;
  body: unknown;
  errorMessage?: string;
}

async function readEndpoint(url: string, signal: AbortSignal): Promise<RawResponse> {
  try {
    const res = await fetch(url, { signal });
    let body: unknown = null;
    let parseFailed = false;
    try {
      body = await res.json();
    } catch {
      parseFailed = res.ok;
    }
    return {
      status: res.status,
      ok: res.ok,
      body,
      errorMessage: parseFailed ? 'Malformed JSON response' : undefined,
    };
  } catch (err) {
    const message =
      signal.aborted || (err instanceof DOMException && err.name === 'AbortError')
        ? 'Request timed out'
        : err instanceof Error
          ? err.message
          : 'Network error';
    return { status: 0, ok: false, body: null, errorMessage: message };
  }
}

function statusTone(status: GatewayStatus | LocalOnlyStatus | StartingModelStatus): 'checking' | 'ok' | 'warn' | 'bad' {
  switch (status) {
    case 'checking':
      return 'checking';
    case 'reachable':
    case 'on':
    case 'locked_by_host':
    case 'ready':
    case 'builtin':
      return 'ok';
    case 'off':
    case 'unknown':
      return 'warn';
    case 'unreachable':
    case 'forbidden':
      return 'bad';
  }
}

function gatewayBadge(status: GatewayStatus): string {
  switch (status) {
    case 'checking':
      return 'Checking';
    case 'reachable':
      return 'Ready';
    case 'forbidden':
      return 'Blocked';
    case 'unreachable':
      return 'Offline';
  }
}

const STEP_LABELS = ['Check this computer', 'Privacy in plain words', 'Start using TOOL'] as const;

export function FirstLaunchFlow({
  onStartChat,
  onReviewApprovals,
  onOpenModels,
  onComplete,
  onDismiss,
  forceOpen = false,
  className,
}: FirstLaunchFlowProps) {
  const [hidden, setHidden] = useState<boolean>(() => !forceOpen && isOnboardingDismissed());
  const [step, setStep] = useState<StepIndex>(0);
  const [readiness, setReadiness] = useState<ReadinessCheck>(() => createInitialReadiness());
  const [readinessError, setReadinessError] = useState<ErrorStateKey | null>(null);
  const [checking, setChecking] = useState<boolean>(() => forceOpen || !isOnboardingDismissed());
  const [refreshKey, setRefreshKey] = useState(0);
  const [prevForceOpen, setPrevForceOpen] = useState(forceOpen);
  const headingRef = useRef<HTMLHeadingElement | null>(null);
  const shouldFocusHeadingRef = useRef(false);

  // Reopen cleanly when forceOpen transitions false -> true after mount.
  if (forceOpen !== prevForceOpen) {
    setPrevForceOpen(forceOpen);
    if (forceOpen) {
      setHidden(false);
      setStep(0);
      setChecking(true);
      setReadiness(createInitialReadiness());
      setReadinessError(null);
      setRefreshKey((k) => k + 1);
    }
  }

  useEffect(() => {
    if (hidden || !shouldFocusHeadingRef.current) return;
    shouldFocusHeadingRef.current = false;
    headingRef.current?.focus();
  }, [step, hidden]);

  // Shown again: the checks are made again, and nothing older stays as current.
  useEffect(() => {
    if (hidden) return;
    return onShownAgain(() => {
      setChecking(true);
      setReadiness(createInitialReadiness());
      setReadinessError(null);
      setRefreshKey((k) => k + 1);
    });
  }, [hidden]);

  useEffect(() => {
    if (hidden) return;
    let cancelled = false;
    const controller = new AbortController();
    const timeoutId = window.setTimeout(() => controller.abort(), READ_MS);

    void (async () => {
      try {
        const [healthRes, localOnlyRes, modelRes] = await Promise.all([
          readEndpoint('/api/health', controller.signal),
          readEndpoint('/api/settings/local-only', controller.signal),
          readEndpoint('/api/model-picker/starting-model', controller.signal),
        ]);

        if (cancelled) return;

        const health = parseHealthResult(
          healthRes.status,
          healthRes.ok,
          healthRes.body,
          healthRes.errorMessage,
        );
        const localOnly = parseLocalOnlyResult(localOnlyRes.status, localOnlyRes.body);
        const startingModel = parseStartingModelResult(modelRes.status, modelRes.body);

        const errorKind = resolveReadinessError({
          health,
          localOnly,
          startingModel,
          healthRes,
          localOnlyRes,
          modelRes,
        });

        setReadinessError(errorKind);
        setReadiness({
          gateway: health.status,
          gatewayDetail: health.detail,
          localOnly: localOnly.status,
          localOnlyLabel: localOnly.label,
          startingModel: startingModel.status,
          startingModelLabel: startingModel.label,
          checkedAt: Date.now(),
        });
      } finally {
        window.clearTimeout(timeoutId);
        if (!cancelled) {
          setChecking(false);
        }
      }
    })();

    return () => {
      cancelled = true;
      window.clearTimeout(timeoutId);
      controller.abort();
    };
  }, [hidden, refreshKey]);

  const handleRefresh = () => {
    setChecking(true);
    setReadinessError(null);
    setReadiness(createInitialReadiness());
    setRefreshKey((k) => k + 1);
  };

  const goToStep = (updater: (current: StepIndex) => StepIndex) => {
    shouldFocusHeadingRef.current = true;
    setStep(updater);
  };

  if (hidden) return null;

  const dismiss = () => {
    setOnboardingDismissed(true);
    setHidden(true);
    onDismiss?.();
  };

  const complete = (after?: () => void) => {
    setOnboardingDismissed(true);
    setHidden(true);
    after?.();
    onComplete?.();
  };

  return (
    <section
      className={className ? `onb-shell ${className}` : 'onb-shell'}
      aria-label="First-launch setup"
    >
      <div className="onb-card">
        <header className="onb-header">
          <div className="onb-progress" aria-label={`Step ${step + 1} of ${TOTAL_STEPS}`}>
            <span className="onb-step-count">
              Step {step + 1} of {TOTAL_STEPS}
            </span>
            <div className="onb-dots" aria-hidden="true">
              {STEP_LABELS.map((label, idx) => (
                <span
                  key={label}
                  className={idx === step ? 'onb-dot onb-dot-active' : idx < step ? 'onb-dot onb-dot-done' : 'onb-dot'}
                />
              ))}
            </div>
          </div>
          <button type="button" className="onb-btn onb-btn-ghost" onClick={dismiss}>
            Skip
          </button>
        </header>

        <div className="onb-body">
          {step === 0 && (
            <div className="onb-step">
              <h1 ref={headingRef} tabIndex={-1} className="onb-title">
                Check this computer
              </h1>
              <p className="onb-subtitle">
                TOOL checks your local gateway, privacy lock, and starting model. No account is required to get started.
              </p>

              {readinessError && !checking && (
                <ErrorStateCard
                  preset={readinessError}
                  className="onb-error-inline"
                  primaryAction={
                    ERROR_STATE_PRESETS[readinessError].primaryActionLabel
                      ? {
                          label: ERROR_STATE_PRESETS[readinessError].primaryActionLabel,
                          onClick: handleRefresh,
                        }
                      : undefined
                  }
                />
              )}

              <ul className="onb-status-list" aria-live="polite">
                <li className="onb-status-row">
                  <div className="onb-status-copy">
                    <span className="onb-status-name">Local gateway</span>
                    <span className="onb-status-detail">{readiness.gatewayDetail}</span>
                  </div>
                  <span className={`onb-pill onb-pill-${statusTone(readiness.gateway)}`}>
                    {gatewayBadge(readiness.gateway)}
                  </span>
                </li>

                <li className="onb-status-row">
                  <div className="onb-status-copy">
                    <span className="onb-status-name">Local Only lock</span>
                    <span className="onb-status-detail">
                      {readiness.localOnlyLabel === AIRPLANE_BADGE
                        ? 'TOOL itself sends nothing off this computer while Airplane Mode is on.'
                        : readiness.localOnly === 'locked_by_host'
                        ? 'Enforced by the host environment and cannot be turned off here.'
                        : readiness.localOnly === 'on'
                          ? 'Third-party API providers are blocked while this is on.'
                          : readiness.localOnly === 'off'
                            ? 'API providers can be used when you explicitly allow them.'
                            : readiness.localOnly === 'forbidden'
                              ? 'This device may not do this.'
                              : readiness.localOnly === 'checking'
                                ? 'Reading privacy setting...'
                                : 'Could not confirm the current lock state.'}
                    </span>
                  </div>
                  <span className={`onb-pill onb-pill-${statusTone(readiness.localOnly)}`}>
                    {readiness.localOnlyLabel}
                  </span>
                </li>

                <li className="onb-status-row">
                  <div className="onb-status-copy">
                    <span className="onb-status-name">Starting model</span>
                    <span className="onb-status-detail">{readiness.startingModelLabel}</span>
                  </div>
                  <span className={`onb-pill onb-pill-${statusTone(readiness.startingModel)}`}>
                    {readiness.startingModel === 'checking'
                      ? 'Checking'
                      : readiness.startingModel === 'ready' || readiness.startingModel === 'builtin'
                        ? 'Set'
                        : readiness.startingModel === 'forbidden'
                          ? 'Blocked'
                          : 'Unknown'}
                  </span>
                </li>
              </ul>

              <div className="onb-inline-actions">
                <button
                  type="button"
                  className="onb-btn onb-btn-secondary"
                  onClick={handleRefresh}
                  disabled={checking}
                >
                  {checking ? 'Checking...' : 'Check again'}
                </button>
              </div>
            </div>
          )}

          {step === 1 && (
            <div className="onb-step">
              <h1 ref={headingRef} tabIndex={-1} className="onb-title">
                Privacy in plain words
              </h1>
              <p className="onb-subtitle">
                You decide whether messages stay on this computer or go to a provider you choose.
              </p>

              <div className="onb-info-grid">
                <div className="onb-info-card">
                  <h2 className="onb-info-title">When Local Only is on</h2>
                  <p className="onb-info-text">
                    Messages stay on this computer and run against local models. Third-party API providers are blocked.
                  </p>
                </div>

                <div className="onb-info-card">
                  <h2 className="onb-info-title">When you allow an API provider</h2>
                  <p className="onb-info-text">
                    Messages sent to that provider leave this computer using your own API key. They are no longer local-only.
                  </p>
                </div>

                <div className="onb-info-card">
                  <h2 className="onb-info-title">Locked by host</h2>
                  <p className="onb-info-text">
                    If your host sets <code>HARNESS_LOCAL_ONLY</code>, Local Only stays enforced and cannot be turned off from the UI.
                  </p>
                </div>
              </div>
            </div>
          )}

          {step === 2 && (
            <div className="onb-step">
              <h1 ref={headingRef} tabIndex={-1} className="onb-title">
                Start using TOOL
              </h1>
              <p className="onb-subtitle">
                Pick a place to begin, or jump straight into the workspace. You can revisit these options anytime.
              </p>

              <div className="onb-action-grid">
                <button
                  type="button"
                  className="onb-action-card"
                  onClick={() => complete(onStartChat)}
                >
                  <span className="onb-action-icon" aria-hidden="true">💬</span>
                  <span className="onb-action-copy">
                    <span className="onb-action-title">Start a new chat</span>
                    <span className="onb-action-desc">Open a fresh conversation with your starting model.</span>
                  </span>
                </button>

                <button
                  type="button"
                  className="onb-action-card"
                  onClick={() => complete(onReviewApprovals)}
                >
                  <span className="onb-action-icon" aria-hidden="true">✅</span>
                  <span className="onb-action-copy">
                    <span className="onb-action-title">Review pending approvals</span>
                    <span className="onb-action-desc">Check actions waiting for your decision before they run.</span>
                  </span>
                </button>

                <button
                  type="button"
                  className="onb-action-card"
                  onClick={() => complete(onOpenModels)}
                >
                  <span className="onb-action-icon" aria-hidden="true">⚙️</span>
                  <span className="onb-action-copy">
                    <span className="onb-action-title">Explore models</span>
                    <span className="onb-action-desc">See local models on this computer or configure a provider.</span>
                  </span>
                </button>
              </div>
            </div>
          )}
        </div>

        <footer className="onb-footer">
          <button
            type="button"
            className="onb-btn onb-btn-secondary"
            onClick={() => goToStep((s) => prevStep(s))}
            disabled={step === 0}
          >
            Back
          </button>

          {step < TOTAL_STEPS - 1 ? (
            <button
              type="button"
              className="onb-btn onb-btn-primary"
              onClick={() => goToStep((s) => nextStep(s))}
            >
              Continue
            </button>
          ) : (
            <button
              type="button"
              className="onb-btn onb-btn-primary"
              onClick={() => complete()}
            >
              Open TOOL
            </button>
          )}
        </footer>
      </div>
    </section>
  );
}
