import { useId } from 'react';
import { ERROR_STATE_PRESETS, type ErrorStateKey } from './logic';
import './onboarding.css';

export interface ErrorStateActionProps {
  label: string;
  onClick: () => void;
  disabled?: boolean;
}

export interface ErrorStateCardProps {
  preset?: ErrorStateKey;
  icon?: string;
  title?: string;
  description?: string;
  /** Optional plain-text error detail from the gateway (never rendered as HTML). */
  detail?: string;
  note?: string;
  primaryAction?: ErrorStateActionProps;
  secondaryAction?: ErrorStateActionProps;
  role?: 'alert' | 'status';
  className?: string;
}

export function ErrorStateCard({
  preset,
  icon,
  title,
  description,
  detail,
  note,
  primaryAction,
  secondaryAction,
  role,
  className,
}: ErrorStateCardProps) {
  const base = preset ? ERROR_STATE_PRESETS[preset] : undefined;
  const resolvedIcon = icon ?? base?.icon;
  const resolvedTitle = title ?? base?.title ?? '';
  const resolvedDescription = description ?? base?.description ?? '';
  const resolvedNote = note ?? base?.note;
  const resolvedRole = role ?? base?.role ?? 'alert';
  const isAlert = resolvedRole === 'alert';
  const headingId = useId();

  return (
    <section
      className={className ? `onb-error ${isAlert ? 'onb-error-alert' : 'onb-error-status'} ${className}` : `onb-error ${isAlert ? 'onb-error-alert' : 'onb-error-status'}`}
      aria-labelledby={headingId}
    >
      {resolvedIcon && (
        <div className="onb-error-icon" aria-hidden="true">
          {resolvedIcon}
        </div>
      )}
      <div
        className="onb-error-copy"
        role={resolvedRole}
        aria-live={isAlert ? 'assertive' : 'polite'}
      >
        <h2 id={headingId} className="onb-error-title">{resolvedTitle}</h2>
        {resolvedDescription && <p className="onb-error-desc">{resolvedDescription}</p>}
        {detail && <p className="onb-error-detail">{detail}</p>}
        {resolvedNote && <p className="onb-error-note">{resolvedNote}</p>}
      </div>
      {(primaryAction || secondaryAction) && (
        <div className="onb-error-actions">
          {primaryAction && (
            <button
              type="button"
              className="onb-btn onb-btn-primary"
              onClick={primaryAction.onClick}
              disabled={primaryAction.disabled}
            >
              {primaryAction.label}
            </button>
          )}
          {secondaryAction && (
            <button
              type="button"
              className="onb-btn onb-btn-secondary"
              onClick={secondaryAction.onClick}
              disabled={secondaryAction.disabled}
            >
              {secondaryAction.label}
            </button>
          )}
        </div>
      )}
    </section>
  );
}
