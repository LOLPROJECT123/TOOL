import { useEffect, useRef, useState } from 'react';
import { lists, readNote, useRead } from './readOrSay';

// Failure types and regression cases (#67). Owner-only screen.
// Counts come from recorded runs by fixed rules. A case is saved only after
// the owner has seen its text. All recorded text is shown as plain text.

interface FailureType {
  id: string;
  name: string;
  kind: 'failure' | 'refusal' | 'unclear';
  rule: string;
  example: string;
  expected: string;
}

interface Finding {
  type_id: string;
  table: string;
  row_id: string;
  at: string;
  app_version: string | null;
  detail: string;
  session_id: string | null;
  chat_title: string | null;
}

interface Report {
  failures: { type_id: string; count: number }[];
  refusals: { type_id: string; count: number }[];
  unclear: { type_id: string; count: number }[];
  findings: Finding[];
  refusal_findings: Finding[];
  unclear_findings: Finding[];
  incomplete: boolean;
  incomplete_reasons: string[];
  not_recorded: string[];
  types: FailureType[];
}

interface Draft {
  type_id: string;
  origin_table: string;
  origin_id: string;
  origin_at: string;
  app_version: string | null;
  session_id: string | null;
  expected: string;
  input: unknown;
}

interface SavedCase extends Draft {
  id: string;
  created_at: string;
}

interface RegressionPack {
  schema_version: number;
  exported_at: string;
  case_count: number;
  distinct_types: string[];
  cases: SavedCase[];
  sha256: string;
}

async function errorText(res: Response): Promise<string> {
  try {
    const d = await res.json();
    if (d && typeof d.error === 'string') return d.error;
  } catch {
    /* not JSON */
  }
  return `Request failed (HTTP ${res.status}).`;
}

const danger = { color: 'var(--danger, #b42318)' };
const small = { fontSize: 12, opacity: 0.8 };
const wrap = { overflowWrap: 'anywhere' as const, whiteSpace: 'pre-wrap' as const };

export function FailuresPanel() {
  // The two reads fail or succeed on their own.
  const found = useRead<Report>('/api/failures', (b) => lists(b, 'findings'));
  const saved = useRead<{ cases: SavedCase[] }>('/api/failures/cases', (b) => lists(b, 'cases'));
  // An older report stays, marked as older; the count of cases does not.
  const report = found.data;
  const cases = saved.problem ? null : (saved.data?.cases ?? null);
  const busy = found.reading || saved.reading;
  const [open, setOpen] = useState<{ finding: Finding; draft: Draft; digest: string } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [exporting, setExporting] = useState(false);
  const [exportError, setExportError] = useState<string | null>(null);
  const [exportedPack, setExportedPack] = useState<{ pack: RegressionPack; json: string } | null>(null);
  const [copyStatus, setCopyStatus] = useState<string | null>(null);
  const exportSeq = useRef(0);

  // The review opens below the lists, so bring it into view and focus it.
  const reviewRef = useRef<HTMLElement>(null);
  const openedFrom = useRef<HTMLElement | null>(null);
  useEffect(() => {
    if (!open) return;
    reviewRef.current?.focus({ preventScroll: true });
    reviewRef.current?.scrollIntoView({ block: 'start' });
  }, [open]);
  const close = () => {
    setOpen(null);
    openedFrom.current?.focus();
  };

  const load = async () => {
    setError(null);
    await Promise.all([found.again(), saved.again()]);
  };

  const exportPack = async () => {
    const seq = ++exportSeq.current;
    setExporting(true);
    setExportError(null);
    setExportedPack(null);
    setCopyStatus(null);
    try {
      const res = await fetch('/api/failures/cases/export');
      if (seq !== exportSeq.current) return;
      if (!res.ok) {
        const msg = await errorText(res);
        if (seq !== exportSeq.current) return;
        setExportError(msg);
        return;
      }
      const data = (await res.json().catch(() => null)) as RegressionPack | null;
      if (seq !== exportSeq.current) return;
      if (
        !data ||
        typeof data.case_count !== 'number' ||
        !Array.isArray(data.distinct_types) ||
        !Array.isArray(data.cases) ||
        typeof data.sha256 !== 'string'
      ) {
        setExportError('The gateway returned an invalid regression pack.');
        return;
      }
      setExportedPack({ pack: data, json: JSON.stringify(data, null, 2) });
    } catch {
      if (seq !== exportSeq.current) return;
      setExportError('The gateway could not be reached.');
    } finally {
      if (seq === exportSeq.current) setExporting(false);
    }
  };

  const copyPackJson = async () => {
    if (!exportedPack) return;
    setCopyStatus(null);
    if (!navigator.clipboard?.writeText) {
      setCopyStatus('Clipboard copy is not available in this browser.');
      return;
    }
    try {
      await navigator.clipboard.writeText(exportedPack.json);
      setCopyStatus('Copied JSON to clipboard.');
    } catch {
      setCopyStatus('Could not copy JSON to clipboard.');
    }
  };

  const nameOf = (id: string) => report?.types.find((t) => t.id === id)?.name ?? id;

  const review = async (finding: Finding, from: HTMLElement) => {
    openedFrom.current = from;
    setError(null);
    setNotice(null);
    const q = new URLSearchParams({ table: finding.table, row_id: finding.row_id, type_id: finding.type_id });
    try {
      const res = await fetch(`/api/failures/draft?${q}`);
      if (!res.ok) return setError(await errorText(res));
      const data = await res.json();
      setOpen({ finding, draft: data.draft, digest: data.digest });
    } catch {
      setError('The gateway could not be reached.');
    }
  };

  const save = async () => {
    if (!open) return;
    setError(null);
    const { finding, digest } = open;
    try {
      const res = await fetch('/api/failures/cases', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ table: finding.table, row_id: finding.row_id, type_id: finding.type_id, digest }),
      });
      if (!res.ok) return setError(await errorText(res));
      exportSeq.current += 1;
      setExportedPack(null);
      setCopyStatus(null);
      setExportError(null);
      close();
      setNotice('Saved as a regression case. It stays on this computer.');
      await load();
    } catch {
      setError('The gateway could not be reached.');
    }
  };

  const group = (title: string, counts: Report['failures'], findings: Finding[], empty: string) => (
    <section style={{ marginTop: 16 }}>
      <h4>{title}</h4>
      {counts.length === 0 && <p style={small}>{empty}</p>}
      {counts.map((c) => {
        const type = report?.types.find((t) => t.id === c.type_id);
        return (
          <details key={c.type_id} style={{ marginBottom: 6 }}>
            <summary>
              {nameOf(c.type_id)}: {c.count}
            </summary>
            <p style={small}>
              {type?.rule} Example: {type?.example}
            </p>
            <ul style={{ paddingLeft: 18 }}>
              {findings
                .filter((f) => f.type_id === c.type_id)
                .map((f) => (
                  <li key={`${f.table}/${f.row_id}`} style={{ marginBottom: 6 }}>
                    <div style={wrap}>{f.detail}</div>
                    <div style={{ ...small, ...wrap }}>
                      From {f.table}, row {f.row_id} · {f.at} · app version {f.app_version ?? 'not recorded'}
                    </div>
                    {f.session_id && (
                      <div style={{ ...small, ...wrap }}>
                        Chat: {f.chat_title ?? 'no title'} ({f.session_id})
                      </div>
                    )}
                    <button className="btn sm" onClick={(e) => void review(f, e.currentTarget)}>
                      Review
                    </button>
                  </li>
                ))}
            </ul>
          </details>
        );
      })}
    </section>
  );

  return (
    <div style={{ padding: 24 }}>
      <div className="container-wide">
        <h3>Failure types</h3>
        <p style={small}>
          Sorted by fixed rules from recorded eval runs, tool audit rows and saved chat replies. No model judges them.
        </p>
        <button className="btn sm" onClick={() => void load()} disabled={busy}>
          {busy ? 'Reading…' : 'Refresh'}
        </button>
        {error && (
          <p role="alert" style={danger}>
            {error}
          </p>
        )}
        {notice && <p role="status">{notice}</p>}
        {readNote([['the report', found], ['the saved cases', saved]], !!found.problem && !!report)}
        {report && (
          <>
            {report.incomplete && (
              <div role="status" style={{ marginTop: 8 }}>
                <strong>These counts are incomplete.</strong>
                <ul style={{ paddingLeft: 18 }}>
                  {report.incomplete_reasons.map((r) => (
                    <li key={r} style={small}>
                      {r}
                    </li>
                  ))}
                </ul>
              </div>
            )}
            {group('Failures', report.failures, report.findings, 'No failure is recorded in the rows read. Some failures are not recorded, listed below.')}
            {group(
              'Refused on purpose (not failures)',
              report.refusals,
              report.refusal_findings,
              'No refusal is recorded in the rows read.',
            )}
            {group(
              'Refused or not completed (the record cannot tell which; in neither count)',
              report.unclear,
              report.unclear_findings,
              'Nothing of this kind is recorded in the rows read.',
            )}
            <h4 style={{ marginTop: 16 }}>What these counts miss</h4>
            <ul style={{ paddingLeft: 18 }}>
              {report.not_recorded.map((n) => (
                <li key={n} style={small}>
                  {n}
                </li>
              ))}
            </ul>
            <p style={small}>Each type lists at most its newest 200 rows.</p>
          </>
        )}
        {open && (
          <section ref={reviewRef} tabIndex={-1} aria-label="Review before saving" style={{ marginTop: 16 }}>
            <h4>Review before saving: {nameOf(open.draft.type_id)}</h4>
            <p style={small}>
              This is everything that would be saved. Secrets the gateway recognizes are removed and long text is cut.
              Read it for anything private it may have missed.
            </p>
            <pre style={{ ...wrap, maxHeight: 300, overflow: 'auto' }}>{JSON.stringify(open.draft, null, 2)}</pre>
            <button className="btn sm primary" onClick={() => void save()}>
              Save as regression case
            </button>{' '}
            <button className="btn sm" onClick={close}>
              Close
            </button>
          </section>
        )}
        <section style={{ marginTop: 16 }}>
          <h4>Saved regression cases ({cases?.length ?? 'unknown'})</h4>
          <div style={{ marginBottom: 8 }}>
            <button className="btn sm" onClick={() => void exportPack()} disabled={exporting}>
              {exporting ? 'Exporting…' : 'Export regression pack'}
            </button>
          </div>
          {exportError && (
            <p role="alert" style={danger}>
              {exportError}
            </p>
          )}
          {exportedPack && (
            <div style={{ marginBottom: 12 }}>
              <p style={small}>
                Cases: {exportedPack.pack.case_count} · Distinct types: {exportedPack.pack.distinct_types.length} ·
                SHA-256: {exportedPack.pack.sha256.slice(0, 16)}
              </p>
              <button className="btn sm" onClick={() => void copyPackJson()}>
                Copy JSON
              </button>
              {copyStatus && (
                <span role="status" style={{ ...small, marginLeft: 8 }}>
                  {copyStatus}
                </span>
              )}
              <pre style={{ ...wrap, maxHeight: 300, overflow: 'auto', marginTop: 8 }}>{exportedPack.json}</pre>
            </div>
          )}
          {cases?.length === 0 && <p style={small}>Nothing is saved. Nothing is saved unless you choose it.</p>}
          {cases?.map((c) => (
            <details key={c.id} style={{ marginBottom: 6 }}>
              <summary>
                {nameOf(c.type_id)} · {c.created_at}
              </summary>
              <pre style={{ ...wrap, maxHeight: 300, overflow: 'auto' }}>{JSON.stringify(c, null, 2)}</pre>
            </details>
          ))}
        </section>
      </div>
    </div>
  );
}
