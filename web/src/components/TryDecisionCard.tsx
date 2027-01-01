import React, { useRef, useState } from 'react';
import { askDecision, choices, recordText, sendMark, sureness, whyNone, type Decided, type Marked } from './tryDecision';

// "Try a decision" (#28): one question to the local decision helper, and the
// owner's mark on its answer, which is what fills the calibration table.

interface Props {
  /** The model set as Decision helper; null: none; undefined: not known. */
  current?: { provider: string; model_id: string } | null;
  /** The calibration table. It is read again after each mark. */
  children?: React.ReactNode;
}

interface Try {
  asking: boolean;
  decision?: Decided;
  problem?: string;
  /** The mark last pressed, and how it went (null: under way). */
  mark?: { correct: boolean; result: Marked | null };
}

const marked = ({ correct, result }: NonNullable<Try['mark']>) => {
  if (result === null) return 'Saving your mark…';
  if (result === 'marked') return `Marked ${correct ? 'right' : 'wrong'}.`;
  if (result === 'unconfirmed') return 'Your mark could not be confirmed. The table is being read again; you can also mark it again.';
  return `Not marked: ${result.refused}`;
};

const small = { fontSize: 12, color: 'var(--text-secondary)' };

export const TryDecisionCard: React.FC<Props> = ({ current, children }) => {
  const [input, setInput] = useState('');
  const [typed, setTyped] = useState('question, writing, code, something else');
  const [tried, setTried] = useState<Try | null>(null);
  const [reads, setReads] = useState(0);
  // The try on the screen. A higher number makes what is still under way late.
  const newest = useRef(0);
  // Set at the press itself, so that a second press finds it before a redraw.
  const busy = useRef(false);

  const labels = choices(typed);
  const ready = !!current && !!input.trim() && labels.length > 1;

  // Changed words are a new try: what is shown, or still coming, is for the old ones.
  const change = (set: (v: string) => void) => (e: { target: { value: string } }) => {
    set(e.target.value);
    newest.current++;
    busy.current = false;
    setTried(null);
  };

  const ask = async () => {
    if (!ready || busy.current) return;
    busy.current = true;
    const mine = ++newest.current;
    setTried({ asking: true });
    const answer = await askDecision(input, labels);
    if (mine !== newest.current) return;
    busy.current = false;
    setTried({ asking: false, ...answer });
  };

  const d = tried?.decision;
  const sent = tried?.mark?.result;
  // Marked, refused or under way: nothing more to send for this answer.
  const closed = !!tried?.mark && sent !== 'unconfirmed';

  const mark = async (correct: boolean) => {
    if (!d || closed || busy.current) return;
    busy.current = true;
    const mine = newest.current;
    setTried({ asking: false, decision: d, mark: { correct, result: null } });
    const result = await sendMark(d.id, correct);
    // Late or not, it may have been stored.
    setReads((n) => n + 1);
    if (mine !== newest.current) return;
    busy.current = false;
    setTried({ asking: false, decision: d, mark: { correct, result } });
  };

  return (
    <div style={{ marginTop: 14 }}>
      <div style={{ fontWeight: 600 }}>Try a decision</div>
      <div style={{ ...small, margin: '4px 0' }}>
        Type a request and see which of your choices the decision helper picks. It changes nothing else.{' '}
        {current
          ? `It is answered by ${current.provider} / ${current.model_id}, the local model set as Decision helper.`
          : current === null
            ? 'No model is set for the decision helper. Set one under Decision helper first.'
            : 'Which local model would answer is not known, so trying is off.'}
      </div>
      <div style={{ display: 'flex', flexDirection: 'column', gap: 6, alignItems: 'flex-start' }}>
        <textarea className="text-input" aria-label="Request to try" placeholder="e.g. why does this test fail?" rows={3} value={input} onChange={change(setInput)} style={{ width: '100%' }} />
        <label style={{ fontSize: 12.5, width: '100%' }}>
          Choices, separated by commas
          <input className="text-input" aria-label="Choices" value={typed} onChange={change(setTyped)} style={{ width: '100%' }} />
        </label>
        <button type="button" className="btn sm" disabled={!ready} aria-disabled={!!tried?.asking} onClick={() => void ask()}>
          Try it
        </button>
      </div>
      <div style={{ ...small, marginTop: 4 }}>
        Kept on this computer for each try: your list of choices, the answer (also one it was not sure enough to show), how sure it
        said it was, why there was no decision, which model, how long it took, your mark, and the time. A timing record of the
        question is kept too, while timing is recorded. The text you type is not stored: only a fingerprint of it.
      </div>
      <div role="status" style={{ fontSize: 13 }}>
        {tried?.asking && <p>Asking the local model…</p>}
        {tried?.problem && <p>{tried.problem}</p>}
        {d && (
          <>
            <p>
              <strong>{d.value === null ? 'No decision.' : `It would choose: ${d.value}`}</strong>{' '}
              {d.value === null && `${whyNone(d.abstain_reason)} `}
              {/* The figure is for "none, or wrong": without a choice in mind it says nothing about how sure the model is. */}
              {(d.value !== null || d.abstain_reason === 'unsure') && sureness(d.p_null)}
            </p>
            {(d.value !== null || d.abstain_reason === 'unsure') && d.p_null !== null && <p>{recordText(d.record)}</p>}
            <p style={small}>
              {d.latency_ms === null ? `${d.provider} / ${d.model} answered. Time taken: not known.` : `${d.provider} / ${d.model} answered in ${d.latency_ms} ms.`}{' '}
              The model gives no other reason.
            </p>
          </>
        )}
        {tried?.mark && <p>{marked(tried.mark)}</p>}
      </div>
      {d && d.value !== null && (
        <div style={{ display: 'flex', gap: 8, alignItems: 'center', fontSize: 13 }}>
          Was that right?
          {[true, false].map((correct) => (
            // Not `disabled`, which would drop the keyboard focus.
            <button key={String(correct)} type="button" className="btn sm" aria-disabled={closed} onClick={() => void mark(correct)}>
              {correct ? 'Right' : 'Wrong'}
            </button>
          ))}
        </div>
      )}
      {/* A new key puts the table up afresh, which reads it again. */}
      <div key={reads}>{children}</div>
    </div>
  );
};
