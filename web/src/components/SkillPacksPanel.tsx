import { useState } from 'react';
import { lists, readNote, useRead } from './readOrSay';
import {
  formatLicenseBasisChangeNote,
  formatLicenseChangeNotice,
  hasVersionLicenseChanged,
  summarizeLicenseHistory,
  type LicenseHistoryEntry,
} from './skillLicenseMeta';

// Skills (#41). Owner-only screen.
// A skill is a folder with SKILL.md in a git repository in your workspace,
// pinned to an exact commit. You read and approve the exact text before it
// can be used. The gateway never runs anything from a skill.

interface VersionSummary {
  id: string;
  version_no: number;
  state: 'candidate' | 'approved' | 'rejected';
  blocked: boolean;
  block_count: number;
  warn_count: number;
  description: string;
  commit: string;
  license: string;
  license_changed_from_active?: boolean;
  license_basis_changed?: boolean;
}

interface Skill {
  name: string;
  active_version_id: string | null;
  versions: VersionSummary[];
  approx_tokens: number;
}

interface Finding {
  code: string;
  severity: 'block' | 'warn';
  path: string;
  line: number;
  message: string;
}

interface Detail {
  id: string;
  name: string;
  version_no: number;
  description: string;
  state: VersionSummary['state'];
  blocked: boolean;
  active: boolean;
  source_repo: string;
  source_path: string;
  commit: string;
  license: string;
  license_basis: string;
  content_sha256: string;
  findings_sha256: string;
  findings: Finding[];
  origin: 'own_work' | 'third_party';
  approx_tokens: number;
  files: { path: string; size: number; body: string }[];
  changes: {
    against_version_id: string | null;
    baseline_version_no?: number | null;
    added: string[];
    removed: string[];
    changed: string[];
    license_changed?: boolean;
    license_basis_changed?: boolean;
    previous_license?: string | null;
    previous_license_basis?: string | null;
  };
  license_history?: LicenseHistoryEntry[];
}

interface ChatSkill {
  name: string;
  on: boolean;
  active_version_id: string | null;
  last_result: string | null;
  last_at: string | null;
}

const STATE_LABEL: Record<VersionSummary['state'], string> = {
  candidate: 'Waiting for you',
  approved: 'Approved',
  rejected: 'Rejected',
};

const LAST_RESULT: Record<string, string> = {
  used: 'Included when the last message was prepared.',
  left_out_budget: 'Left out when the last message was prepared: it did not fit. A skill is sent whole or not at all.',
  left_out_changed: 'Left out when the last message was prepared: the stored files changed since you approved them.',
};

async function errorText(res: Response): Promise<string> {
  try {
    const d = await res.json();
    if (d && typeof d.error === 'string') return d.error;
  } catch {
    /* not JSON */
  }
  return `Request failed (HTTP ${res.status}).`;
}

const post = (url: string, body?: unknown, method = 'POST') =>
  fetch(url, {
    method,
    headers: body === undefined ? undefined : { 'Content-Type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  });

const danger = { color: 'var(--danger, #b42318)' };
const warning = { color: 'var(--warn, #9a6700)' };
const small = { fontSize: 12, opacity: 0.8 };

interface RunArm {
  arm: string;
  model_id: string;
  this_version: boolean;
  solved?: number;
  graded?: number;
}

/** A benchmark run that sent this version's text; the gateway picks them. */
interface VersionRun {
  id: string;
  created_at: string;
  status: string;
  provider: string;
  trials: number;
  tasks: number | null;
  arms: RunArm[];
  listed: boolean;
  comparison?: string;
  unreadable_trials?: number;
  /** The setting arm B changes; missing from a record that did not keep it. */
  changed?: string | null;
}

interface VersionRuns {
  runs: VersionRun[];
  unreadable: number;
  more: boolean;
}

// The words of the Eval arena page.
const RUN_STATUS: Record<string, string> = {
  running: 'Running',
  done: 'Finished',
  cancelled: 'Cancelled',
  stopped_token_limit: 'Stopped at the token limit',
  stopped_spend: 'Stopped by a spending limit',
  stopped_budget: 'Stopped: the budget was reached',
  stopped_privacy: 'Stopped by your privacy setting',
  stopped_integrity: 'Stopped: a model file failed its check',
  stopped_changed: 'Stopped: a skill or adapter changed',
  stopped_errors: 'Stopped: 5 trials in a row failed',
  failed: 'Failed',
  interrupted: 'Interrupted',
};

const fitsRuns = (body: unknown) => {
  const b = body as VersionRuns | null;
  return (
    lists(body, 'runs') &&
    typeof b?.unreadable === 'number' &&
    typeof b.more === 'boolean' &&
    b.runs.every((r) => Array.isArray(r?.arms))
  );
};

const solved = (a: RunArm) => {
  if (a.solved === undefined || a.graded === undefined) return 'not recorded';
  const share = a.graded === 0 ? 'none graded' : `${Math.round((a.solved / a.graded) * 100)}%`;
  return `${a.solved} / ${a.graded} (${share})`;
};

const many = (n: number, one: string) => `${n} ${one}${n === 1 ? '' : 's'}`;

function versionRun(r: VersionRun) {
  const models = [...new Set(r.arms.map((a) => a.model_id))];
  const done = r.status === 'done';
  return (
    <li key={r.id} style={{ marginBottom: 6 }}>
      <div>
        {new Date(r.created_at).toLocaleString()} · {r.provider}: {models.join(', ')}
        {r.tasks === null ? '' : ` · ${many(r.tasks, 'case')}, ${many(r.trials, 'trial')} each`}
      </div>
      <div>{r.changed ? `B changes: ${r.changed}.` : 'What B changes was not recorded.'}</div>
      {done ? (
        <>
          {r.arms.map((a) => (
            <div key={a.arm}>
              {a.arm}, {a.this_version ? 'with this version' : 'without it'}
              {models.length > 1 ? ` (${a.model_id})` : ''}: solved / graded {solved(a)}
            </div>
          ))}
          {r.comparison && <div>{r.comparison}</div>}
          {!!r.unreadable_trials && <div>{many(r.unreadable_trials, 'trial')} could not be read.</div>}
        </>
      ) : (
        <div>{RUN_STATUS[r.status] ?? r.status}. No result{r.status === 'running' ? ' yet' : ''}.</div>
      )}
      {!r.listed && <div style={small}>Too old for the Earlier runs list, which shows the newest 20.</div>}
    </li>
  );
}

/** The benchmark runs that used exactly this version. Shows, decides nothing. */
export function SkillVersionRuns({ versionId }: { versionId: string }) {
  const read = useRead<VersionRuns>(`/api/skill-packs/versions/${encodeURIComponent(versionId)}/benchmark-runs`, fitsRuns);
  const found = read.problem ? null : read.data;
  return (
    <div style={{ margin: '8px 0' }}>
      <strong>Benchmark runs that used this version</strong>{' '}
      <button className="btn sm" disabled={read.reading} onClick={() => void read.again()}>
        Read again
      </button>
      {readNote([['the benchmark runs of this version', read]])}
      {!read.problem && !found && <p>Reading benchmark runs…</p>}
      {found && found.runs.length === 0 && found.unreadable === 0 && <p>No benchmark run has used this version.</p>}
      {found && found.unreadable > 0 && (
        <p>
          {many(found.unreadable, 'run record')} naming this version could not be read, so this list may be incomplete.
        </p>
      )}
      {found && found.runs.length > 0 && (
        <>
          <ul style={{ margin: '4px 0', paddingLeft: 18 }}>{found.runs.map(versionRun)}</ul>
          {found.more && <p>Only the newest {found.runs.length} are shown.</p>}
          {found.runs.some((r) => r.listed) && (
            <p style={small}>To see a run in full, open Eval arena and find it under Earlier runs by its date.</p>
          )}
        </>
      )}
    </div>
  );
}

export function SkillPacksPanel({ activeSessionId }: { activeSessionId: string | null }) {
  const listed = useRead<{ skills: Skill[] }>('/api/skill-packs', (b) => lists(b, 'skills'));
  const forChat = useRead<{ skills: ChatSkill[] }>(
    activeSessionId ? `/api/skill-packs/session/${encodeURIComponent(activeSessionId)}` : null,
    (b) => lists(b, 'skills'),
  );
  const skills = listed.data?.skills ?? [];
  // Which skills are on in this chat; null while that is not known.
  const chat = forChat.problem ? null : (forChat.data?.skills ?? null);
  const [open, setOpen] = useState<Detail | null>(null);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);
  const [form, setForm] = useState({ repo_path: '', commit: '', path: '', own_work: false });

  const load = async () => {
    await Promise.all([listed.again(), forChat.again()]);
  };

  const show = async (id: string) => {
    const res = await fetch(`/api/skill-packs/versions/${encodeURIComponent(id)}`);
    if (!res.ok) {
      setError(await errorText(res));
      return;
    }
    setOpen(await res.json());
  };

  const run = async (what: () => Promise<Response>, done: string) => {
    setBusy(true);
    setError('');
    setNotice('');
    try {
      const res = await what();
      if (!res.ok) setError(await errorText(res));
      else {
        setNotice(done);
        if (open) await show(open.id);
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
      await load();
    }
  };

  const importSkill = async () => {
    setBusy(true);
    setError('');
    setNotice('');
    try {
      const res = await post('/api/skill-packs/import', {
        repo_path: form.repo_path.trim(),
        commit: form.commit.trim(),
        path: form.path.trim(),
        own_work: form.own_work,
      });
      if (!res.ok) setError(await errorText(res));
      else {
        const d = await res.json();
        const said = d.existing ? 'You already have exactly this version.' : 'Imported. Read it below before approving.';
        setNotice(d.earlier_rejected ? `${said} You rejected an earlier copy of this text.` : said);
        await show(d.version_id);
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      // "I wrote this" is said about one import only.
      setForm((f) => ({ ...f, own_work: false }));
      setBusy(false);
      await load();
    }
  };

  const decide = (d: Detail, decision: 'approve' | 'reject') =>
    run(
      () =>
        post(`/api/skill-packs/versions/${encodeURIComponent(d.id)}/decide`, {
          decision,
          content_sha256: d.content_sha256,
          findings_sha256: d.findings_sha256,
        }),
      decision === 'approve' ? 'Approved. Choose "Use this version" to start using it.' : 'Rejected.',
    );

  const downloadLock = async () => {
    const res = await fetch('/api/skill-packs/lock');
    if (!res.ok) {
      setError(await errorText(res));
      return;
    }
    const url = URL.createObjectURL(new Blob([JSON.stringify(await res.json(), null, 2)], { type: 'application/json' }));
    const a = document.createElement('a');
    a.href = url;
    a.download = 'skills.lock.json';
    a.click();
    URL.revokeObjectURL(url);
  };

  const findings = (d: Detail, severity: Finding['severity'], title: string) => {
    const list = d.findings.filter((f) => f.severity === severity);
    if (list.length === 0) return null;
    return (
      <div style={severity === 'block' ? danger : undefined}>
        <strong>
          {title} ({list.length})
        </strong>
        <ul>
          {list.map((f, i) => (
            <li key={i}>
              {f.path}
              {f.line ? `, line ${f.line}` : ''}: {f.message}
            </li>
          ))}
        </ul>
      </div>
    );
  };

  const detail = (d: Detail) => {
    const skill = skills.find((s) => s.name === d.name);
    const activeNo = skill?.versions.find((v) => v.id === skill.active_version_id)?.version_no;
    const goingBack = activeNo !== undefined && d.version_no < activeNo;
    const licenseNotice =
      !d.active && hasVersionLicenseChanged(d.changes)
        ? formatLicenseChangeNotice(d.license, d.changes.previous_license, d.changes.previous_license_basis, {
            currentVersionNo: d.version_no,
            baselineVersionNo: d.changes.baseline_version_no,
          })
        : null;
    const licenseBasisNote =
      !d.active && !hasVersionLicenseChanged(d.changes)
        ? formatLicenseBasisChangeNote(d.license_basis, d.changes.previous_license_basis, d.changes.license_basis_changed)
        : null;
    const licenseHistory = d.license_history
      ? [...d.license_history].sort((a, b) => a.version_no - b.version_no)
      : [];
    const licenseSummary = summarizeLicenseHistory(licenseHistory);
    return (
      <div style={{ borderTop: '2px solid var(--border)', marginTop: 10, paddingTop: 10 }}>
        <div style={{ display: 'flex', justifyContent: 'space-between', gap: 8, flexWrap: 'wrap' }}>
          <strong>
            {d.name}, version {d.version_no}
          </strong>
          <button className="btn sm" onClick={() => setOpen(null)}>
            Close
          </button>
        </div>
        <p>{d.description}</p>
        <div style={{ ...small, wordBreak: 'break-all' }}>
          {d.origin === 'own_work' ? 'You said you wrote this.' : 'Third-party skill.'} From {d.source_repo}
          {d.source_path ? `/${d.source_path}` : ''} at commit {d.commit}
          <br />
          License: {d.license} ({d.license_basis})
          <br />
          Content hash: {d.content_sha256}
          <br />
          About {d.approx_tokens} tokens per message (approximate). Not evaluated yet.
        </div>
        <SkillVersionRuns key={d.id} versionId={d.id} />
        {licenseNotice && (
          <div style={{ ...warning, margin: '8px 0', fontWeight: 600 }} role="alert">
            {licenseNotice}
          </div>
        )}
        {licenseBasisNote && (
          <div style={{ ...small, margin: '6px 0' }}>{licenseBasisNote}</div>
        )}
        {d.changes.against_version_id && !d.active && (
          <p>
            Compared with the version in use: added {d.changes.added.join(', ') || 'none'}; removed{' '}
            {d.changes.removed.join(', ') || 'none'}; changed {d.changes.changed.join(', ') || 'none'}.
          </p>
        )}
        {licenseHistory.length > 0 && (
          <details style={{ margin: '8px 0' }}>
            <summary>Per-version license history ({licenseHistory.length})</summary>
            {licenseSummary.distinctLicenses.length > 1 && (
              <div style={{ ...warning, ...small, margin: '4px 0' }}>
                Licenses seen across versions: {licenseSummary.distinctLicenses.join(' → ')}
              </div>
            )}
            <ul style={{ margin: '4px 0', paddingLeft: 18 }}>
              {licenseHistory.map((h) => (
                <li key={h.id} style={small}>
                  v{h.version_no} · {h.commit.slice(0, 10)} · {h.license} ({h.license_basis}) · {STATE_LABEL[h.state]}
                  {h.blocked ? ' · Blocked' : ''}
                </li>
              ))}
            </ul>
          </details>
        )}
        {findings(d, 'block', 'Blocked')}
        {findings(d, 'warn', 'Check these')}
        {d.files.map((f) => (
          <div key={f.path}>
            <strong>{f.path}</strong> <span style={small}>({f.size} bytes)</span>
            <pre style={{ whiteSpace: 'pre-wrap', wordBreak: 'break-word', maxHeight: 320, overflow: 'auto' }}>{f.body}</pre>
          </div>
        ))}
        <div className="control-group">
          {d.state === 'candidate' && !d.blocked && (
            <button className="btn sm" disabled={busy} onClick={() => void decide(d, 'approve')}>
              Approve
            </button>
          )}
          {d.state === 'candidate' && (
            <button className="btn sm" disabled={busy} onClick={() => void decide(d, 'reject')}>
              Reject
            </button>
          )}
          {d.state === 'approved' && !d.active && (
            <button
              className="btn sm"
              disabled={busy}
              onClick={() =>
                void run(
                  () => post(`/api/skill-packs/by-name/${encodeURIComponent(d.name)}/activate`, { version_id: d.id }),
                  'This version is now the one used.',
                )
              }
            >
              {goingBack ? 'Go back to this version' : 'Use this version'}
            </button>
          )}
          {d.active && (
            <button
              className="btn sm"
              disabled={busy}
              onClick={() =>
                void run(() => post(`/api/skill-packs/by-name/${encodeURIComponent(d.name)}/disable`), 'Turned off.')
              }
            >
              Turn off
            </button>
          )}
          {d.active && <span style={small}>Turning off also switches it off in every chat.</span>}
        </div>
      </div>
    );
  };

  return (
    <div className="card">
      <div className="card-header">
        <h3 className="card-title">Skills</h3>
        <button className="btn sm" onClick={() => void load()} disabled={busy}>
          Refresh
        </button>
      </div>
      <p style={{ marginTop: 0 }}>
        A skill is a folder of written instructions with a SKILL.md file. Skills are never run. They are checked for known
        problems, but the check can miss things, so read the text before you approve it. A skill turned on in a chat that uses
        an online provider is sent to that provider.
      </p>
      {error && <div style={danger}>{error}</div>}
      {notice && <div>{notice}</div>}

      <div style={{ display: 'flex', flexDirection: 'column', gap: 6, margin: '8px 0' }}>
        <input
          placeholder="Git folder in your workspace, e.g. my-skills"
          value={form.repo_path}
          onChange={(e) => setForm({ ...form, repo_path: e.target.value, own_work: false })}
        />
        <input
          placeholder="Exact commit (full id, not a branch or tag)"
          value={form.commit}
          onChange={(e) => setForm({ ...form, commit: e.target.value, own_work: false })}
        />
        <input
          placeholder="Skill folder inside it (leave empty for the top folder)"
          value={form.path}
          onChange={(e) => setForm({ ...form, path: e.target.value, own_work: false })}
        />
        <label>
          <input type="checkbox" checked={form.own_work} onChange={(e) => setForm({ ...form, own_work: e.target.checked })} />{' '}
          I wrote this skill
        </label>
        <div className="control-group">
          <button className="btn sm" disabled={busy || !form.repo_path.trim() || !form.commit.trim()} onClick={() => void importSkill()}>
            Import for review
          </button>
          <button className="btn sm" disabled={busy} onClick={() => void downloadLock()}>
            Download lockfile
          </button>
        </div>
      </div>

      {readNote([['the list of skills', listed], ['the skills of this chat', forChat]], listed.problem === 'failed' && skills.length > 0)}
      {!listed.problem && listed.data?.skills.length === 0 && <p>No skills yet.</p>}
      {skills.map((s) => {
        const mine = chat?.find((c) => c.name === s.name);
        return (
          <div key={s.name} style={{ borderTop: '1px solid var(--border)', padding: '10px 0' }}>
            <strong>{s.name}</strong>
            <div style={small}>
              About {s.approx_tokens} tokens per message (approximate) · Not evaluated yet ·{' '}
              {s.active_version_id ? 'A version is in use' : 'Turned off'}
            </div>
            {activeSessionId && (
              <label style={{ display: 'block', margin: '4px 0' }}>
                <input
                  type="checkbox"
                  checked={mine?.on ?? false}
                  disabled={busy || !chat || (!s.active_version_id && !mine?.on)}
                  onChange={(e) =>
                    void run(
                      () =>
                        post(
                          `/api/skill-packs/session/${encodeURIComponent(activeSessionId)}`,
                          { name: s.name, on: e.target.checked },
                          'PUT',
                        ),
                      e.target.checked ? 'On for this chat, from the next message.' : 'Off for this chat.',
                    )
                  }
                />{' '}
                Use in this chat{chat ? '' : ' (not known whether it is on)'}
              </label>
            )}
            {mine?.on && mine.last_result && <div style={small}>{LAST_RESULT[mine.last_result] ?? mine.last_result}</div>}
            <ul style={{ margin: '4px 0', paddingLeft: 18 }}>
              {s.versions.map((v) => (
                <li key={v.id}>
                  <button className="btn sm" onClick={() => void show(v.id)}>
                    Version {v.version_no}
                  </button>{' '}
                  {v.blocked && v.state === 'candidate' ? <span style={danger}>Blocked</span> : STATE_LABEL[v.state]}
                  {v.id === s.active_version_id ? ' · in use' : ''}
                  {v.license_changed_from_active === true && (
                    <span style={{ ...warning, marginLeft: 6, fontWeight: 600 }}>License changed</span>
                  )}
                  <span style={small}>
                    {' '}
                    · {v.commit.slice(0, 10)} · {v.license} · {v.block_count} blocked, {v.warn_count} to check
                  </span>
                </li>
              ))}
            </ul>
          </div>
        );
      })}
      {open && detail(open)}
    </div>
  );
}
