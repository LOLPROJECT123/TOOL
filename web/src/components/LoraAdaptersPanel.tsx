import { useEffect, useRef, useState } from 'react';
import { lists, readNote, useRead } from './readOrSay';

// LoRA adapters (#41). Owner-only screen.
// You register an adapter file the gateway has already seen on this machine. It
// checks and pins it, and refuses chats that name it when it is blocked or has
// changed. It does not load models, download anything or start an engine.

interface Summary {
  row_id: number;
  damaged: boolean;
  name: string;
  version_no: number;
  blocked: boolean;
  problem: string | null;
  adapter_sha256: string;
  base_sha256: string | null;
  manifest_sha256: string;
  declared_rank?: number;
  detected_rank?: number | null;
  served_as?: string[];
}

interface Finding {
  code: string;
  severity: 'block' | 'warn';
  message: string;
}

interface PolicyCheckResult {
  name: string;
  version_no: number;
  target_provider: string;
  target_model: string;
  inferred_vendor: string;
  allowed: boolean;
  findings: Finding[];
}

function isPolicyCheckResult(d: unknown): d is PolicyCheckResult {
  if (!d || typeof d !== 'object' || Array.isArray(d)) return false;
  const o = d as Record<string, unknown>;
  if (typeof o.name !== 'string') return false;
  if (typeof o.version_no !== 'number') return false;
  if (typeof o.target_provider !== 'string') return false;
  if (typeof o.target_model !== 'string') return false;
  if (typeof o.allowed !== 'boolean') return false;
  if (typeof o.inferred_vendor !== 'string') return false;
  if (!Array.isArray(o.findings)) return false;
  return o.findings.every((item) => {
    if (!item || typeof item !== 'object' || Array.isArray(item)) return false;
    const f = item as Record<string, unknown>;
    return (
      typeof f.code === 'string' &&
      (f.severity === 'block' || f.severity === 'warn') &&
      typeof f.message === 'string'
    );
  });
}

interface Detail extends Summary {
  findings?: Finding[];
  settings?: { llama_cpp: string[]; notes: string[] };
  manifest?: {
    adapter_path: string;
    base: { name: string; path: string | null };
    license_chain: { role: string; name: string; spdx: string; text: string }[];
    author_claims: string | null;
  };
}

type Role = 'base' | 'intermediate' | 'adapter';

interface ModelFile {
  path: string;
  file_name: string;
  status: string;
  detail: string;
}

interface LinkForm {
  role: Role;
  name: string;
  spdx: string;
  text: string;
}

const ROLE_LABEL: Record<Role, string> = {
  base: 'Base model',
  intermediate: 'In between',
  adapter: 'Adapter',
};

const emptyLink = (role: Role): LinkForm => ({ role, name: '', spdx: '', text: '' });

const EMPTY = {
  name: '',
  adapter_path: '',
  expected_sha256: '',
  base_name: '',
  base_path: '',
  rank: '',
  engine: 'llama_cpp',
  scale: '1',
  context: '',
  served_as: '',
  author_claims: '',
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

const danger = { color: 'var(--danger, #b42318)' };
const small = { fontSize: 12, opacity: 0.8, wordBreak: 'break-all' as const };
const column = { display: 'flex', flexDirection: 'column' as const, gap: 6, margin: '8px 0' };

export function LoraAdaptersPanel() {
  const listed = useRead<{ adapters: Summary[] }>('/api/lora-adapters', (b) => lists(b, 'adapters'));
  const seen = useRead<{ files: ModelFile[] }>('/api/models/integrity', (b) => lists(b, 'files'));
  // Null while not known: not read yet, or the read failed.
  const adapters = listed.problem ? null : (listed.data?.adapters ?? null);
  const found = seen.problem ? null : (seen.data?.files ?? null);
  const files = found ?? [];
  const load = listed.again;
  const loadFiles = seen.again;
  const [open, setOpen] = useState<Detail | null>(null);
  const [form, setForm] = useState(EMPTY);
  const [chain, setChain] = useState<LinkForm[]>([emptyLink('base'), emptyLink('adapter')]);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [busy, setBusy] = useState(false);
  const [policyProvider, setPolicyProvider] = useState('');
  const [policyModel, setPolicyModel] = useState('');
  const [policyResult, setPolicyResult] = useState<PolicyCheckResult | null>(null);
  const [policyError, setPolicyError] = useState('');
  const [policyBusy, setPolicyBusy] = useState(false);
  const policySeqRef = useRef(0);
  const policyAbortRef = useRef<AbortController | null>(null);

  const selectedName = open?.name ?? '';
  const selectedVersion = open?.version_no ?? -1;
  const selectedManifestSha = open?.manifest_sha256 ?? '';
  useEffect(() => {
    policySeqRef.current += 1;
    policyAbortRef.current?.abort();
    policyAbortRef.current = null;
    setPolicyResult(null);
    setPolicyError('');
    setPolicyBusy(false);
  }, [selectedName, selectedVersion, selectedManifestSha]);

  useEffect(() => {
    return () => {
      policySeqRef.current += 1;
      policyAbortRef.current?.abort();
    };
  }, []);

  const checkCompatibility = async (name: string) => {
    const provider = policyProvider.trim();
    const model = policyModel.trim();
    if (!provider || !model) {
      setPolicyResult(null);
      setPolicyError('Enter both a provider and a model.');
      return;
    }
    const seq = ++policySeqRef.current;
    policyAbortRef.current?.abort();
    const controller = new AbortController();
    policyAbortRef.current = controller;
    setPolicyBusy(true);
    setPolicyResult(null);
    setPolicyError('');
    try {
      const qs = new URLSearchParams({ provider, model }).toString();
      const res = await fetch(`/api/lora-adapters/${encodeURIComponent(name)}/policy-check?${qs}`, {
        signal: controller.signal,
      });
      const data = await res.json().catch(() => null);
      if (seq !== policySeqRef.current) return;
      if (!res.ok) {
        const msg =
          data && typeof data === 'object' && typeof (data as Record<string, unknown>).error === 'string'
            ? ((data as Record<string, unknown>).error as string)
            : `Request failed (HTTP ${res.status}).`;
        setPolicyError(msg);
        return;
      }
      if (!isPolicyCheckResult(data)) {
        setPolicyError('Unexpected policy check response.');
        return;
      }
      setPolicyResult(data);
    } catch (e) {
      if (seq !== policySeqRef.current) return;
      if (controller.signal.aborted || (e instanceof DOMException && e.name === 'AbortError')) return;
      setPolicyError(e instanceof Error ? e.message : String(e));
    } finally {
      if (seq === policySeqRef.current) {
        setPolicyBusy(false);
      }
    }
  };

  const rescan = async () => {
    setBusy(true);
    setError('');
    setNotice('');
    try {
      const res = await fetch('/api/discovery/rescan', { method: 'POST' });
      if (!res.ok) setError(await errorText(res));
      else setNotice('Rescanned. New files are hashed in the background; a large one takes a while. Press Refresh list.');
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
      await loadFiles();
    }
  };

  const show = async (name: string) => {
    const res = await fetch(`/api/lora-adapters/${encodeURIComponent(name)}`);
    if (!res.ok) {
      setError(await errorText(res));
      return;
    }
    setOpen(await res.json());
  };

  const act = async (what: () => Promise<Response>, done: string, then: () => Promise<void> | void) => {
    setBusy(true);
    setError('');
    setNotice('');
    try {
      const res = await what();
      if (!res.ok) setError(await errorText(res));
      else {
        setNotice(done);
        await then();
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
      await load();
      await loadFiles();
    }
  };

  // A file saved over one TOOL had recorded, for example a retrained adapter.
  const changedFile = (path: string | null | undefined, then: () => Promise<void> | void = () => {}) => {
    const f = files.find((x) => x.path === path);
    if (!f || f.status !== 'changed') return null;
    const hashes = /SHA-256 was (\w+), now (\w+)/.exec(f.detail);
    return (
      <div style={column}>
        <span style={danger}>{f.file_name} is different from the one TOOL recorded.</span>
        <span style={small}>{hashes ? `Recorded SHA-256 ${hashes[1]}… · current ${hashes[2]}…` : f.detail}</span>
        <div>
          <button
            className="btn sm"
            disabled={busy}
            onClick={() => {
              if (!window.confirm(`Use the file now at ${f.path}? Do this only if you replaced it on purpose. Adapters registered with the old file stay refused until you register them again.`)) return;
              void act(
                () =>
                  fetch('/api/models/integrity', {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ path: f.path, action: 'accept' }),
                  }),
                'TOOL now records the new file. Register the adapter again to use it.',
                then,
              );
            }}
          >
            Use the new file
          </button>
        </div>
      </div>
    );
  };

  const register = () => {
    const name = form.name.trim();
    const body = {
      manifest_version: 1,
      name,
      adapter_path: form.adapter_path,
      expected_sha256: form.expected_sha256.trim() || null,
      base: { name: form.base_name.trim(), path: form.base_path || null },
      rank: Number(form.rank),
      serving: { engine: form.engine, scale: Number(form.scale), context: form.context.trim() ? Number(form.context) : null },
      served_as: form.served_as
        .split('\n')
        .map((s) => s.trim())
        .filter(Boolean),
      license_chain: chain.map((l) => ({ ...l, name: l.name.trim(), spdx: l.spdx.trim() })),
      author_claims: form.author_claims.trim() || null,
    };
    void act(
      () =>
        fetch('/api/lora-adapters', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(body),
        }),
      'Registered. Read the results below.',
      () => show(name),
    );
  };

  const field = (key: keyof typeof EMPTY, label: string) => (
    <input aria-label={label} placeholder={label} value={form[key]} onChange={(e) => setForm({ ...form, [key]: e.target.value })} />
  );

  const picker = (key: 'adapter_path' | 'base_path', label: string, none: string) => (
    <label>
      {label}
      <select
        style={{ display: 'block', width: '100%' }}
        value={form[key]}
        onChange={(e) => setForm({ ...form, [key]: e.target.value })}
      >
        <option value="">{none}</option>
        {files.map((f) => (
          <option key={f.path} value={f.path}>
            {f.file_name} ({f.status}) · {f.path}
          </option>
        ))}
      </select>
    </label>
  );

  const setLink = (index: number, change: Partial<LinkForm>) =>
    setChain((c) => c.map((l, i) => (i === index ? { ...l, ...change } : l)));

  const findings = (d: Detail, severity: Finding['severity'], title: string) => {
    const list = (d.findings ?? []).filter((f) => f.severity === severity);
    if (list.length === 0) return null;
    return (
      <div style={severity === 'block' ? danger : undefined}>
        <strong>
          {title} ({list.length})
        </strong>
        <ul>
          {list.map((f, i) => (
            <li key={i}>{f.message}</li>
          ))}
        </ul>
      </div>
    );
  };

  const detail = (d: Detail) => (
    <div style={{ borderTop: '2px solid var(--border)', marginTop: 10, paddingTop: 10 }}>
      <div style={{ display: 'flex', justifyContent: 'space-between', gap: 8, flexWrap: 'wrap' }}>
        <strong>
          {d.name}, version {d.version_no}
        </strong>
        <button className="btn sm" onClick={() => setOpen(null)}>
          Close
        </button>
      </div>
      {d.problem ? <p style={danger}>Chats that use it are refused: {d.problem}.</p> : <p>Chats may use it.</p>}
      <p>Not evaluated on TOOL.</p>
      {changedFile(d.manifest?.adapter_path, () => show(d.name))}
      {changedFile(d.manifest?.base.path, () => show(d.name))}
      {!found && <p>Whether its files have changed since they were recorded is not known.</p>}
      <div style={small}>
        Adapter file SHA-256: {d.adapter_sha256}
        <br />
        Base file SHA-256: {d.base_sha256 ?? 'no base file given'}
        <br />
        Manifest SHA-256: {d.manifest_sha256}
        <br />
        Rank in the file: {d.detected_rank ?? 'not found'} · Rank you declared: {d.declared_rank ?? 'unknown'}
      </div>
      {findings(d, 'block', 'Blocked')}
      {findings(d, 'warn', 'Check these')}
      {d.manifest?.author_claims && (
        <p>
          The author's claim. Not checked. <q>{d.manifest.author_claims}</q>
        </p>
      )}
      {d.manifest?.license_chain.map((l, i) => (
        <details key={i}>
          <summary>
            License {i + 1}: {l.name} ({l.spdx})
          </summary>
          <pre style={{ whiteSpace: 'pre-wrap', wordBreak: 'break-word', maxHeight: 240, overflow: 'auto' }}>{l.text}</pre>
        </details>
      ))}
      {d.settings && (
        <div>
          <strong>Settings to copy</strong> <span style={small}>(shown only; TOOL never runs them)</span>
          {d.settings.llama_cpp.length > 0 && (
            <pre style={{ whiteSpace: 'pre-wrap', wordBreak: 'break-all' }}>{d.settings.llama_cpp.join('\n')}</pre>
          )}
          {d.settings.notes.map((n, i) => (
            <div key={i} style={small}>
              {n}
            </div>
          ))}
        </div>
      )}
      <div style={{ borderTop: '1px solid var(--border)', marginTop: 10, paddingTop: 10 }}>
        <strong>Target compatibility check</strong>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void checkCompatibility(d.name);
          }}
          style={{ display: 'flex', flexWrap: 'wrap', gap: 6, marginTop: 6, alignItems: 'center' }}
        >
          <input
            type="text"
            aria-label="Target provider"
            placeholder="Provider (e.g. ollama, anthropic)"
            value={policyProvider}
            onChange={(e) => {
              setPolicyProvider(e.target.value);
              setPolicyResult(null);
              setPolicyError('');
            }}
          />
          <input
            type="text"
            aria-label="Target model"
            placeholder="Model (e.g. qwen3, claude-sonnet-4)"
            value={policyModel}
            onChange={(e) => {
              setPolicyModel(e.target.value);
              setPolicyResult(null);
              setPolicyError('');
            }}
          />
          <button className="btn sm" type="submit" disabled={policyBusy}>
            {policyBusy ? 'Checking…' : 'Check compatibility'}
          </button>
        </form>
        {policyError && (
          <p style={{ ...danger, marginTop: 6, marginBottom: 0 }}>{policyError}</p>
        )}
        {policyResult && (
          <div style={{ marginTop: 6 }}>
            <div>
              <strong style={policyResult.allowed ? undefined : danger}>
                {policyResult.allowed ? 'Allowed' : 'Blocked'}
              </strong>{' '}
              <span style={small}>
                Target: {policyResult.target_provider} / {policyResult.target_model} · Inferred vendor: {policyResult.inferred_vendor}
              </span>
            </div>
            {policyResult.findings.length > 0 && (
              <ul style={{ margin: '4px 0 0 18px', padding: 0 }}>
                {policyResult.findings.map((f, i) => (
                  <li key={`${f.code}-${i}`} style={f.severity === 'block' ? danger : undefined}>
                    [{f.severity}] {f.code}: {f.message}
                  </li>
                ))}
              </ul>
            )}
          </div>
        )}
      </div>
      <div className="control-group">
        <button
          className="btn sm"
          disabled={busy}
          onClick={() =>
            void act(
              () => fetch(`/api/lora-adapters/${encodeURIComponent(d.name)}/recheck`, { method: 'POST' }),
              'Files hashed again.',
              () => show(d.name),
            )
          }
        >
          Re-check
        </button>
        <button
          className="btn sm"
          disabled={busy}
          onClick={() =>
            void act(
              () => fetch(`/api/lora-adapters/${encodeURIComponent(d.name)}/remove`, { method: 'POST' }),
              'Removed. The file was not touched.',
              () => setOpen(null),
            )
          }
        >
          Remove
        </button>
      </div>
    </div>
  );

  return (
    <div className="card">
      <div className="card-header">
        <h3 className="card-title">LoRA adapters</h3>
        <button className="btn sm" onClick={() => void load()} disabled={busy}>
          Refresh
        </button>
      </div>
      <p style={{ marginTop: 0 }}>
        Register an adapter file that is already on this computer. TOOL checks the file but does not load it, so it cannot
        prove which adapter the engine is using. A file replaced with identical size and modified time is caught only by
        Re-check.
      </p>
      {error && <div style={danger}>{error}</div>}
      {notice && <div>{notice}</div>}
      {readNote([['the list of adapters', listed], ['the list of model files', seen]])}

      <details>
        <summary>Register an adapter</summary>
        <div style={column}>
          {field('name', 'Name (lower-case letters, digits, hyphens)')}
          <span style={small}>
            You can pick only files TOOL has seen: put them in the gateway's models folder, a "models" folder in your home
            folder, the LM Studio models folder or the Hugging Face cache, then rescan.
          </span>
          <div className="control-group">
            <button className="btn sm" disabled={busy} onClick={() => void rescan()}>
              Rescan model folders
            </button>
            <button className="btn sm" disabled={busy} onClick={() => void loadFiles()}>
              Refresh list
            </button>
          </div>
          {picker('adapter_path', 'Adapter file', 'Pick the adapter file')}
          {changedFile(form.adapter_path)}
          {field('expected_sha256', "Publisher's SHA-256 (optional)")}
          {field('base_name', 'Base model name')}
          {picker('base_path', 'Base model file (optional)', 'No base file')}
          {changedFile(form.base_path)}
          {field('rank', 'Rank (1 to 1024)')}
          <label>
            Engine{' '}
            <select value={form.engine} onChange={(e) => setForm({ ...form, engine: e.target.value })}>
              <option value="llama_cpp">llama.cpp</option>
              <option value="ollama">Ollama</option>
            </select>
          </label>
          {field('scale', 'Scale (above 0, at most 2)')}
          {field('context', 'Context size (optional)')}
          <textarea
            aria-label="Served-as model ids"
            placeholder="Model ids the engine will use for this adapter, one per line (1 to 4)"
            value={form.served_as}
            onChange={(e) => setForm({ ...form, served_as: e.target.value })}
          />
          {field('author_claims', "The author's claim (optional, not checked)")}
          <strong>License chain</strong>
          <span style={small}>Base model first, adapter last. Paste each full license text.</span>
          {chain.map((l, i) => (
            <div key={i} style={{ ...column, borderTop: '1px solid var(--border)', paddingTop: 6 }}>
              <strong>{ROLE_LABEL[l.role]}</strong>
              <input placeholder="Name" value={l.name} onChange={(e) => setLink(i, { name: e.target.value })} />
              <input
                placeholder="License id, e.g. Apache-2.0"
                value={l.spdx}
                onChange={(e) => setLink(i, { spdx: e.target.value })}
              />
              <textarea placeholder="Full license text" rows={4} value={l.text} onChange={(e) => setLink(i, { text: e.target.value })} />
              {l.role === 'intermediate' && (
                <button className="btn sm" onClick={() => setChain((c) => c.filter((_, at) => at !== i))}>
                  Remove this link
                </button>
              )}
            </div>
          ))}
          <div className="control-group">
            <button
              className="btn sm"
              disabled={chain.length >= 6}
              onClick={() => setChain((c) => [...c.slice(0, -1), emptyLink('intermediate'), c[c.length - 1]])}
            >
              Add a link in between
            </button>
            <button className="btn sm" disabled={busy || !form.name.trim() || !form.adapter_path} onClick={register}>
              Check and register
            </button>
          </div>
        </div>
      </details>

      {adapters?.length === 0 && <p>No adapters yet.</p>}
      {adapters?.map((a) => (
        <div key={a.row_id} style={{ borderTop: '1px solid var(--border)', padding: '10px 0' }}>
          {a.damaged ? (
            <div style={danger}>
              <strong>{a.name || 'Unnamed record'}</strong> {a.problem}{' '}
              <button
                className="btn sm"
                disabled={busy}
                onClick={() =>
                  void act(
                    () => fetch(`/api/lora-adapter-rows/${a.row_id}/remove`, { method: 'POST' }),
                    'Removed. No file was touched.',
                    () => setOpen(null),
                  )
                }
              >
                Remove
              </button>
            </div>
          ) : (
          <>
          <button className="btn sm" onClick={() => void show(a.name)}>
            {a.name}
          </button>{' '}
          {a.blocked ? <span style={danger}>Blocked</span> : a.problem ? <span style={danger}>Refused</span> : 'Usable'}
          <div style={small}>
            Version {a.version_no} · Not evaluated on TOOL · Used as {a.served_as?.join(', ') ?? 'unknown'}
          </div>
          </>
          )}
        </div>
      ))}
      {open && detail(open)}
    </div>
  );
}
