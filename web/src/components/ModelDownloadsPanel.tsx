import { useCallback, useEffect, useRef, useState, type FormEvent } from 'react';
import {
  ASKING_TEXT,
  CLOSED_TEXT,
  CLOSING_TEXT,
  FIT_NOTE,
  fitText,
  RESUME_CHECK_TEXT,
  LOCAL_ONLY_TEXT,
  SAME_FILE_TEXT,
  SEARCH_NOTE,
  START_HINT,
  TERMS_TEXT,
  UNSURE_TEXT,
  active,
  arrivedText,
  ask,
  canStart,
  createPoller,
  deletable,
  deletedBytes,
  deleteQuestion,
  hubLink,
  latest,
  licenseText,
  news,
  nothingKept,
  quantization,
  readLocalOnly,
  rowsOf,
  saysGone,
  shownRow,
  sizeText,
  speed,
  startBody,
  stated,
  tickKey,
  type Answer,
  type Found,
  type ListedFile,
  type Reading,
  type Repository,
  type Row,
} from './modelDownloads';
import { onShownAgain } from './shownAgain';

// Search Hugging Face and download one .gguf file (#118). Owner-only screen.
// Everything from outside is shown as text.

const READ_EVERY_MS = 1500;
/** A confirming press sooner than this belongs to the press that asked. */
const CONFIRM_AFTER_MS = 600;

const danger = { color: 'var(--danger-text, #a50e0e)' };
const small = { fontSize: 12, opacity: 0.8 };
const wrap = { overflowWrap: 'anywhere' as const, minWidth: 0 };
const box = { ...wrap, borderTop: '1px solid var(--border)', padding: '8px 0' };
const buttons = { marginTop: 6 };
const tall = { height: 'auto', whiteSpace: 'normal' as const };
/** Looks off while it does nothing, and keeps the keyboard. */
const held = (off: boolean) => (off ? { ...tall, opacity: 0.5 } : tall);

type Notice = { tone: 'error' | 'plain'; text: string } | null;

function Message({ notice }: { notice: Notice }) {
  if (!notice) return null;
  return (
    <div role="alert" style={{ ...wrap, ...(notice.tone === 'error' ? danger : {}), margin: '6px 0' }}>
      {notice.text}
    </div>
  );
}

function HubLink({ repo, revision, children }: { repo: string; revision?: string; children: string }) {
  const href = hubLink(repo, revision);
  if (!href) return null;
  return (
    <a href={href} target="_blank" rel="noreferrer noopener">
      {children}
    </a>
  );
}

const failure = (answer: Answer, unconfirmed: string): Notice =>
  answer.kind === 'refused'
    ? { tone: 'error', text: answer.message }
    : answer.kind === 'lost'
      ? { tone: 'plain', text: unconfirmed }
      : null;

export function ModelDownloadsPanel() {
  const [text, setText] = useState('');
  const [localOnly, setLocalOnly] = useState<boolean | null>(null);
  const [offText, setOffText] = useState(UNSURE_TEXT);
  /** The gateway's own sentence, which names what holds. */
  const [heldText, setHeldText] = useState('');
  const [results, setResults] = useState<Found[] | null>(null);
  const [repository, setRepository] = useState<Repository | null>(null);
  const [ticked, setTicked] = useState('');
  const [looking, setLooking] = useState('');
  const [searchNotice, setSearchNotice] = useState<Notice>(null);
  const [rows, setRows] = useState<Row[]>([]);
  const [speeds, setSpeeds] = useState<Record<string, number>>({});
  const [listUnknown, setListUnknown] = useState(false);
  const [rowNotice, setRowNotice] = useState<Notice>(null);
  const [busy, setBusy] = useState(false);
  const [confirming, setConfirming] = useState('');
  const [starting, setStarting] = useState(false);
  const [checking, setChecking] = useState('');
  const [refusal, setRefusal] = useState('');
  /** The repository "Back to the results" came from. */
  const [back, setBack] = useState('');
  const [said, setSaid] = useState('');

  const searches = useRef(latest());
  const listings = useRef(latest());
  const poller = useRef<ReturnType<typeof createPoller> | null>(null);
  const readings = useRef(new Map<string, Reading>());
  const known = useRef<Row[]>([]);
  const lines = useRef<Map<string, string> | null>(null);
  /** The words and the repository still being asked about. */
  const searching = useRef('');
  const listing = useRef('');
  const working = useRef(false);
  const askedAt = useRef(0);
  /** The names of the listed downloads and their heading, to put the keyboard on. */
  const rowNames = useRef(new Map<string, HTMLElement | null>());
  const listHeading = useRef<HTMLHeadingElement>(null);
  /** The download whose check was asked to stop. */
  const stoppedCheck = useRef('');
  // Called when what should get the keyboard appears.
  const focusHere = useCallback((node: HTMLElement | null) => node?.focus(), []);

  // Only the newest read is shown.
  const lockAsked = useRef(0);
  const checkLocalOnly = async () => {
    const mine = ++lockAsked.current;
    let words = LOCAL_ONLY_TEXT;
    const on = await readLocalOnly(fetch, (said) => (words = said));
    if (mine === lockAsked.current) {
      setOffText(words);
      setLocalOnly(on);
    }
    // What could not be read counts as on.
    return on !== false;
  };

  useEffect(() => {
    const read = async () => {
      const answer = await ask(fetch, '/api/model-downloads', 'GET', undefined, 10000);
      const list = answer.kind === 'ok' ? rowsOf(answer.data) : null;
      if (!list) {
        setListUnknown(true);
        return known.current.some(active);
      }
      const at = Date.now();
      // A question about a row does not outlast what the row was when it was asked.
      const moved = list.filter((row) => {
        const was = known.current.find((r) => r.id === row.id);
        return was && (was.state !== row.state || was.reason !== row.reason);
      });
      if (moved.length) setConfirming((now) => (moved.some((row) => now.endsWith(` ${row.id}`)) ? '' : now));
      const found: Record<string, number> = {};
      for (const row of list) {
        const now = { id: row.id, bytes: row.bytes_done, at };
        const rate = row.state === 'downloading' ? speed(readings.current.get(row.id), now) : null;
        if (rate !== null) found[row.id] = rate;
        readings.current.set(row.id, now);
      }
      known.current = list;
      const why = answer.kind === 'ok' ? (answer.data as { held?: unknown }).held : null;
      setHeldText(typeof why === 'string' ? why : '');
      const told = news(lines.current, list);
      lines.current = told.lines;
      if (told.said) setSaid(told.said);
      setRows(list);
      setSpeeds(found);
      setListUnknown(false);
      return list.some(active);
    };
    const mine = createPoller(read, READ_EVERY_MS);
    poller.current = mine;
    void mine.now();
    void checkLocalOnly();
    // It may have been switched elsewhere while the window was away: until it
    // is read again, it is not known and counts as on.
    const stopLooking = onShownAgain(() => {
      setLocalOnly(null);
      setOffText(UNSURE_TEXT);
      void checkLocalOnly();
    });
    return () => {
      mine.stop();
      stopLooking();
    };
  }, []);

  const search = async (event: FormEvent) => {
    event.preventDefault();
    const words = text.trim();
    if (!words || searching.current === words) return;
    searching.current = words;
    listing.current = '';
    const mine = searches.current.next();
    listings.current.drop();
    setLooking('Searching…');
    setRefusal('');
    setBack('');
    const onNow = await checkLocalOnly();
    if (!searches.current.current(mine)) return;
    if (onNow) {
      searching.current = '';
      setLooking('');
      return;
    }
    const answer = await ask(fetch, '/api/model-downloads/search', 'POST', { text: words });
    if (!searches.current.current(mine)) return;
    searching.current = '';
    setLooking('');
    setRepository(null);
    const found = answer.kind === 'ok' ? (answer.data as { results?: Found[] }).results : undefined;
    setResults(Array.isArray(found) ? found : null);
    setSearchNotice(
      Array.isArray(found) ? null : failure(answer.kind === 'ok' ? { kind: 'lost' } : answer, 'Could not confirm the result of the search.'),
    );
  };

  const show = async (repo: string) => {
    if (listing.current === repo) return;
    listing.current = repo;
    searching.current = '';
    searches.current.next();
    const mine = listings.current.next();
    setLooking('Reading the files…');
    setRefusal('');
    setBack('');
    setTicked('');
    const onNow = await checkLocalOnly();
    if (!listings.current.current(mine)) return;
    if (onNow) {
      listing.current = '';
      setLooking('');
      return;
    }
    const answer = await ask(fetch, '/api/model-downloads/files', 'POST', { repo });
    if (!listings.current.current(mine)) return;
    listing.current = '';
    setLooking('');
    const listed = answer.kind === 'ok' ? (answer.data as Repository) : null;
    const readable = listed && Array.isArray(listed.files);
    setRepository(readable ? listed : null);
    setSearchNotice(
      readable ? null : failure(answer.kind === 'ok' ? { kind: 'lost' } : answer, 'Could not confirm the list of files.'),
    );
  };

  /** One change at a time; the list is read again after each. */
  const change = async (work: () => Promise<void>) => {
    if (working.current) return;
    working.current = true;
    setBusy(true);
    setConfirming('');
    try {
      await work();
    } finally {
      working.current = false;
      setBusy(false);
      setStarting(false);
      setChecking('');
      await poller.current?.now();
    }
  };

  const start = (repo: Repository, file: ListedFile) =>
    change(async () => {
      setStarting(true);
      setRefusal('');
      if (await checkLocalOnly()) return;
      // Each download gets its own tick.
      setTicked('');
      const answer = await ask(fetch, '/api/model-downloads', 'POST', startBody(repo, file));
      setSearchNotice(null);
      if (answer.kind === 'refused') {
        // The licence and the tick belong to this repository and revision.
        const same = (now: Repository) => now.repo === repo.repo && now.revision === repo.revision;
        const license = (answer.data as { license?: unknown } | null)?.license;
        if (typeof license === 'string') setRepository((now) => (now && same(now) ? { ...now, license } : now));
        setTicked((now) => (now === tickKey(repo) ? '' : now));
        // Shown wherever the page is now, so it names both.
        setRefusal(`${file.file} from ${repo.repo}: ${answer.message}`);
        return;
      }
      setSearchNotice(
        answer.kind === 'ok'
          ? { tone: 'plain', text: `The download of ${file.file} started. It is listed below.` }
          : failure(answer, `Could not confirm that the download of ${file.file} started. The list below shows what the gateway has.`),
      );
    });

  const pause = (row: Row) =>
    change(async () => {
      const answer = await ask(fetch, `/api/model-downloads/${encodeURIComponent(row.id)}/cancel`, 'POST');
      setRowNotice(failure(answer, `Could not confirm that ${row.file} was paused.`));
    });

  const resume = (row: Row) =>
    change(async () => {
      // A finished file is only checked again: nothing is sent for it.
      if (row.state !== 'done' && (await checkLocalOnly())) return;
      // The gateway may read the whole file before it answers: no time limit.
      stoppedCheck.current = '';
      setChecking(row.id);
      const answer = await ask(fetch, `/api/model-downloads/${encodeURIComponent(row.id)}/resume`, 'POST', undefined, null);
      // The gateway answers a stopped check with "Cancelled.": the owner asked for that.
      const asked = stoppedCheck.current === row.id && answer.kind === 'refused' && answer.message === 'Cancelled.';
      setRowNotice(
        asked
          ? { tone: 'plain', text: `Stopped checking ${row.file}.` }
          : failure(answer, `Could not confirm that ${row.file} goes on.`),
      );
    });

  /** Sent beside the resume that is still waiting, so not through `change`. */
  const stopChecking = async (row: Row) => {
    stoppedCheck.current = row.id;
    rowNames.current.get(row.id)?.focus();
    const answer = await ask(fetch, `/api/model-downloads/${encodeURIComponent(row.id)}/cancel`, 'POST');
    if (answer.kind !== 'ok') setRowNotice(failure(answer, `Could not confirm that checking ${row.file} was stopped.`));
  };

  /** Stop it if it runs, then forget it and its partial file. */
  const cancel = (row: Row) =>
    change(async () => {
      const at = `/api/model-downloads/${encodeURIComponent(row.id)}`;
      const unconfirmed = `Could not confirm that ${row.file} was cancelled.`;
      if (shownRow(row).pause) {
        const stopped = await ask(fetch, `${at}/cancel`, 'POST');
        if (stopped.kind !== 'ok') {
          setRowNotice(failure(stopped, unconfirmed));
          return;
        }
        if (stopped.status === 202) {
          setRowNotice({ tone: 'plain', text: `Still stopping ${row.file}. Cancel it again once it shows as paused.` });
          return;
        }
      }
      const removed = await ask(fetch, at, 'DELETE');
      // Its row goes, so the keyboard goes to the list's heading.
      if (removed.kind === 'ok') listHeading.current?.focus();
      setRowNotice(failure(removed, unconfirmed));
    });

  /** Pause or resume: one press, not the second half of a double click. */
  const once = (row: Row, detail: number, run: (row: Row) => void) => {
    if (detail > 1 || working.current) return;
    // The button may go; the name stays.
    rowNames.current.get(row.id)?.focus();
    run(row);
  };
  /** A held key presses once. */
  const noRepeat = (e: { repeat: boolean; preventDefault: () => void }) => {
    if (e.repeat) e.preventDefault();
  };

  /** "Deleted" is said only when the gateway says so. */
  const deleteFile = (row: Row) =>
    change(async () => {
      const answer = await ask(fetch, `/api/model-downloads/${encodeURIComponent(row.id)}/file`, 'DELETE');
      const freed = answer.kind === 'ok' ? deletedBytes(answer.data, row.id) : null;
      if (freed === null) {
        const unconfirmed = `Could not confirm that ${row.file} was deleted.`;
        setRowNotice(failure(answer.kind === 'ok' ? { kind: 'lost' } : answer, unconfirmed));
        return;
      }
      // Its row goes, so the keyboard goes to the list's heading.
      listHeading.current?.focus();
      // A file that was already gone is never called deleted.
      const gone = answer.kind === 'ok' && saysGone(answer.data);
      setRowNotice({
        tone: 'plain',
        text: gone ? 'The file was already gone. TOOL took it off this list.' : `Deleted ${row.file}. About ${sizeText(freed)} freed.`,
      });
    });

  /** What a confirmation is for: a question about one action never does another. */
  const askKey = (action: 'cancel' | 'delete', row: Row) => `${action} ${row.id}`;
  /** The first press asks, a later single one does it. */
  const pressTwice = (key: string, row: Row, detail: number, run: (row: Row) => void) => {
    if (working.current) return;
    if (confirming !== key) {
      askedAt.current = Date.now();
      setConfirming(key);
    } else if (detail <= 1 && Date.now() - askedAt.current >= CONFIRM_AFTER_MS) {
      // Not the second half of a double click.
      run(row);
    }
  };

  // Not read yet counts as on.
  const off = localOnly !== false;

  return (
    <div className="card" style={wrap}>
      <div className="card-header">
        <h3 className="card-title">Download a model</h3>
      </div>
      <p style={{ marginTop: 0 }}>
        Find a .gguf model on Hugging Face and download one file of it. TOOL uses no login and downloads only when you ask.
      </p>
      {/* Always there, so the words are announced when they come. */}
      <div role="status">{off && <p>{(localOnly === true && heldText) || offText}</p>}</div>

      <form onSubmit={(e) => void search(e)}>
        <label htmlFor="model-search">Search Hugging Face</label>
        <div className="control-group">
          <input
            id="model-search"
            className="text-input"
            style={{ minWidth: 0, flexBasis: 160 }}
            maxLength={100}
            value={text}
            // Read-only, not disabled: the box keeps the keyboard while the switches are read.
            readOnly={off}
            aria-describedby="model-search-note"
            onChange={(e) => setText(e.target.value)}
            onKeyDown={(e) => e.key === 'Enter' && noRepeat(e)}
          />
          <button type="submit" className="btn sm" disabled={off || !text.trim()}>
            Search
          </button>
        </div>
        <div id="model-search-note" style={small}>
          {SEARCH_NOTE}
        </div>
      </form>
      <div role="status" style={small}>
        {looking}
      </div>
      <div role="status" style={small}>
        {starting ? ASKING_TEXT : ''}
      </div>
      <Message notice={searchNotice} />
      {refusal && <Message notice={{ tone: 'error', text: refusal }} />}

      {results && !repository && (
        <div>
          {results.length === 0 && <p>No models found.</p>}
          {results.map((found) => (
            <div key={found.repo} style={box}>
              <strong>{found.repo}</strong>
              <div style={small}>
                {licenseText(found.license)} Downloads reported by Hugging Face: {found.downloads ?? 'unknown'}.
              </div>
              {found.gated === true && <div style={small}>{TERMS_TEXT}</div>}
              <button
                className="btn sm"
                style={{ ...buttons, ...tall }}
                disabled={off}
                ref={back === found.repo ? focusHere : undefined}
                onClick={() => void show(found.repo)}
              >
                Show files
              </button>
            </div>
          ))}
        </div>
      )}

      {repository && (
        <section aria-label={`Files of ${repository.repo}`}>
          <h4 key={`${repository.repo}@${repository.revision}`} ref={focusHere} tabIndex={-1} style={{ margin: '8px 0', ...wrap }}>
            {repository.repo}
          </h4>
          <button
            className="btn sm"
            style={tall}
            onClick={() => {
              setBack(repository.repo);
              setRepository(null);
            }}
          >
            Back to the results
          </button>
          <p>
            {licenseText(repository.license)}{' '}
            <HubLink repo={repository.repo} revision={repository.revision}>
              Read it on Hugging Face
            </HubLink>
          </p>
          {repository.gated_or_private ? (
            <p>{CLOSED_TEXT}</p>
          ) : (
            <label style={{ display: 'flex', gap: 8, alignItems: 'flex-start' }}>
              <input
                type="checkbox"
                checked={ticked === tickKey(repository)}
                onChange={(e) => setTicked(e.target.checked ? tickKey(repository) : '')}
              />
              <span style={wrap}>
                {stated(repository.license)
                  ? 'I have seen the licence stated above and accept it for this download.'
                  : 'I have seen that no licence is stated and want to download it anyway.'}
              </span>
            </label>
          )}
          {repository.files.length === 0 && <p>No .gguf files at the top of this repository.</p>}
          {repository.list_cut_off && <p style={small}>The list is long and was cut off. Not every file is shown.</p>}
          {repository.files.length > 0 && <p style={small}>{FIT_NOTE}</p>}
          {repository.files.map((file) => (
            <div key={file.file} style={box}>
              <div>{file.file}</div>
              <div style={small}>
                Size: {sizeText(file.size)} · Quantization (from the file name): {quantization(file.file)}
              </div>
              <div style={small}>{fitText(file.fit)}</div>
              {file.refused && !repository.gated_or_private && <div style={small}>{file.refused}</div>}
              <button
                className="btn sm"
                style={{ ...buttons, ...held(!canStart(repository, file, ticked, localOnly, busy)) }}
                disabled={off || repository.gated_or_private || !!file.refused}
                aria-disabled={!canStart(repository, file, ticked, localOnly, busy)}
                aria-label={`Download ${file.file}`}
                onClick={() => canStart(repository, file, ticked, localOnly, busy) && void start(repository, file)}
              >
                Download
              </button>
            </div>
          ))}
        </section>
      )}

      <h4 ref={listHeading} tabIndex={-1} style={{ margin: '12px 0 4px' }}>
        Your downloads
      </h4>
      {rows.some(active) && <div style={small}>{CLOSING_TEXT}</div>}
      {listUnknown && (
        <div>
          Could not confirm the state of the downloads.{' '}
          <button className="btn sm" style={tall} onClick={() => void poller.current?.now()}>
            Check again
          </button>
        </div>
      )}
      <Message notice={rowNotice} />
      {rows.length === 0 && !listUnknown && <div style={small}>None listed.</div>}
      {rows.map((row) => {
        const shown = shownRow(row);
        const removes = nothingKept(row) ? 'Remove from the list' : 'Cancel download';
        const sure = nothingKept(row) ? 'Confirm: remove from the list' : 'Confirm: cancel and delete the partial file';
        const cancelAsked = confirming === askKey('cancel', row);
        const deleteAsked = confirming === askKey('delete', row);
        return (
          <div key={row.id} style={box}>
            <strong tabIndex={-1} ref={(node) => void rowNames.current.set(row.id, node)}>
              {row.file}
            </strong>
            <div style={small}>
              {row.repo} · {licenseText(row.license)}
            </div>
            <div>{shown.label}</div>
            {shown.detail && <div>{shown.detail}</div>}
            {checking === row.id && <div role="status">{RESUME_CHECK_TEXT}</div>}
            {shown.progress !== null && (
              <progress
                style={{ width: '100%' }}
                max={100}
                value={shown.progress === 'busy' ? undefined : shown.progress}
                aria-label={`Progress of ${row.file}`}
              />
            )}
            {row.state !== 'done' && (
              <div style={small}>
                {arrivedText(row.bytes_done)} of {sizeText(row.size)}
                {speeds[row.id] ? ` · about ${sizeText(speeds[row.id])} per second` : ''}
              </div>
            )}
            {shown.finished && (
              <div>
                <div>{START_HINT}</div>
                <div style={small}>{SAME_FILE_TEXT}</div>
              </div>
            )}
            {deletable(row) && <div role="status">{deleteAsked ? deleteQuestion(row) : ''}</div>}
            <div className="control-group" style={buttons}>
              {shown.pause && (
                <button
                  className="btn sm"
                  style={held(busy)}
                  aria-disabled={busy}
                  aria-label={`Pause ${row.file}`}
                  onClick={(e) => once(row, e.detail, (r) => void pause(r))}
                  onKeyDown={noRepeat}
                >
                  Pause
                </button>
              )}
              {shown.resume && (
                <button
                  className="btn sm"
                  style={held(busy)}
                  disabled={off && row.state !== 'done'}
                  aria-disabled={busy}
                  aria-label={`${shown.resume}: ${row.file}`}
                  onClick={(e) => once(row, e.detail, (r) => void resume(r))}
                  onKeyDown={noRepeat}
                >
                  {shown.resume}
                </button>
              )}
              {checking === row.id && (
                <button
                  className="btn sm"
                  style={tall}
                  aria-label={`Stop checking ${row.file}`}
                  onClick={(e) => e.detail > 1 || void stopChecking(row)}
                  onKeyDown={noRepeat}
                >
                  Stop checking
                </button>
              )}
              {(shown.pause || shown.remove) && (
                // One button that changes its words, so the keyboard stays on it.
                <button
                  className="btn sm"
                  style={held(busy)}
                  aria-disabled={busy}
                  aria-label={`${cancelAsked ? sure : removes}: ${row.file}`}
                  onClick={(e) => pressTwice(askKey('cancel', row), row, e.detail, (r) => void cancel(r))}
                  // A held key presses once.
                  onKeyDown={(e) => e.repeat && e.preventDefault()}
                  onBlur={() => setConfirming('')}
                >
                  {cancelAsked ? sure : removes}
                </button>
              )}
              {deletable(row) && (
                <button
                  className="btn sm"
                  style={held(busy)}
                  aria-disabled={busy}
                  aria-label={`${deleteAsked ? 'Confirm: delete the file' : 'Delete model file'}: ${row.file}`}
                  onClick={(e) => pressTwice(askKey('delete', row), row, e.detail, (r) => void deleteFile(r))}
                  onKeyDown={noRepeat}
                  onBlur={() => setConfirming('')}
                >
                  {deleteAsked ? 'Confirm: delete the file' : 'Delete model file'}
                </button>
              )}
            </div>
          </div>
        );
      })}
      <div
        role="status"
        aria-live="polite"
        style={{ position: 'absolute', width: 1, height: 1, overflow: 'hidden', clipPath: 'inset(50%)' }}
      >
        {said}
      </div>
    </div>
  );
}
