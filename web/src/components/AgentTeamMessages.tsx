import { useState } from 'react';
import { lists, readNote, useRead } from './readOrSay';

// What the agents of one chat sent each other (#33). The owner's view only:
// nothing is sent from here.

interface Message {
  id: string;
  from_name: string;
  to_name: string;
  text: string;
  sent_at: string;
  read_at: string | null;
}

interface Log {
  messages: Message[];
  more: boolean;
}

const when = (iso: string) => new Date(iso).toLocaleString();

/** Closed until asked for, and nothing is read before a chat is picked. */
export function AgentTeamMessages({
  sessions,
  chats,
}: {
  sessions: { id: string; title?: string }[];
  /** Whether the list of chats has been read. */
  chats: 'loading' | 'ready' | 'failed';
}) {
  const [open, setOpen] = useState(false);
  const [chat, setChat] = useState('');
  const log = useRead<Log>(
    open && chat ? `/api/agents/team/log?session_id=${encodeURIComponent(chat)}` : null,
    (body) => lists(body, 'messages'),
  );

  let noChats = '';
  if (sessions.length === 0) {
    if (chats === 'loading') noChats = 'Reading the list of chats…';
    else if (chats === 'failed') noChats = 'Could not read the list of chats.';
    else noChats = 'There are no chats yet.';
  }

  return (
    <div>
      <h4>Messages between agents</h4>
      <button type="button" className="btn sm" aria-expanded={open} onClick={() => setOpen((o) => !o)}>
        {open ? 'Hide messages' : 'Show messages'}
      </button>
      {open && (
        <div style={{ marginTop: 8 }}>
          {noChats ? (
            <p style={{ fontSize: 12 }}>{noChats}</p>
          ) : (
            <div className="control-group" style={{ flexWrap: 'wrap', gap: 8 }}>
              <label style={{ fontSize: 13 }}>
                Messages of{' '}
                <select value={chat} onChange={(e) => setChat(e.target.value)}>
                  <option value="">Pick a chat</option>
                  {sessions.map((s) => (
                    <option key={s.id} value={s.id}>
                      {s.title ? `${s.title} (${s.id.slice(0, 8)})` : s.id}
                    </option>
                  ))}
                </select>
              </label>
              {chat && (
                <button type="button" className="btn sm" onClick={() => void log.again()}>
                  Read again
                </button>
              )}
            </div>
          )}
          {readNote([['the messages', log]], !!log.data?.messages.length)}
          {chat && !log.data && !log.problem && <p style={{ fontSize: 12 }}>Reading the messages…</p>}
          {log.data && !log.problem && log.data.messages.length === 0 && <p style={{ fontSize: 12 }}>No messages yet.</p>}
          {log.data?.messages.map((m) => (
            <div key={m.id} style={{ borderTop: '1px solid var(--border)', padding: '6px 0' }}>
              <div style={{ fontSize: 12 }}>
                {`${m.from_name} to ${m.to_name} · sent ${when(m.sent_at)} · ${m.read_at ? `read ${when(m.read_at)}` : 'not read yet'}`}
              </div>
              <div style={{ whiteSpace: 'pre-wrap', wordBreak: 'break-word' }}>{m.text}</div>
            </div>
          ))}
          {log.data?.more && <p style={{ fontSize: 12 }}>Only the newest 100 are shown.</p>}
        </div>
      )}
    </div>
  );
}
