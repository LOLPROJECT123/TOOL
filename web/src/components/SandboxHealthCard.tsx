import { useEffect, useRef, useState } from 'react';

interface DeviceState {
  state: 'works' | 'denied' | 'could_not_check';
  code?: number | null;
}

interface ProgramCheck {
  name: string;
  state: string;
  detail: string;
}

interface DeviceReport {
  applies: boolean;
  devices: { nul: DeviceState; mount_point_manager: DeviceState } | null;
  message: string;
  what_to_do?: unknown;
  programs: ProgramCheck[];
}

interface ParityCheck {
  backend: string;
  underlying_os_confined: boolean;
  network_isolated: boolean;
  filesystem_confined: boolean;
  env_scrubbed: boolean;
  hooks_blocked: boolean;
  allow_unconfined_override?: boolean;
}

interface ParityVerdict {
  parity_ok: boolean;
  blockers: string[];
}

interface ParityResponse {
  tier?: unknown;
  check: ParityCheck;
  verdict: ParityVerdict;
  note?: string;
}

const isParityResponse = (value: unknown): value is ParityResponse => {
  if (!value || typeof value !== 'object') return false;
  const v = value as Record<string, unknown>;
  const check = v.check;
  const verdict = v.verdict;
  if (!check || typeof check !== 'object') return false;
  if (!verdict || typeof verdict !== 'object') return false;
  const c = check as Record<string, unknown>;
  const vd = verdict as Record<string, unknown>;
  return (
    typeof vd.parity_ok === 'boolean' &&
    Array.isArray(vd.blockers) &&
    vd.blockers.every((b) => typeof b === 'string') &&
    typeof c.backend === 'string' &&
    typeof c.underlying_os_confined === 'boolean' &&
    typeof c.network_isolated === 'boolean' &&
    typeof c.filesystem_confined === 'boolean' &&
    typeof c.env_scrubbed === 'boolean' &&
    typeof c.hooks_blocked === 'boolean' &&
    (v.note === undefined || typeof v.note === 'string')
  );
};

const BACKEND_LABEL: Record<string, string> = {
  WindowsAppContainer: 'Windows AppContainer',
  LinuxBubblewrap: 'Linux bubblewrap',
  MacosSeatbelt: 'macOS Seatbelt',
  SrtBridge: 'Sandbox runtime bridge',
  Unconfined: 'Unconfined (policy-only fallback)',
};

const BLOCKER_LABEL: Record<string, string> = {
  NoOsConfinement: 'No OS-level confinement is active',
  UnconfinedOverrideRefused: 'Unconfined override is refused',
  SrtMissingOsHost: 'Sandbox runtime bridge has no OS-confined host',
  NetworkNotIsolated: 'Network access is not isolated',
  FilesystemNotConfined: 'Filesystem access is not confined',
  EnvNotScrubbed: 'Environment variables are not scrubbed',
  HooksNotBlocked: 'Git hooks are not blocked',
};

// The gateway's sentences about what the owner can do. Anything missing or
// not text is left out.
const whatToDo = (list: unknown): string[] =>
  Array.isArray(list) ? list.filter((s): s is string => typeof s === 'string' && s !== '') : [];

const stateText = (d: DeviceState) => {
  if (d.state === 'works') return 'Works';
  if (d.state === 'denied') return `Denied (Windows error ${d.code})`;
  return d.code ? `Could not check (Windows error ${d.code})` : 'Could not check';
};

const PROGRAM_TEXT: Record<string, string> = {
  works: 'Starts in the sandbox',
  cannot_start: 'Cannot start in the sandbox',
  not_found: 'Not found',
  not_run: 'Not started',
  could_not_check: 'Could not check',
};

export function SandboxHealthCard() {
  const [report, setReport] = useState<DeviceReport | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [parity, setParity] = useState<ParityResponse | null>(null);
  const [parityError, setParityError] = useState<string | null>(null);
  const paritySeqRef = useRef(0);

  const loadParity = async () => {
    const seq = ++paritySeqRef.current;
    setParityError(null);
    try {
      const res = await fetch('/api/sandbox/parity');
      if (seq !== paritySeqRef.current) return;
      if (!res.ok) {
        setParity(null);
        setParityError(`Confinement parity check is unavailable (error ${res.status}).`);
        return;
      }
      const data: unknown = await res.json();
      if (seq !== paritySeqRef.current) return;
      if (!isParityResponse(data)) {
        setParity(null);
        setParityError('Confinement parity check returned an unexpected response.');
        return;
      }
      setParity(data);
    } catch {
      if (seq !== paritySeqRef.current) return;
      setParity(null);
      setParityError('Could not load confinement parity check.');
    }
  };

  const load = async (again: boolean) => {
    setBusy(true);
    setError(null);
    try {
      const res = await fetch('/api/sandbox/device-check', { method: again ? 'POST' : 'GET' });
      if (!res.ok) {
        const body = await res.json().catch(() => null);
        setError(body?.error || `The sandbox check is not available (error ${res.status}).`);
        return;
      }
      setReport(await res.json());
    } catch (e) {
      setError(`Could not reach the gateway: ${String(e)}`);
    } finally {
      setBusy(false);
    }
  };

  const refresh = (again: boolean) => {
    void load(again);
    void loadParity();
  };

  useEffect(() => {
    refresh(false);
  }, []);

  return (
    <div className="card" style={{ marginBottom: 20 }}>
      <div className="card-header">
        <h3 className="card-title">Sandbox health</h3>
        {report?.applies && (
          <button className="btn sm" onClick={() => refresh(true)} disabled={busy}>
            {busy ? 'Checking…' : 'Check again'}
          </button>
        )}
      </div>
      {error && (
        <p role="alert" style={{ margin: 0, fontSize: 13 }}>
          {error}
        </p>
      )}
      {report && (
        <>
          <p style={{ margin: '0 0 8px', fontSize: 13 }}>{report.message}</p>
          {whatToDo(report.what_to_do).map((step) => (
            <p key={step} style={{ margin: '0 0 8px', fontSize: 13 }}>
              {step}
            </p>
          ))}
          {report.devices && (
            <ul style={{ margin: 0, paddingLeft: 18, fontSize: 13 }}>
              <li>NUL device (where programs discard output): {stateText(report.devices.nul)}</li>
              <li>Mount point manager (finds drive letters): {stateText(report.devices.mount_point_manager)}</li>
            </ul>
          )}
          {report.programs.length > 0 && (
            <ul style={{ margin: '8px 0 0', paddingLeft: 18, fontSize: 13 }}>
              {report.programs.map((p) => (
                <li key={p.name} style={{ overflowWrap: 'anywhere' }}>
                  <span className="mono">{p.name}</span>: {PROGRAM_TEXT[p.state] ?? p.state}
                  {p.detail && <span style={{ color: 'var(--text-secondary)' }}> ({p.detail})</span>}
                </li>
              ))}
            </ul>
          )}
        </>
      )}
      {(parity || parityError) && (
        <div style={{ marginTop: 12, paddingTop: 10, borderTop: '1px solid var(--border)' }}>
          <h4 style={{ margin: '0 0 6px', fontSize: 13, fontWeight: 600 }}>Confinement parity</h4>
          {parityError && (
            <p style={{ margin: '0 0 6px', fontSize: 12, color: 'var(--text-secondary)' }}>
              {parityError}
            </p>
          )}
          {parity && (
            <>
              <p style={{ margin: '0 0 6px', fontSize: 13 }}>
                Active backend: {BACKEND_LABEL[parity.check.backend] ?? parity.check.backend}
                {' — '}
                {parity.verdict.parity_ok ? 'Parity satisfied' : 'Parity gaps detected'}
              </p>
              <ul style={{ margin: 0, paddingLeft: 18, fontSize: 13 }}>
                <li>OS confinement: {parity.check.underlying_os_confined ? 'Active' : 'Not active'}</li>
                <li>Network isolated: {parity.check.network_isolated ? 'Yes' : 'No'}</li>
                <li>Filesystem confined: {parity.check.filesystem_confined ? 'Yes' : 'No'}</li>
                <li>Environment scrubbed: {parity.check.env_scrubbed ? 'Yes' : 'No'}</li>
                <li>Git hooks blocked: {parity.check.hooks_blocked ? 'Yes' : 'No'}</li>
              </ul>
              {parity.verdict.blockers.length > 0 && (
                <ul style={{ margin: '6px 0 0', paddingLeft: 18, fontSize: 13 }}>
                  {parity.verdict.blockers.map((blocker) => (
                    <li key={String(blocker)}>{BLOCKER_LABEL[String(blocker)] ?? String(blocker)}</li>
                  ))}
                </ul>
              )}
              {typeof parity.note === 'string' && parity.note !== '' && (
                <p style={{ margin: '6px 0 0', fontSize: 12, color: 'var(--text-secondary)' }}>
                  {parity.note}
                </p>
              )}
            </>
          )}
        </div>
      )}
    </div>
  );
}
