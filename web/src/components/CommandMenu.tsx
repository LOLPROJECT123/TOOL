import React, { useEffect, useId, useRef, useState } from 'react';
import type { SendMode } from './ChatQueue';
import { store } from './autocompact/api.ts';
import { autoCompactCommand, type NextModel } from './autocompact/command.ts';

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
  /** One of the owner's own commands. */
  yours?: boolean;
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
  | 'eval'
  | 'tasks'
  | 'context'
  | 'voice';

/** What came of copying the chat: why it wasn't, or what to tell the owner. */
export type BranchResult = { problem: string } | { note: string };

export type SlashActions = Record<Exclude<ActionName, 'tasks'>, () => void> & {
  /** Left out where there is no tasks page; the command then says where it is. */
  tasks?: () => void;
  btw: (question: string) => void;
  /** Left out where the app can't open the copy; the command then isn't listed. */
  branch?: (name: string) => Promise<BranchResult>;
};

interface Options {
  text: string;
  setText: (text: string) => void;
  sessionId: string | null;
  /** A reply is being written. */
  running: boolean;
  /** The composer's normal send: no argument sends the draft. */
  send: (text?: string) => void;
  /** Queue the parser's text while a reply is being written. A message: not queued, and why. */
  queue?: (text: string, mode: SendMode) => Promise<string | null>;
  actions: SlashActions;
  /** Where the next message goes, for what `/autocompact` says. */
  model: NextModel;
}

/** One of the owner's own commands, listed after the built-in ones. */
const ownCommand = (o: { name: string; help: string }): Command => ({
  name: o.name,
  help: o.help || 'Your saved text',
  aliases: [],
  group: 'Yours',
  takes_args: true,
  available: true,
  reason: null,
  yours: true,
});

/** Short enough to repeat in a one-line notice; longer is only counted. */
const addedNote = (added: string) => {
  if (!added) return '';
  if (added.length <= 80) return ` Added at the end: ${added}`;
  const words = added.split(/\s+/).filter(Boolean).length;
  return ` Added ${words.toLocaleString()} ${words === 1 ? 'word' : 'words'} at the end.`;
};

/** The command word being typed, or null when the text isn't one. */
const typedWord = (text: string) => /^\/([^\s/\\]*)$/.exec(text)?.[1]?.toLowerCase() ?? null;

const labelOf = (e: Entry) => (e.kind === 'command' ? `/${e.command.name}` : `$${e.skill.name}`);

/**
 * What the menu lists for a typed word, and the entry Enter and Tab may take
 * without the user having picked one (-1: none). Only an entry whose name or
 * alias starts with the word qualifies, a skill only when typed as `$name`.
 * Matches in help text are listed after those and are never preselected.
 */
function matchEntries(word: string, commands: Command[], skills: Skill[]): { entries: Entry[]; preselect: number } {
  const names = (c: Command) => [c.name, ...c.aliases];
  const asSkill = word.startsWith('$');
  const starts: Entry[] = [
    ...commands
      .filter((c) => names(c).some((n) => n.startsWith(word)))
      .sort((a, b) => Number(!names(a).includes(word)) - Number(!names(b).includes(word)))
      .map((command): Entry => ({ kind: 'command', command })),
    ...skills
      .filter((s) => asSkill && word.length > 1 && `$${s.name}`.toLowerCase().startsWith(word))
      .sort((a, b) => Number(`$${a.name}`.toLowerCase() !== word) - Number(`$${b.name}`.toLowerCase() !== word))
      .map((skill): Entry => ({ kind: 'skill', skill })),
  ];
  const listed = new Set(starts.map(labelOf));
  const others: Entry[] = [
    ...commands
      .filter((c) => word.length > 2 && c.help.toLowerCase().includes(word))
      .map((command): Entry => ({ kind: 'command', command })),
    ...skills
      .filter((s) => `$${s.name}`.toLowerCase().includes(word))
      .map((skill): Entry => ({ kind: 'skill', skill })),
  ].filter((e) => !listed.has(labelOf(e)));
  return { entries: [...starts, ...others], preselect: starts.length > 0 ? 0 : -1 };
}

export function useSlashCommands({ text, setText, sessionId, running, send, queue, actions, model }: Options) {
  const [commands, setCommands] = useState<Command[]>([]);
  const [skills, setSkills] = useState<Skill[]>([]);
  const [picked, setPicked] = useState<{ word: string; label: string } | null>(null);
  const [dismissed, setDismissed] = useState<string | null>(null);
  // `undo` is the typed command a filled-in text replaced.
  const [notice, setNotice] = useState<{ for: string; message: string; undo?: string } | null>(null);
  // What became of a change, one answer a chat, shown there whatever is typed.
  const [said, setSaid] = useState<Record<string, { message: string; compaction: boolean }>>({});
  const say = (chat: string, message: string, compaction = false) =>
    setSaid((all) => ({ ...all, [chat]: { message, compaction } }));
  /** Takes a chat's answer away; with `compaction`, only one about compaction. */
  const unsay = (chat: string | null, compaction = false) =>
    setSaid((all) => {
      if (!chat || !all[chat] || (compaction && !all[chat].compaction)) return all;
      const rest = { ...all };
      delete rest[chat];
      return rest;
    });
  const busy = useRef(false);
  const busyBranch = useRef(false);
  const busyAutoCompact = useRef(false);
  const skillBusyRef = useRef(false);
  const composerRef = useRef<HTMLTextAreaElement | null>(null);
  const sessionRef = useRef(sessionId);
  const textRef = useRef(text);
  const baseId = useId();
  const menuId = 'slash-menu';
  const optionId = (i: number) => `${baseId}-slash-opt-${i}`;
  useEffect(() => {
    sessionRef.current = sessionId;
    // Leaving a chat takes its answer away; one that arrives later waits there.
    return () => unsay(sessionId);
  }, [sessionId]);
  // A change saved in the panel makes an older answer about it out of date.
  useEffect(() => store.onSave((sid) => unsay(sid, true)), []);
  useEffect(() => {
    textRef.current = text;
    // Once the filled-in text is edited or sent, there is nothing to undo.
    setNotice((n) => (n?.undo !== undefined && n.for !== text ? null : n));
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
        setCommands([...(data.commands ?? []), ...(data.own ?? []).map(ownCommand)]);
        if (data.own_error) setNotice({ for: textRef.current, message: data.own_error });
        setSkills(data.skills ?? []);
      })
      .catch(() => {
        if (!stale) setNotice({ for: textRef.current, message: 'Could not load the command list from the gateway.' });
      });
    return () => {
      stale = true;
    };
  }, [listing, sessionId, running]);

  useEffect(() => setPicked(null), [word]);

  const { entries, preselect } =
    listing && word !== null
      ? matchEntries(word, actions.branch ? commands : commands.filter((c) => c.name !== 'branch' || c.yours), skills)
      : { entries: [] as Entry[], preselect: -1 };
  const open = entries.length > 0;
  // What the user reached with the arrow keys, else what the typed word starts.
  const chosen = picked?.word === word ? entries.findIndex((e) => labelOf(e) === picked.label) : -1;
  const active = chosen >= 0 ? chosen : preselect;

  const run = (name: string, args: string) => {
    if (name === 'help') {
      setDismissed(null);
      setText('/');
      return;
    }
    if (name === 'branch') {
      void branch(args);
      return;
    }
    if (name === 'autocompact') {
      void autoCompact(args);
      return;
    }
    if (name === 'tasks' && !actions.tasks) {
      setNotice({ for: textRef.current, message: '/tasks works in the phone layout, on its Agent tab. This layout has no tasks page.' });
      return;
    }
    setText('');
    if (name === 'btw') actions.btw(args);
    else actions[name as ActionName]?.();
  };

  const branch = async (name: string) => {
    const typed = textRef.current;
    if (!actions.branch) {
      setNotice({ for: typed, message: '/branch works in the full layout. Switch to it to copy this chat.' });
      return;
    }
    if (busyBranch.current) return;
    busyBranch.current = true;
    textRef.current = '';
    setText('');
    const done = await actions.branch(name);
    busyBranch.current = false;
    if ('note' in done) {
      setNotice({ for: textRef.current, message: done.note });
      return;
    }
    // The command goes back into the box, unless something else was typed.
    if (textRef.current === '') {
      textRef.current = typed;
      setText(typed);
    }
    setNotice({ for: textRef.current, message: done.problem });
  };

  const autoCompact = async (args: string) => {
    if (!sessionId) return;
    if (busyAutoCompact.current) {
      say(sessionId, 'The last /autocompact is still being carried out. Try again in a moment.', true);
      return;
    }
    busyAutoCompact.current = true;
    const asked = sessionId;
    const typed = textRef.current;
    textRef.current = '';
    setText('');
    const answer = await autoCompactCommand(asked, args, model);
    busyAutoCompact.current = false;
    // The command goes back into its box, unless something else was typed.
    if (answer.failed && sessionRef.current === asked && textRef.current === '') {
      textRef.current = typed;
      setText(typed);
    }
    say(asked, answer.said, true);
  };

  const turnOnSkill = async (skill: Skill) => {
    if (!sessionId || skillBusyRef.current) return;
    skillBusyRef.current = true;
    const askedSessionId = sessionId;
    const askedText = textRef.current;
    try {
      const res = await fetch(`/api/skill-packs/session/${encodeURIComponent(askedSessionId)}`, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ name: skill.name, on: true }),
      });
      const data = await res.json().catch(() => ({}));
      if (sessionRef.current !== askedSessionId) return;
      if (!res.ok) {
        setNotice({ for: textRef.current, message: data.error ?? `Could not turn the skill on (${res.status}).` });
        return;
      }
      if (textRef.current === askedText) setText('');
      say(askedSessionId, `Skill ${skill.name} is on for this chat.`);
    } catch {
      if (sessionRef.current === askedSessionId) {
        setNotice({ for: textRef.current, message: 'Could not reach the gateway. The skill was not turned on.' });
      }
    } finally {
      skillBusyRef.current = false;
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

  const undoFill = (typed: string) => {
    setNotice(null);
    setText(typed);
    if (composerRef.current?.isConnected) {
      composerRef.current.focus();
    } else {
      document.querySelector<HTMLTextAreaElement>('textarea[aria-autocomplete="list"]')?.focus();
    }
  };

  const submit = async (mode: SendMode = 'queue') => {
    // A chat's answer goes with the next thing sent there.
    if (text.trim()) unsay(sessionId);
    if (!text.trim().startsWith('/')) {
      send();
      return;
    }
    if (busy.current) return;
    busy.current = true;
    const asked = text;
    const askedSessionId = sessionId;
    const fail = (message: string) => {
      if (sessionRef.current === askedSessionId) setNotice({ for: asked, message });
    };
    try {
      const res = await fetch('/api/commands/parse', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ text: asked, session_id: askedSessionId }),
      });
      const data = await res.json().catch(() => ({}));
      if (sessionRef.current !== askedSessionId || textRef.current !== asked) return;
      if (!res.ok) {
        const msg =
          typeof data?.error === 'string' && data.error.trim()
            ? data.error.trim()
            : `Could not check the command (HTTP ${res.status}).`;
        fail(msg);
        return;
      }
      if (data.kind === 'text') {
        if (running) {
          const problem = queue
            ? await queue(data.text, mode)
            : 'A reply is being written and this could not be queued. Your words are still in the box.';
          if (problem) fail(problem);
          return;
        }
        setText('');
        send(data.text);
      } else if (data.kind === 'own') {
        if (!data.available) {
          fail(data.reason ?? 'Not available right now.');
          return;
        }
        // Only into the box: the owner reads it and sends it.
        const missing = data.missing?.length ? ` No words for ${data.missing.join(', ')}, so left empty.` : '';
        const added = addedNote(data.added ?? '');
        setNotice({
          for: data.text,
          message: `Filled in your command /${data.name}. Nothing is sent yet.${missing}${added}`,
          undo: asked,
        });
        textRef.current = data.text;
        setText(data.text);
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
    composerRef.current = e.currentTarget;
    if (e.nativeEvent.isComposing || e.keyCode === 229) return true;
    // A held Enter does nothing more, so a text just filled in is not sent unread.
    if (e.key === 'Enter' && !e.shiftKey && e.repeat) {
      e.preventDefault();
      return true;
    }
    if (notice?.undo !== undefined && notice.for === text && (e.ctrlKey || e.metaKey) && !e.shiftKey && e.key.toLowerCase() === 'z') {
      e.preventDefault();
      undoFill(notice.undo);
      return true;
    }
    if (!open) return false;
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      const step = e.key === 'ArrowDown' ? 1 : -1;
      const next = active < 0 ? (step > 0 ? 0 : entries.length - 1) : (active + step + entries.length) % entries.length;
      setPicked({ word: word ?? '', label: labelOf(entries[next]) });
      return true;
    }
    if (e.key === 'Escape') {
      e.preventDefault();
      setDismissed(text);
      return true;
    }
    // Nothing highlighted: the key does what it does without the menu.
    if (active < 0) return false;
    const entry = entries[active];
    if (e.key === 'Tab' && !e.shiftKey && entry.kind === 'command') {
      e.preventDefault();
      if (entry.command.available) {
        setText(`/${entry.command.name} `);
      } else {
        setNotice({ for: text, message: entry.command.reason ?? 'Not available right now.' });
      }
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
    if (active >= 0) document.getElementById(`${baseId}-slash-opt-${active}`)?.scrollIntoView({ block: 'nearest' });
  }, [active, baseId]);

  const inputProps = {
    role: 'combobox' as const,
    'aria-expanded': open,
    'aria-autocomplete': 'list' as const,
    'aria-controls': open ? menuId : undefined,
    'aria-activedescendant': active >= 0 ? optionId(active) : undefined,
  };

  const menu = (
    <>
      {open && (
        <ul
          id={menuId}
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
            const label = labelOf(entry);
            const aliases = entry.kind === 'command' ? entry.command.aliases.map((a) => `/${a}`).join(' ') : '';
            return (
              <li
                key={label}
                id={optionId(i)}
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
                {entry.kind === 'command' && entry.command.yours && <span> (yours)</span>}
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
        {notice && notice.for === text ? (
          <div style={{ marginBottom: 8, overflowWrap: 'anywhere' }}>
            {notice.message}
            {notice.undo !== undefined && (
              <button type="button" className="btn sm" style={{ marginLeft: 8 }} onClick={() => undoFill(notice.undo!)}>
                Undo
              </button>
            )}
          </div>
        ) : null}
        {sessionId && said[sessionId] && (
          <div style={{ marginBottom: 8, overflowWrap: 'anywhere' }}>
            {said[sessionId].message}
            <button type="button" className="btn sm" style={{ marginLeft: 8 }} aria-label="Close this answer" onClick={() => unsay(sessionId)}>
              Close
            </button>
          </div>
        )}
      </div>
    </>
  );

  /** For words sent without `submit`: straight into the queue. */
  const sent = () => {
    if (textRef.current.trim()) unsay(sessionRef.current);
  };

  return { menu, inputProps, onKeyDown, submit, sent };
}
