import { useId } from 'react';
import { EFFORTS, EFFORT_NOTE, type Effort } from './autoModel';

/** How much Automatic should weigh speed or size. Shown only with Automatic. */
export function EffortPicker({ effort, onChange }: { effort: Effort; onChange: (effort: Effort) => void }) {
  const note = useId();
  return (
    <span className="control-group" style={{ flexWrap: 'wrap' }}>
      <select
        className="select-pill"
        style={{ maxWidth: '100%' }}
        aria-label="Effort"
        aria-describedby={note}
        // The gateway's own "auto" picks in the same order as Medium.
        value={effort === 'auto' ? 'medium' : effort}
        onChange={(e) => onChange(e.target.value as Effort)}
      >
        {EFFORTS.map(([value, label]) => (
          <option key={value} value={value}>
            Effort: {label}
          </option>
        ))}
      </select>
      <small id={note} className="muted-sm">
        {EFFORT_NOTE}
      </small>
    </span>
  );
}
