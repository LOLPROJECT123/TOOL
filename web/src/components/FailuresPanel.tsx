import { useCallback, useEffect, useState } from 'react';

// Failure types and regression cases (#67). Owner-only screen.
// Counts come from recorded runs by fixed rules. A case is saved only after
// the owner has seen its text. All recorded text is shown as plain text.

interface FailureType {
  id: string;
  name: string;
  kind: 'failure' | 'refusal';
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
}

interface Report {
  failures: { type_id: string; count: number }[];
  refusals: { type_id: string; count: number }[];
  findings: Finding[];
  refusal_findings: Finding[];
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
  expected: string;
  input: unknown;
}

interface SavedCase extends Draft {
  id: string;
  created_at: string;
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
  const [report, setReport] = useState<Report | null>(null);
  const [cases, setCases] = useState<SavedCase[]>([]);
  const [open, setOpen] = useState<{ finding: Finding; draft: Draft; digest: string } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    setError(null);
    setBusy(true);
    try {
      const [r, c] = await Promise.all([fetch('/api/failures'), fetch('/api/failures/cases')]);
      if (!r.ok) return setError(await errorText(r));
      if (!c.ok) return setError(await errorText(c));
      setReport(await r.json());
      setCases((await c.json()).cases);
    } catch {
      setError('The gateway could not be reached.');
    } finally {
      setBusy(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const nameOf = (id: string) => report?.types.find((t) => t.id === id)?.name ?? id;

  const review = async (finding: Finding) => {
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
      setOpen(null);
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
                    <button className="btn sm" onClick={() => void review(f)}>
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
            {group('Failures', report.failures, report.findings, 'No failure is recorded.')}
            {group(
              'Refused on purpose (not failures)',
              report.refusals,
              report.refusal_findings,
              'No refusal is recorded.',
            )}
            <p style={small}>
              Each list shows at most the newest 200 rows. Not counted: {report.not_recorded.join(' ')}
            </p>
          </>
        )}
        {open && (
          <section aria-label="Review before saving" style={{ marginTop: 16 }}>
            <h4>Review before saving: {nameOf(open.draft.type_id)}</h4>
            <p style={small}>
              This is everything that would be saved. Secrets the gateway recognizes are removed and long text is cut.
              Read it for anything private it may have missed.
            </p>
            <pre style={{ ...wrap, maxHeight: 300, overflow: 'auto' }}>{JSON.stringify(open.draft, null, 2)}</pre>
            <button className="btn sm primary" onClick={() => void save()}>
              Save as regression case
            </button>{' '}
            <button className="btn sm" onClick={() => setOpen(null)}>
              Close
            </button>
          </section>
        )}
        <section style={{ marginTop: 16 }}>
          <h4>Saved regression cases ({cases.length})</h4>
          {cases.length === 0 && <p style={small}>Nothing is saved. Nothing is saved unless you choose it.</p>}
          {cases.map((c) => (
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
