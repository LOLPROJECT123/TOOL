// The picture folders the owner added to Discover (#138): folders inside the
// workspace, listed by name and size. Nothing is fetched, sent or deleted.

import { useCallback, useEffect, useRef, useState, type FormEvent } from 'react';
import { answerLost, GatewayProblem, getJson, postJson } from '../shell/reach';
import { formatImageBytes } from './logic';

interface Source {
  id: string;
  name: string;
  folder: string;
  licence: string;
  pictures: { name: string; size: number }[];
  more: boolean;
  problem: string | null;
  unread_folders: number;
}

const UNREAD = 'Could not read your picture folders.';

const isSource = (v: unknown): v is Source => {
  const s = v as Source;
  return !!s && typeof s.id === 'string' && typeof s.name === 'string' && typeof s.folder === 'string' && Array.isArray(s.pictures);
};

/** A refusal in the gateway's words; anything else may or may not have happened. */
const failure = (e: unknown, unconfirmed: string) =>
  e instanceof GatewayProblem && !answerLost(e.status) ? e.message : unconfirmed;

/** What a source's list says when it holds no picture. */
const noPictures = (source: Source) =>
  source.more || source.unread_folders > 0 ? 'No pictures in what was read.' : 'No pictures found here.';

export default function Sources() {
  const [sources, setSources] = useState<Source[] | null>(null);
  const [workspace, setWorkspace] = useState('');
  const [readError, setReadError] = useState('');
  const [problem, setProblem] = useState('');
  const [busy, setBusy] = useState(false);
  const [name, setName] = useState('');
  const [folder, setFolder] = useState('');
  const [licence, setLicence] = useState('');
  const newest = useRef(0);
  const sending = useRef(false);

  const load = useCallback(async () => {
    const mine = ++newest.current;
    setReadError('');
    try {
      const data = await getJson<{ sources?: unknown; workspace?: unknown }>('/api/images/sources', UNREAD);
      if (mine !== newest.current) return;
      if (!Array.isArray(data.sources) || !data.sources.every(isSource)) {
        setReadError(UNREAD);
        return;
      }
      setSources(data.sources);
      setWorkspace(typeof data.workspace === 'string' ? data.workspace : '');
    } catch (e) {
      if (mine === newest.current) setReadError(e instanceof GatewayProblem ? e.message : UNREAD);
    }
  }, []);

  useEffect(() => {
    void Promise.resolve().then(load);
    return () => {
      newest.current++;
    };
  }, [load]);

  /** One change at a time; the list is read again whatever came of it. */
  const change = async (url: string, init: RequestInit, unconfirmed: string, done?: () => void) => {
    if (sending.current) return;
    sending.current = true;
    setBusy(true);
    setProblem('');
    try {
      await getJson(url, unconfirmed, init);
      done?.();
    } catch (e) {
      setProblem(failure(e, unconfirmed));
    }
    sending.current = false;
    setBusy(false);
    await load();
  };

  const add = (event: FormEvent) => {
    event.preventDefault();
    if (!name.trim() || !folder.trim()) return;
    void change(
      '/api/images/sources',
      postJson({ name, folder, licence }),
      'Could not confirm that the folder was added. Check the list before you try again.',
      () => {
        setName('');
        setFolder('');
        setLicence('');
      },
    );
  };

  const remove = (source: Source) =>
    void change(
      `/api/images/sources/${encodeURIComponent(source.id)}`,
      { method: 'DELETE' },
      `Could not confirm that “${source.name}” was removed. Check the list before you try again.`,
    );

  const field = (label: string, value: string, set: (v: string) => void, placeholder: string) => (
    <label style={{ display: 'flex', flexDirection: 'column', gap: '0.25rem' }}>
      <span className="m-meta">{label}</span>
      <input type="text" className="text-input" aria-label={label} placeholder={placeholder} value={value} onChange={(e) => set(e.target.value)} />
    </label>
  );

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: '0.75rem', overflowWrap: 'anywhere' }}>
      <strong>Your picture folders</strong>
      <p className="m-note" style={{ minHeight: 0, margin: 0 }}>
        Folders inside the workspace{workspace ? ` (${workspace})` : ''} on the computer that runs TOOL. Pictures are listed by name
        and size. Nothing is downloaded or sent.
      </p>
      {readError && (
        <div className="m-strip" role="alert">
          <span className="m-problem">{readError}</span>
          <button type="button" className="m-pill" onClick={() => void load()}>
            Retry
          </button>
        </div>
      )}
      <p className={problem ? 'm-problem' : 'm-hidden'} role="alert">{problem}</p>
      {sources === null && !readError && <p className="m-note">Reading your picture folders…</p>}
      {sources?.length === 0 && <p className="m-note">No folders added yet.</p>}
      {sources?.map((source) => (
        <section key={source.id} aria-label={source.name} style={{ border: '1px solid var(--border)', borderRadius: '0.75rem', padding: '0.625rem 0.75rem' }}>
          <strong>{source.name}</strong>
          <div className="m-meta">Folder: {source.folder === '.' ? 'the whole workspace' : source.folder}</div>
          <div className="m-meta">
            {source.licence ? `Licence note, as you typed it, not checked: ${source.licence}` : 'No licence note.'}
          </div>
          {source.problem ? (
            <p className="m-problem">{source.problem}</p>
          ) : (
            <>
              {source.unread_folders > 0 && (
                <p className="m-problem">
                  {source.unread_folders} folder{source.unread_folders === 1 ? '' : 's'} could not be read in full, so pictures may be
                  missing.
                </p>
              )}
              {source.more && <p className="m-problem">More weren’t read. This list is not the whole folder.</p>}
              {source.pictures.length === 0 ? (
                <p className="m-note">{noPictures(source)}</p>
              ) : (
                <details>
                  <summary>
                    {source.pictures.length} picture{source.pictures.length === 1 ? '' : 's'} from {source.name}
                  </summary>
                  <ul>
                    {source.pictures.map((picture) => (
                      <li key={picture.name}>
                        {picture.name} · {formatImageBytes(picture.size)}
                      </li>
                    ))}
                  </ul>
                </details>
              )}
            </>
          )}
          <button type="button" className="m-pill" disabled={busy} aria-label={`Remove ${source.name} from the list`} onClick={() => remove(source)}>
            Remove from list
          </button>
        </section>
      ))}
      <form onSubmit={add} style={{ display: 'flex', flexDirection: 'column', gap: '0.5rem' }}>
        {field('Name', name, setName, 'Holiday photos')}
        {field('Folder inside the workspace', folder, setFolder, 'pictures/holiday')}
        {field('Licence note (your words)', licence, setLicence, 'My own photos')}
        <button type="submit" className="m-pill m-strong" disabled={busy || !name.trim() || !folder.trim()} style={{ justifyContent: 'center' }}>
          Add folder
        </button>
        <p className="m-note" style={{ minHeight: 0, margin: 0 }}>
          Removing a folder from the list deletes no file.
        </p>
      </form>
    </div>
  );
}
