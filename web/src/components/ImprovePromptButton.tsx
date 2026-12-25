import React, { useEffect, useRef, useState } from 'react';
import { isStoppedReply, Run, STOP_FAILED, stoppedNote } from '../stops';

// Improve prompt (#71): asks the local "improve" utility model for a clearer
// version of the draft. It never replaces or sends anything by itself: the
// user sees a word diff and chooses Accept or Reject. If the draft changes
// while the suggestion is open, the suggestion is dropped.

interface Props {
  text: string;
  sessionId?: string | null;
  onAccept: (improved: string) => void;
}

type Piece = { kind: 'same' | 'add' | 'del'; text: string };

/** Word-level diff (longest common subsequence). */
export function wordDiff(a: string, b: string): Piece[] {
  const A = a.split(/(\s+)/).filter((s) => s !== '');
  const B = b.split(/(\s+)/).filter((s) => s !== '');
  if (A.length * B.length > 4_000_000) {
    return [
      { kind: 'del', text: a },
      { kind: 'add', text: b },
    ];
  }
  const dp: number[][] = Array.from({ length: A.length + 1 }, () => new Array(B.length + 1).fill(0));
  for (let i = A.length - 1; i >= 0; i--) {
    for (let j = B.length - 1; j >= 0; j--) {
      dp[i][j] = A[i] === B[j] ? dp[i + 1][j + 1] + 1 : Math.max(dp[i + 1][j], dp[i][j + 1]);
    }
  }
  const out: Piece[] = [];
  const push = (kind: Piece['kind'], text: string) => {
    const last = out[out.length - 1];
    if (last && last.kind === kind) last.text += text;
    else out.push({ kind, text });
  };
  let i = 0;
  let j = 0;
  while (i < A.length && j < B.length) {
    if (A[i] === B[j]) {
      push('same', A[i]);
      i++;
      j++;
    } else if (dp[i + 1][j] >= dp[i][j + 1]) {
      push('del', A[i++]);
    } else {
      push('add', B[j++]);
    }
  }
  while (i < A.length) push('del', A[i++]);
  while (j < B.length) push('add', B[j++]);
  return out;
}

export const ImprovePromptButton: React.FC<Props> = ({ text, sessionId, onAccept }) => {
  const [busy, setBusy] = useState(false);
  const [includeContext, setIncludeContext] = useState(false);
  const [suggestion, setSuggestion] = useState<{ original: string; improved: string; model: string; contextUsed: boolean } | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [stopping, setStopping] = useState(false);
  // The request a Stop would end.
  const running = useRef<Run | null>(null);

  // Drop the suggestion as soon as the draft is edited.
  useEffect(() => {
    if (suggestion && text !== suggestion.original) {
      setSuggestion(null);
      setNotice('Suggestion dropped because the text changed.');
    }
  }, [text, suggestion]);

  const release = () => {
    running.current = null;
    setBusy(false);
    setStopping(false);
  };

  const stop = async () => {
    const run = running.current;
    if (!run) return;
    setNotice(null);
    const result = await run.stop(() => setStopping(true));
    if (result === null || running.current !== run) return;
    if (result === 'stopped') {
      release();
      setNotice(stoppedNote(false));
      return;
    }
    setStopping(false);
    if (result === 'failed') setNotice(STOP_FAILED);
  };

  const improve = async () => {
    if (!text.trim() || busy) return;
    const run = new Run();
    running.current = run;
    setBusy(true);
    setNotice(null);
    setSuggestion(null);
    const asked = text;
    try {
      const res = await fetch('/api/prompt/improve', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', ...run.headers() },
        body: JSON.stringify({ text: asked, include_context: includeContext, session_id: includeContext ? sessionId : null }),
      });
      const d = await res.json().catch(() => null);
      // Already stopped: nothing that comes now is shown.
      if (run.over) return;
      if (isStoppedReply(res.status, d)) {
        setNotice(stoppedNote(false));
      } else if (!res.ok) {
        setNotice(d?.error || `Improve prompt failed (HTTP ${res.status}).`);
      } else if (typeof d?.changed !== 'boolean' || (d.changed && typeof d.improved !== 'string')) {
        setNotice('Improve prompt got an answer it could not read.');
      } else if (!d.changed) {
        setNotice('No changes suggested.');
      } else {
        setNotice(null);
        setSuggestion({ original: asked, improved: d.improved, model: d.model, contextUsed: !!d.context_used });
      }
    } catch {
      if (!run.over) setNotice('The connection was lost. Improve prompt got no answer.');
    } finally {
      run.finish();
      if (running.current === run) release();
    }
  };

  return (
    <>
      {busy ? (
        <button
          key="stop"
          type="button"
          className="btn sm"
          disabled={stopping}
          style={{ minHeight: 44, minWidth: 44 }}
          // The second click of a double click on Improve lands here.
          onClick={(e) => {
            if (e.detail < 2) void stop();
          }}
        >
          {stopping ? 'Stopping…' : 'Stop improving'}
        </button>
      ) : (
        <button
          key="improve"
          type="button"
          className="btn sm"
          onClick={improve}
          disabled={!text.trim()}
          title="Suggest a clearer version using your local Improve model. Nothing is sent to a paid service."
        >
          Improve
        </button>
      )}
      <label style={{ fontSize: 11.5, display: 'flex', alignItems: 'center', gap: 4 }} title="Off by default. Recent messages stay on your local model.">
        <input type="checkbox" checked={includeContext} onChange={(e) => setIncludeContext(e.target.checked)} />
        use recent chat
      </label>
      {(suggestion || notice) && (
        <div
          role="dialog"
          aria-label="Improved prompt suggestion"
          className="card"
          style={{
            position: 'fixed',
            left: '50%',
            bottom: 140,
            transform: 'translateX(-50%)',
            width: 'min(680px, 92vw)',
            maxHeight: '50vh',
            overflowY: 'auto',
            zIndex: 50,
            boxShadow: '0 8px 30px rgba(0,0,0,0.2)',
          }}
        >
          {notice && !suggestion && (
            <div style={{ display: 'flex', justifyContent: 'space-between', gap: 8, fontSize: 13 }}>
              <span role="status">{notice}</span>
              <button type="button" className="btn sm" onClick={() => setNotice(null)}>
                Close
              </button>
            </div>
          )}
          {suggestion && (
            <>
              <div style={{ fontSize: 12, color: 'var(--text-secondary)', marginBottom: 6 }}>
                Suggestion from {suggestion.model} (local){suggestion.contextUsed ? ', using recent chat' : ''}. Mentions, commands, code,
                links and files were kept exactly.
              </div>
              <div style={{ whiteSpace: 'pre-wrap', fontSize: 13, lineHeight: 1.5 }}>
                {wordDiff(suggestion.original, suggestion.improved).map((p, i) =>
                  p.kind === 'same' ? (
                    <span key={i}>{p.text}</span>
                  ) : p.kind === 'add' ? (
                    <ins key={i} style={{ background: 'rgba(40,160,80,0.18)', textDecoration: 'none' }}>
                      {p.text}
                    </ins>
                  ) : (
                    <del key={i} style={{ background: 'rgba(200,60,60,0.15)' }}>
                      {p.text}
                    </del>
                  )
                )}
              </div>
              <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8, marginTop: 10 }}>
                <button type="button" className="btn sm" onClick={() => setSuggestion(null)}>
                  Reject
                </button>
                <button
                  type="button"
                  className="btn sm primary"
                  onClick={() => {
                    // Only if the draft is still what was improved.
                    if (text === suggestion.original) onAccept(suggestion.improved);
                    setSuggestion(null);
                  }}
                >
                  Accept
                </button>
              </div>
            </>
          )}
        </div>
      )}
    </>
  );
};
