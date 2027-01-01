import { useEffect, useRef, useState, useSyncExternalStore } from 'react';
import { readNote, useRead } from './readOrSay';
import { clearResult, stopSuggestion, suggest, suggestion, watchSuggestion } from './suggestRun';

// "Suggest notes from a chat" (#35). A model on this computer reads one saved
// chat and adds notes to the waiting list. Only the button starts it, and
// leaving the page does not stop it.

interface Chat {
  id: string;
  title?: string;
}

const named = (c: Chat) => c.title || `Chat ${c.id.slice(0, 8)}`;

export function SuggestNotes({ activeSessionId, onDone }: { activeSessionId: string | null; onDone: () => void }) {
  const chats = useRead<Chat[]>('/api/sessions', Array.isArray);
  const { busy, stopping, chat, notice, ended } = useSyncExternalStore(watchSuggestion, suggestion);
  // Opened again while a run or its result is shown, the panel is on that chat.
  const [picked, setPicked] = useState(() => {
    const last = suggestion();
    return last.busy || last.notice ? (last.chat?.id ?? '') : '';
  });

  const seen = useRef(ended);
  // The newest `onDone`, so that a new one does not run the effect again.
  const done = useRef(onDone);
  useEffect(() => {
    done.current = onDone;
  });
  useEffect(() => {
    if(seen.current === ended) return;
    seen.current = ended;
    done.current();
  }, [ended]);

  // The open chat first, then the others as the gateway lists them.
  const list = chats.problem ? [] : (chats.data ?? []);
  const ordered = [...list.filter((c) => c.id === activeSessionId), ...list.filter((c) => c.id !== activeSessionId)];
  const chosen = ordered.find((c) => c.id === picked) ?? ordered[0];

  return (
    <div style={{ borderTop: '1px solid var(--border)', padding: '10px 0', display: 'flex', flexDirection: 'column', gap: 6 }}>
      <strong>Suggest notes from a chat</strong>
      <span>
        A model on this computer reads the newest part of the chosen chat and suggests up to five notes, or changes to notes
        in use: new text for one, or its removal. Nothing is used until
        you approve it. Opening another page of TOOL does not stop it; closing or reloading this window does.
        New notes appear in the waiting list.
      </span>
      {readNote([['the chats', chats]])}
      {!chats.problem && chats.data && ordered.length === 0 && <span>There are no saved chats yet.</span>}
      <div className="control-group">
        <select
          aria-label="Chat to read"
          value={chosen?.id ?? ''}
          disabled={busy || !chosen}
          onChange={(e) => {
            setPicked(e.target.value);
            clearResult();
          }}
        >
          {ordered.map((c) => (
            <option key={c.id} value={c.id}>
              {named(c)}
              {c.id === activeSessionId ? ' (open)' : ''}
            </option>
          ))}
        </select>
        {busy ? (
          <button
            key="stop"
            type="button"
            className="btn sm"
            disabled={stopping}
            // The second click of a double click on Suggest lands here.
            onClick={(e) => {
              if (e.detail < 2) void stopSuggestion();
            }}
          >
            {stopping ? 'Stopping…' : 'Stop'}
          </button>
        ) : (
          <button
            key="suggest"
            type="button"
            className="btn sm"
            disabled={!chosen}
            onClick={() => chosen && void suggest({ id: chosen.id, title: named(chosen) })}
          >
            Suggest notes
          </button>
        )}
      </div>
      {/* Always there, so that what appears in it is announced. */}
      <div role="status">{busy && chat ? `Reading “${chat.title}”…` : ''}</div>
      <div role="status">{notice && chat ? `“${chat.title}”: ${notice}` : ''}</div>
    </div>
  );
}
