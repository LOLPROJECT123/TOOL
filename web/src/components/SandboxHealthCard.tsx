import { useEffect, useState } from 'react';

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

  useEffect(() => {
    load(false);
  }, []);

  return (
    <div className="card" style={{ marginBottom: 20 }}>
      <div className="card-header">
        <h3 className="card-title">Sandbox health</h3>
        {report?.applies && (
          <button className="btn sm" onClick={() => load(true)} disabled={busy}>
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
    </div>
  );
}
