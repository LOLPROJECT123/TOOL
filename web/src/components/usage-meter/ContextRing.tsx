interface ContextRingProps {
  /** Percentage 0..100 when known, or null when unknown. */
  percent: number | null;
  size?: number;
  strokeWidth?: number;
  className?: string;
}

export function ContextRing({ percent, size = 18, strokeWidth = 2.2, className }: ContextRingProps) {
  const radius = (size - strokeWidth) / 2;
  const circumference = 2 * Math.PI * radius;
  const center = size / 2;
  const known = percent !== null && Number.isFinite(percent);
  const clamped = known ? Math.max(0, Math.min(100, percent)) : 0;
  const dashOffset = circumference - (clamped / 100) * circumference;

  const toneClass = !known
    ? 'um-ring-unknown'
    : clamped >= 95
      ? 'um-ring-danger'
      : clamped >= 80
        ? 'um-ring-warn'
        : 'um-ring-ok';

  return (
    <svg
      className={className ? `um-ring ${toneClass} ${className}` : `um-ring ${toneClass}`}
      width={size}
      height={size}
      viewBox={`0 0 ${size} ${size}`}
      aria-hidden="true"
    >
      <circle
        className="um-ring-track"
        cx={center}
        cy={center}
        r={radius}
        fill="none"
        strokeWidth={strokeWidth}
        strokeDasharray={known ? undefined : '2.5 2.5'}
      />
      {known && (
        <circle
          className="um-ring-arc"
          cx={center}
          cy={center}
          r={radius}
          fill="none"
          strokeWidth={strokeWidth}
          strokeDasharray={circumference}
          strokeDashoffset={dashOffset}
          strokeLinecap="round"
          transform={`rotate(-90 ${center} ${center})`}
        />
      )}
    </svg>
  );
}
