import { useId } from 'react';
import { EMPTY_STATE_PRESETS, type EmptyStateKey } from './logic';
import './onboarding.css';

export interface EmptyStateActionProps {
  label: string;
  onClick: () => void;
  disabled?: boolean;
}

export interface EmptyStateCardProps {
  preset?: EmptyStateKey;
  icon?: string;
  title?: string;
  description?: string;
  note?: string;
  primaryAction?: EmptyStateActionProps;
  secondaryAction?: EmptyStateActionProps;
  role?: 'status' | 'region';
  className?: string;
}

export function EmptyStateCard({
  preset,
  icon,
  title,
  description,
  note,
  primaryAction,
  secondaryAction,
  role,
  className,
}: EmptyStateCardProps) {
  const base = preset ? EMPTY_STATE_PRESETS[preset] : undefined;
  const resolvedIcon = icon ?? base?.icon;
  const resolvedTitle = title ?? base?.title ?? '';
  const resolvedDescription = description ?? base?.description ?? '';
  const resolvedNote = note ?? base?.note;
  const resolvedRole = role ?? base?.role ?? 'status';
  const headingId = useId();

  return (
    <section
      className={className ? `onb-empty ${className}` : 'onb-empty'}
      aria-labelledby={headingId}
    >
      {resolvedIcon && (
        <div className="onb-empty-icon" aria-hidden="true">
          {resolvedIcon}
        </div>
      )}
      <div
        className="onb-empty-copy"
        role={resolvedRole === 'status' ? 'status' : undefined}
        aria-live={resolvedRole === 'status' ? 'polite' : undefined}
      >
        <h2 id={headingId} className="onb-empty-title">{resolvedTitle}</h2>
        {resolvedDescription && <p className="onb-empty-desc">{resolvedDescription}</p>}
        {resolvedNote && <p className="onb-empty-note">{resolvedNote}</p>}
      </div>
      {(primaryAction || secondaryAction) && (
        <div className="onb-empty-actions">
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
