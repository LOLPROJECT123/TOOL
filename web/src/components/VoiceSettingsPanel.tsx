import React, { useRef, useState } from 'react';
import { lists, readNote, useRead } from './readOrSay';

interface VoiceProvider {
  id: string;
  display_name: string;
  role: 'stt' | 'tts';
  license: string;
  installed: boolean;
  offline_capable: boolean;
  notes: string;
}

interface VoiceSettings {
  enabled: boolean;
  stt_provider_id: string;
  tts_provider_id: string;
  offline_only: boolean;
}

type LicenseStatus = 'allowed' | 'restricted' | 'unknown';

interface VoiceGateVerdict {
  id: string;
  display_name?: string;
  role?: 'stt' | 'tts';
  license?: string;
  installed?: boolean;
  offline_capable?: boolean;
  allowed: boolean;
  license_status: LicenseStatus;
  blockers: string[];
  flags_unchecked?: boolean;
}

interface VoiceGateReport {
  enabled: boolean;
  offline_only: boolean;
  local_only_lock: boolean;
  verdicts: VoiceGateVerdict[];
}

const BLOCKER_LABELS: Record<string, string> = {
  voice_disabled: 'Voice turned off',
  not_installed: 'Not installed',
  wrong_selection: 'Not selected',
  offline_required: 'Offline required',
  license_unknown: 'Unknown license',
  license_restricted: 'Restricted license',
  proprietary_blocked: 'Proprietary blocked',
};

function isLicenseStatus(value: unknown): value is LicenseStatus {
  return value === 'allowed' || value === 'restricted' || value === 'unknown';
}

function isVoiceGateReport(body: unknown): boolean {
  if (!body || typeof body !== 'object') return false;
  const b = body as Record<string, unknown>;
  if (
    typeof b.enabled !== 'boolean' ||
    typeof b.offline_only !== 'boolean' ||
    typeof b.local_only_lock !== 'boolean' ||
    !Array.isArray(b.verdicts)
  ) {
    return false;
  }
  return b.verdicts.every((item) => {
    if (!item || typeof item !== 'object') return false;
    const v = item as Record<string, unknown>;
    return (
      typeof v.id === 'string' &&
      (v.display_name === undefined || typeof v.display_name === 'string') &&
      (v.license === undefined || typeof v.license === 'string') &&
      (v.flags_unchecked === undefined || typeof v.flags_unchecked === 'boolean') &&
      isLicenseStatus(v.license_status) &&
      typeof v.allowed === 'boolean' &&
      Array.isArray(v.blockers) &&
      v.blockers.every((blocker) => typeof blocker === 'string')
    );
  });
}

function blockerLabel(code: string): string {
  return BLOCKER_LABELS[code] ?? code.replace(/_/g, ' ');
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

export const VoiceSettingsPanel: React.FC = () => {
  const voice = useRead<{ providers: VoiceProvider[]; settings: VoiceSettings }>(
    '/api/voice/providers',
    (b) => lists(b, 'providers') && typeof (b as { settings?: VoiceSettings }).settings?.enabled === 'boolean',
  );
  const gate = useRead<VoiceGateReport>('/api/voice/gate', isVoiceGateReport);
  const providers = voice.data?.providers ?? [];
  // What was picked here since the read. Until the settings are read they are
  // not known, and nothing can be saved from made-up ones.
  const [edited, setSettings] = useState<VoiceSettings | null>(null);
  // Set while a save that was not answered is checked against the gateway.
  const [unsure, setUnsure] = useState(false);
  const settings = voice.problem || unsure ? null : (edited ?? voice.data?.settings ?? null);
  const [demoResult, setDemoResult] = useState<string>('');
  const [error, setError] = useState<string>('');
  const [busy, setBusy] = useState(false);
  const saveSeq = useRef(0);

  const save = async (change: Partial<VoiceSettings>) => {
    if (!settings) return;
    const mine = ++saveSeq.current;
    const prev = edited;
    const next = { ...settings, ...change };
    setSettings(next);
    setError('');
    try {
      const res = await fetch('/api/voice/settings', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(next),
      });
      if (mine !== saveSeq.current) return;
      if (!res.ok) {
        const msg = await errorText(res);
        if (mine !== saveSeq.current) return;
        setSettings(prev);
        setError(`Settings not saved: ${msg}`);
      } else {
        void gate.again();
      }
    } catch (e) {
      if (mine !== saveSeq.current) return;
      // It may have been saved: neither the old nor the new is shown until read.
      setUnsure(true);
      setError(`Could not confirm that the settings were saved: check them. ${e instanceof Error ? e.message : String(e)}`);
      setSettings(null);
      await Promise.all([voice.again(), gate.again()]);
      if (mine === saveSeq.current) setUnsure(false);
    }
  };

  const runDemo = async () => {
    setBusy(true);
    setError('');
    setDemoResult('');
    try {
      const res = await fetch('/api/voice/demo', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ text: 'Offline local voice pipeline check' }),
      });
      if (!res.ok) {
        setError(`Voice test failed: ${await errorText(res)}`);
        return;
      }
      const d = await res.json();
      setDemoResult(
        `Saved ${d.output_path}: ${d.bytes_synthesized} bytes in ${d.latency_ms} ms (${d.metric_source})`,
      );
    } catch (e) {
      setError(`Voice test failed: ${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setBusy(false);
    }
  };

  const label = (p: VoiceProvider) =>
    `${p.display_name} (${p.license})${p.installed ? '' : ' — not installed'}`;

  return (
    <div className="card" style={{ marginBottom: 16 }}>
      <h3 className="card-title">Voice</h3>
      <p className="muted">
        Speech-to-text and text-to-speech run on this computer. Off until you turn it on. Test
        clips are saved as new .wav files in your workspace.
      </p>
      <div className="control-group" style={{ gap: 10, flexWrap: 'wrap', marginTop: 8 }}>
        <label style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
          <input
            type="checkbox"
            checked={settings?.enabled ?? false}
            disabled={!settings}
            onChange={(e) => save({ enabled: e.target.checked })}
          />
          Turn on voice{settings ? '' : ' (not known whether it is on)'}
        </label>
        <select
          className="select-pill"
          aria-label="Speech-to-text provider"
          value={settings?.stt_provider_id ?? ''}
          disabled={!settings}
          onChange={(e) => save({ stt_provider_id: e.target.value })}
        >
          {providers
            .filter((p) => p.role === 'stt')
            .map((p) => (
              <option key={p.id} value={p.id}>
                {label(p)}
              </option>
            ))}
        </select>
        <select
          className="select-pill"
          aria-label="Text-to-speech provider"
          value={settings?.tts_provider_id ?? ''}
          disabled={!settings}
          onChange={(e) => save({ tts_provider_id: e.target.value })}
        >
          {providers
            .filter((p) => p.role === 'tts')
            .map((p) => (
              <option key={p.id} value={p.id}>
                {label(p)}
              </option>
            ))}
        </select>
        <button
          className="btn-secondary"
          onClick={runDemo}
          disabled={busy || !settings?.enabled}
          title={settings?.enabled ? '' : 'Turn on voice first'}
        >
          {busy ? 'Testing…' : 'Test voice'}
        </button>
      </div>
      {readNote([['the voice settings', voice], ['the voice gate', gate]])}
      {!unsure && !gate.reading && gate.data && !gate.problem && gate.data.verdicts.length > 0 && (
        <ul style={{ marginTop: 8, paddingLeft: 18, fontSize: 12 }}>
          {gate.data.verdicts.map((v) => {
            const name = v.display_name || v.id;
            const reasons = v.blockers.map(blockerLabel).join(', ');
            return (
              <li key={v.id} style={{ marginTop: 2 }}>
                <strong>{name}</strong> — Licence as listed by TOOL, not checked: {v.license || 'unknown'}.
                {reasons && ` ${reasons}.`}
                {v.flags_unchecked && ' Command flags not checked against a real install.'}
              </li>
            );
          })}
        </ul>
      )}
      {error && (
        <p role="alert" style={{ marginTop: 8, fontSize: 12, color: 'var(--danger, #c0392b)' }}>
          {error}
        </p>
      )}
      {demoResult && (
        <p style={{ marginTop: 8, fontSize: 12 }}>
          <strong>{demoResult}</strong>
        </p>
      )}
    </div>
  );
};
