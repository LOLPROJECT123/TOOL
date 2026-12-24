import { useState } from 'react';
import type { ReactNode } from 'react';
import { Sheet } from '../shell/Sheet';
import { Icon } from '../shell/icons';
import { ICONS } from '../shell/iconPaths';
import type { SessionRecord } from '../../types';
import { privacyShortLabel } from './normalize';

export function ChatRows({ sessions, current, onOpen }: { sessions: SessionRecord[]; current?: string | null; onOpen: (id: string) => void }) {
  return (
    <ul className="m-rows">
      {sessions.map((s) => (
        <li key={s.id}>
          <button type="button" className="m-row" aria-current={s.id === current ? 'true' : undefined} onClick={() => onOpen(s.id)}>
            <span>{s.title}</span>
            <small>
              {s.model_id} · {privacyShortLabel(s.privacy_class)}
            </small>
          </button>
        </li>
      ))}
    </ul>
  );
}

interface Props {
  sessions: SessionRecord[] | null;
  problem: string | null;
  current: string | null;
  onOpen: (id: string) => void;
  onNew: () => void;
  onClose: () => void;
  /** The screen tabs, when the screen is too short to keep them below. */
  tabs: ReactNode;
}

export function Sidebar({ sessions, problem, current, onOpen, onNew, onClose, tabs }: Props) {
  const [search, setSearch] = useState('');
  const found = (sessions ?? []).filter((s) => (typeof s.title === 'string' ? s.title : '').toLowerCase().includes(search.toLowerCase()));
  return (
    <Sheet title="Chats" side onClose={onClose}>
      <div className="m-scroll">
        {problem && (
          <p className="m-problem" role="alert">
            {problem}
          </p>
        )}
        {!problem && sessions === null && <p>Loading chats…</p>}
        {sessions !== null && found.length === 0 && <p>{search ? 'No chat matches.' : 'No chats yet.'}</p>}
        <ChatRows sessions={found} current={current} onOpen={onOpen} />
      </div>
      <div className="m-bottom-bar">
        <input type="search" aria-label="Search chats" placeholder="Search chats" value={search} onChange={(e) => setSearch(e.target.value)} />
        <button type="button" className="m-pill m-strong" onClick={onNew}>
          <Icon path={ICONS.new} size={18} /> New
        </button>
      </div>
      {tabs}
    </Sheet>
  );
}
