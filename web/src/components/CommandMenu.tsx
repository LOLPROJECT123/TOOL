import React, { useEffect, useRef, useState } from 'react';

// Slash commands (#110). The gateway owns the list and decides whether text
// is a message, a command or unknown; only a message is ever sent to a model.
// A command does exactly what its button does.

interface Command {
  name: string;
  aliases: string[];
  group: string;
  help: string;
  takes_args: boolean;
  available: boolean;
  reason: string | null;
}

interface Skill {
  name: string;
  help: string;
  on: boolean;
  available: boolean;
  reason: string | null;
}

type Entry = { kind: 'command'; command: Command } | { kind: 'skill'; skill: Skill };

export type ActionName =
  | 'new'
  | 'sessions'
  | 'compact'
  | 'stop'
  | 'model'
  | 'settings'
  | 'usage'
  | 'approvals'
  | 'skills'
  | 'memory'
  | 'agents'
  | 'eval';

export type SlashActions = Record<ActionName, () => void> & { btw: (question: string) => void };

interface Options {
  text: string;
  setText: (text: string) => void;
  sessionId: string | null;
  /** A reply is being written. */
  running: boolean;
  /** The composer's normal send: no argument sends the draft. */
  send: (text?: string) => void;
  actions: SlashActions;
}

/** The command word being typed, or null when the text isn't one. */
const typedWord = (text: string) => /^\/([^\s/\\]*)$/.exec(text)?.[1]?.toLowerCase() ?? null;

export function useSlashCommands({ text, setText, sessionId, running, send, actions }: Options) {
  const [commands, setCommands] = useState<Command[]>([]);
  const [skills, setSkills] = useState<Skill[]>([]);
  const [index, setIndex] = useState(0);
  const [dismissed, setDismissed] = useState<string | null>(null);
  const [notice, setNotice] = useState<{ for: string; message: string } | null>(null);
  const busy = useRef(false);
  const textRef = useRef(text);
  useEffect(() => {
    textRef.current = text;
  }, [text]);

  const word = typedWord(text);
  const listing = word !== null && dismissed !== text;

  useEffect(() => {
    if (!listing) return;
    let stale = false;
    fetch(`/api/commands${sessionId ? `?session_id=${encodeURIComponent(sessionId)}` : ''}`)
      .then(async (res) => {
        if (!res.ok) throw new Error(String(res.status));
        const data = await res.json();
        if (stale) return;
        setCommands(data.commands ?? []);
        setSkills(data.skills ?? []);
      })
      .catch(() => {
        if (!stale) setNotice({ for: textRef.current, message: 'Could not load the command list from the gateway.' });
      });
    return () => {
      stale = true;
    };
  }, [listing, sessionId, running]);

  useEffect(() => setIndex(0), [word]);

  const entries: Entry[] = [];
  if (listing && word !== null) {
    const exact = (c: Command) => (c.name === word || c.aliases.includes(word) ? 0 : 1);
    commands
      .filter(
        (c) =>
          c.name.startsWith(word) ||
          c.aliases.some((a) => a.startsWith(word)) ||
          (word.length > 2 && c.help.toLowerCase().includes(word)),
      )
      .sort((a, b) => exact(a) - exact(b))
      .forEach((command) => entries.push({ kind: 'command', command }));
    skills
      .filter((s) => `$${s.name}`.toLowerCase().includes(word))
      .forEach((skill) => entries.push({ kind: 'skill', skill }));
  }
  const open = entries.length > 0;
  const active = Math.min(index, entries.length - 1);

  const run = (name: string, args: string) => {
    if (name === 'help') {
      setDismissed(null);
      setText('/');
      return;
    }
    setText('');
    if (name === 'btw') actions.btw(args);
    else actions[name as ActionName]?.();
  };

  const turnOnSkill = async (skill: Skill) => {
    if (!sessionId) return;
    try {
      const res = await fetch(`/api/skill-packs/session/${encodeURIComponent(sessionId)}`, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ name: skill.name, on: true }),
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok) {
        setNotice({ for: textRef.current, message: data.error ?? `Could not turn the skill on (${res.status}).` });
        return;
      }
      setText('');
      setNotice({ for: '', message: `Skill ${skill.name} is on for this chat.` });
    } catch {
      setNotice({ for: textRef.current, message: 'Could not reach the gateway. The skill was not turned on.' });
    }
  };

  const choose = (entry: Entry) => {
    const item = entry.kind === 'command' ? entry.command : entry.skill;
    if (!item.available) {
      setNotice({ for: text, message: item.reason ?? 'Not available right now.' });
      return;
    }
    if (entry.kind === 'skill') void turnOnSkill(entry.skill);
    else if (entry.command.takes_args) setText(`/${entry.command.name} `);
    else run(entry.command.name, '');
  };

  const submit = async () => {
    if (!text.trim().startsWith('/')) {
      send();
      return;
    }
    if (busy.current) return;
    busy.current = true;
    const asked = text;
    const fail = (message: string) => setNotice({ for: asked, message });
    try {
      const res = await fetch('/api/commands/parse', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ text: asked, session_id: sessionId }),
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok) throw new Error(data.error);
      if (textRef.current !== asked) return;
      if (data.kind === 'text') {
        // While a reply is being written the draft stays, as for any message.
        if (running) return;
        setText('');
        send(data.text);
      } else if (data.kind === 'command') {
        if (data.available) run(data.name, data.args ?? '');
        else fail(data.reason ?? 'Not available right now.');
      } else {
        fail(data.message ?? 'Unknown command.');
      }
    } catch {
      fail('Could not check the command, so nothing was sent.');
    } finally {
      busy.current = false;
    }
  };

  /** True when the key belongs to the menu (or to text being composed). */
  const onKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.nativeEvent.isComposing || e.keyCode === 229) return true;
    if (!open) return false;
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      const step = e.key === 'ArrowDown' ? 1 : -1;
      setIndex((active + step + entries.length) % entries.length);
      return true;
    }
    if (e.key === 'Escape') {
      e.preventDefault();
      setDismissed(text);
      return true;
    }
    const entry = entries[active];
    if (e.key === 'Tab' && !e.shiftKey && entry.kind === 'command') {
      e.preventDefault();
      setText(`/${entry.command.name} `);
      return true;
    }
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      choose(entry);
      return true;
    }
    return false;
  };

  useEffect(() => {
    if (open) document.getElementById(`slash-opt-${active}`)?.scrollIntoView({ block: 'nearest' });
  }, [open, active]);

  const inputProps = {
    'aria-autocomplete': 'list' as const,
    'aria-controls': open ? 'slash-menu' : undefined,
    'aria-activedescendant': open ? `slash-opt-${active}` : undefined,
  };

  const menu = (
    <>
      {open && (
        <ul
          id="slash-menu"
          role="listbox"
          aria-label="Commands"
          style={{
            listStyle: 'none',
            margin: '0 0 8px',
            padding: 4,
            maxHeight: '40vh',
            overflowY: 'auto',
            border: '1px solid var(--border)',
            borderRadius: 'var(--radius-md)',
            background: 'var(--bg-surface)',
          }}
        >
          {entries.map((entry, i) => {
            const item = entry.kind === 'command' ? entry.command : entry.skill;
            const label = entry.kind === 'command' ? `/${entry.command.name}` : `$${entry.skill.name}`;
            const aliases = entry.kind === 'command' ? entry.command.aliases.map((a) => `/${a}`).join(' ') : '';
            return (
              <li
                key={label}
                id={`slash-opt-${i}`}
                role="option"
                aria-selected={i === active}
                aria-disabled={!item.available}
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => choose(entry)}
                style={{
                  padding: '6px 10px',
                  borderRadius: 'var(--radius-sm)',
                  cursor: item.available ? 'pointer' : 'default',
                  background: i === active ? 'var(--bg-hover)' : 'transparent',
                  color: item.available ? 'var(--text-primary)' : 'var(--text-muted)',
                  overflowWrap: 'anywhere',
                }}
              >
                <strong>{label}</strong>
                {aliases && <span className="mono"> {aliases}</span>}
                <span> — {item.help}</span>
                {entry.kind === 'skill' && entry.skill.on && <span> (on)</span>}
                {!item.available && item.reason && <span> Not available: {item.reason}</span>}
              </li>
            );
          })}
        </ul>
      )}
      <div role="status" aria-live="polite" style={{ fontSize: 13, color: 'var(--text-secondary)' }}>
        {notice && notice.for === text ? <div style={{ marginBottom: 8 }}>{notice.message}</div> : null}
      </div>
    </>
  );

  return { menu, inputProps, onKeyDown, submit };
}
