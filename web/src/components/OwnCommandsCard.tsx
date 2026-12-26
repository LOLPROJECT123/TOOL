import React, { useEffect, useRef, useState } from 'react';
import { lists, readNote, useRead } from './readOrSay';

// The owner's own slash commands (#110): a saved text with a name. Typing
// `/name words` puts the text in the message box; nothing is sent or run.

interface Own {
  id: string;
  name: string;
  description: string;
  body: string;
  version: number;
  name_taken: boolean;
}

interface Draft {
  /** Absent for a new command. */
  id?: string;
  version?: number;
  name: string;
  description: string;
  body: string;
}

const BLANK: Draft = { name: '', description: '', body: '' };
const MAX_FILE_BYTES = 64 * 1024;

/** The gateway's answer, or an Error with its plain message. */
async function api(url: string, init?: RequestInit) {
  const res = await fetch(url, init).catch(() => {
    throw new Error('Could not reach the gateway.');
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(data.error ?? `Request failed (HTTP ${res.status}).`);
  return data;
}

const json = (method: string, body: unknown): RequestInit => ({
  method,
  headers: { 'Content-Type': 'application/json' },
  body: JSON.stringify(body),
});

export const OwnCommandsCard: React.FC = () => {
  const listed = useRead<{ commands: Own[] }>('/api/commands/own', (b) => lists(b, 'commands'));
  // Null while not known: not read yet, or the read failed.
  const list = listed.problem ? null : (listed.data?.commands ?? null);
  const reload = listed.again;
  const [draft, setDraft] = useState<Draft | null>(null);
  const [error, setError] = useState('');
  const [status, setStatus] = useState('');
  const [busy, setBusy] = useState(false);
  const nameRef = useRef<HTMLInputElement>(null);
  const newRef = useRef<HTMLButtonElement>(null);
  /** Set after a save, so focus stays in the card when the form goes away. */
  const refocus = useRef(false);
  const fileRef = useRef<HTMLInputElement>(null);
  const editing = draft !== null;

  const fail = (e: unknown) => setError(e instanceof Error ? e.message : String(e));
  useEffect(() => {
    if (editing) nameRef.current?.focus();
  }, [editing]);
  useEffect(() => {
    if (!editing && !busy && refocus.current) {
      refocus.current = false;
      newRef.current?.focus();
    }
  }, [editing, busy]);

  const run = async (work: () => Promise<void>) => {
    setError('');
    setStatus('');
    setBusy(true);
    try {
      await work();
    } catch (e) {
      fail(e);
    } finally {
      setBusy(false);
    }
  };

  const save = (d: Draft) =>
    run(async () => {
      const url = d.id ? `/api/commands/own/${encodeURIComponent(d.id)}` : '/api/commands/own';
      await api(url, json(d.id ? 'PUT' : 'POST', d));
      refocus.current = true;
      setDraft(null);
      setStatus(`Saved /${d.name.trim()}.`);
      await reload();
    });

  const remove = (c: Own) => {
    if (!window.confirm(`Delete your command /${c.name}?`)) return;
    void run(async () => {
      try {
        await api(`/api/commands/own/${encodeURIComponent(c.id)}?version=${c.version}`, { method: 'DELETE' });
        setStatus(`Deleted /${c.name}.`);
      } finally {
        await reload();
      }
    });
  };

  const exportFile = (c: Own) =>
    run(async () => {
      const d = await api(`/api/commands/own/${encodeURIComponent(c.id)}/export`);
      const url = URL.createObjectURL(new Blob([d.markdown], { type: 'text/markdown' }));
      const link = document.createElement('a');
      link.href = url;
      link.download = d.filename;
      link.click();
      URL.revokeObjectURL(url);
    });

  /** Only shows what the file holds; Save is a separate step. */
  const importFile = (file: File) =>
    run(async () => {
      if (file.size > MAX_FILE_BYTES) throw new Error('That file is too large for a command (16 KB of text at most).');
      let markdown: string;
      try {
        markdown = new TextDecoder('utf-8', { fatal: true }).decode(await file.arrayBuffer());
      } catch {
        throw new Error('That file is not readable as UTF-8 text.');
      }
      const d = await api('/api/commands/own/preview', json('POST', { markdown }));
      setDraft({ name: d.name, description: d.description, body: d.body });
      const unused = d.ignored?.length ? ` These settings in the file are not used: ${d.ignored.join(', ')}.` : '';
      setStatus(`Read the file. Check the text below; nothing is saved until you press Save.${unused}`);
    });

  const field = (change: Partial<Draft>) => setDraft((d) => d && { ...d, ...change });
  const wide: React.CSSProperties = { width: '100%', boxSizing: 'border-box' };

  return (
    <div className="card" style={{ marginBottom: 14 }}>
      <div className="card-header">
        <h3 className="card-title">Your slash commands</h3>
      </div>
      <p style={{ fontSize: 13, color: 'var(--text-secondary)' }}>
        Type <code>/name</code> and some words in the message box. The saved text appears there with your words filled
        in, for you to read and send. <code>$ARGUMENTS</code> stands for all the words and <code>$1</code> to{' '}
        <code>$9</code> for one word each. Words are split at spaces; quotes do not keep words together. Words that no
        placeholder uses are added at the end. The text is stored on this computer.
      </p>
      {list?.length === 0 && !editing && <p>You have no commands yet.</p>}
      {readNote([['your commands', listed]])}
      <ul style={{ listStyle: 'none', padding: 0 }}>
        {list?.map((c) => (
          <li key={c.id} style={{ display: 'flex', flexWrap: 'wrap', gap: 8, alignItems: 'center', marginBottom: 8 }}>
            <span style={{ flex: '1 1 180px', overflowWrap: 'anywhere' }}>
              <strong>/{c.name}</strong> {c.description}
              {c.name_taken && <span className="badge"> Name taken by a built-in command: rename it to use it</span>}
            </span>
            <button
              className="btn sm"
              disabled={busy || editing}
              aria-label={`Edit /${c.name}`}
              onClick={() => {
                setError('');
                setStatus('');
                setDraft({ id: c.id, version: c.version, name: c.name, description: c.description, body: c.body });
              }}
            >
              Edit
            </button>
            <button className="btn sm" disabled={busy} aria-label={`Export /${c.name}`} onClick={() => void exportFile(c)}>
              Export
            </button>
            <button className="btn sm" disabled={busy || editing} aria-label={`Delete /${c.name}`} onClick={() => remove(c)}>
              Delete
            </button>
          </li>
        ))}
      </ul>
      {draft ? (
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void save(draft);
          }}
        >
          <label style={{ display: 'block', marginBottom: 8 }}>
            Name (lower-case letters, digits, hyphens)
            <input ref={nameRef} style={wide} value={draft.name} onChange={(e) => field({ name: e.target.value })} />
          </label>
          <label style={{ display: 'block', marginBottom: 8 }}>
            Description
            <input style={wide} value={draft.description} onChange={(e) => field({ description: e.target.value })} />
          </label>
          <label style={{ display: 'block', marginBottom: 8 }}>
            Text
            <textarea
              style={{ ...wide, minHeight: 160 }}
              value={draft.body}
              onChange={(e) => field({ body: e.target.value })}
            />
          </label>
          <div className="control-group">
            <button type="submit" className="btn primary sm" disabled={busy}>
              Save
            </button>
            <button
              type="button"
              className="btn sm"
              onClick={() => {
                setDraft(null);
                setError('');
                setStatus('');
                void reload();
              }}
            >
              Cancel
            </button>
          </div>
        </form>
      ) : (
        <div className="control-group">
          <button
            ref={newRef}
            className="btn sm"
            disabled={busy}
            onClick={() => {
              setError('');
              setStatus('');
              setDraft(BLANK);
            }}
          >
            New command
          </button>
          <button className="btn sm" disabled={busy} onClick={() => fileRef.current?.click()}>
            Import a Markdown file
          </button>
          <input
            ref={fileRef}
            type="file"
            accept=".md,.markdown,text/markdown"
            hidden
            onChange={(e) => {
              const file = e.target.files?.[0];
              if (file) void importFile(file);
              e.target.value = '';
            }}
          />
        </div>
      )}
      <div role="status" aria-live="polite" style={{ fontSize: 13 }}>
        {status}
      </div>
      {error && (
        <div role="alert" style={{ fontSize: 13, color: 'var(--danger-text)' }}>
          {error}
        </div>
      )}
    </div>
  );
};
