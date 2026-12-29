import { useRef, useState, useSyncExternalStore } from 'react';
import { allCopies, applicable, applyChanges, type Because, type FileLine, NOTHING, readChanges, watchCopies } from './agentApplyState';

// Bringing one agent copy's changes into the project (#31, #33). Only the
// buttons start anything, and leaving the page does not stop an apply.

const LONG = { overflowWrap: 'anywhere' } as const;
const LIST = { margin: '4px 0', paddingLeft: 18, maxHeight: 200, overflowY: 'auto' } as const;

// A list that scrolls can be reached by keyboard.
const files = (title: string, list: FileLine[]) => (
  <ul style={LIST} tabIndex={0} aria-label={title}>
    {list.map((f, i) => (
      <li key={i} style={LONG}>
        {f.change}: <code>{f.path}</code>
        {f.marks.length > 0 && ` (${f.marks.join('; ')})`}
      </li>
    ))}
  </ul>
);

const reasons = (title: string, list: Because[]) => (
  <div>
    <strong>{title}</strong>
    <ul style={LIST} tabIndex={0} aria-label={title}>
      {list.map((r, i) => (
        <li key={i} style={LONG}>
          <code>{r.path}</code>: {r.why}
        </li>
      ))}
    </ul>
  </div>
);

export function AgentApply({ taskId, name }: { taskId: string; name: string }) {
  const { busy, changes, said, written, notWritten } = useSyncExternalStore(watchCopies, allCopies)[taskId] ?? NOTHING;
  // The hash a confirmation is being asked for: other changes ask again.
  const [asking, setAsking] = useState('');
  const can = applicable(changes) && !busy;
  const confirming = can && asking === changes.hash;
  const none = changes?.files?.length === 0;
  const status = useRef<HTMLDivElement>(null);
  // Set by Cancel: the button it brings back takes the focus.
  const toAsk = useRef(false);
  const stay = written?.filter((f) => f.change !== 'removed') ?? [];
  const gone = written?.filter((f) => f.change === 'removed') ?? [];

  return (
    <div style={{ marginTop: 6, display: 'flex', flexDirection: 'column', gap: 6, minWidth: 0, fontSize: 13 }}>
      <div className="control-group">
        <button
          type="button"
          className="btn sm"
          aria-disabled={!!busy || undefined}
          aria-label={`Show changes in the copy of ${name}`}
          onClick={() => {
            setAsking('');
            void readChanges(taskId);
          }}
        >
          Show changes
        </button>
      </div>
      {/* Always there, so that what appears in it is announced. */}
      <div ref={status} role="status" tabIndex={-1} style={LONG}>
        {said}
      </div>
      {busy === 'applying' && (
        <div>Leaving this page or closing this window does not stop it. Closing or reloading the window loses the answer here.</div>
      )}
      {stay.length > 0 && (
        <div>
          <strong>Written to your project</strong>
          {files('Written to your project', stay)}
        </div>
      )}
      {gone.length > 0 && (
        <div>
          <strong>Removed from your project</strong>
          {files('Removed from your project', gone)}
        </div>
      )}
      {notWritten && reasons(notWritten.title, notWritten.list)}

      {changes && (
        <>
          {changes.files === null && <div>Changed files: unknown.</div>}
          {changes.files && changes.files.length > 0 && files(`Changed files in the copy of ${name}`, changes.files)}
          {none && changes.refused?.length === 0 && <div>This copy has no changes to apply.</div>}
          {changes.refused === null && <div>Files that cannot be applied: unknown.</div>}
          {changes.refused && changes.refused.length > 0 && reasons('These files stop the whole copy from being applied', changes.refused)}
          {changes.leftOut === null && <div>Files git ignores: unknown.</div>}
          {changes.leftOut && changes.leftOut.length > 0 && (
            <div style={LONG}>Ignored by git and left out: {changes.leftOut.join(', ')}</div>
          )}
          {changes.diff === null && <div>The changed lines: unknown.</div>}
          {changes.diff && (
            <details>
              <summary>Changed lines</summary>
              <pre
                tabIndex={0}
                aria-label={`Changed lines in the copy of ${name}`}
                style={{ maxWidth: '100%', maxHeight: 360, overflow: 'auto' }}
              >
                {changes.diff}
              </pre>
            </details>
          )}
          {changes.canApply === null && <div>Whether these can be applied: unknown.</div>}

          {!none && (
            <div>
              This writes the files of your project. Nothing is committed or staged. If you changed one of these files yourself
              since the copy was made, nothing is applied.
            </div>
          )}
          {confirming ? (
            <div role="group" aria-label={`Apply the changes of ${name}?`} className="control-group">
              <span>Apply these changes now?</span>
              <button
                key="yes"
                type="button"
                className="btn sm"
                // The second click of a double click on the first button lands here.
                onClick={(e) => {
                  if (e.detail >= 2) return;
                  setAsking('');
                  status.current?.focus();
                  void applyChanges(taskId, asking);
                }}
              >
                Yes, apply
              </button>
              <button
                key="no"
                type="button"
                className="btn sm"
                autoFocus
                onClick={() => {
                  toAsk.current = true;
                  setAsking('');
                }}
              >
                Cancel
              </button>
            </div>
          ) : (
            !none && (
              <div className="control-group">
                <button
                  key="ask"
                  ref={(el) => {
                    if (!el || !toAsk.current) return;
                    toAsk.current = false;
                    el.focus();
                  }}
                  type="button"
                  className="btn sm"
                  disabled={!busy && !can}
                  aria-disabled={!!busy || undefined}
                  onClick={() => can && setAsking(changes.hash)}
                >
                  Apply these changes to your project
                </button>
              </div>
            )
          )}
        </>
      )}
    </div>
  );
}
