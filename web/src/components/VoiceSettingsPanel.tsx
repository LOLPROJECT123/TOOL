import React, { useState } from 'react';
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

  const save = async (change: Partial<VoiceSettings>) => {
    if (!settings) return;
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
      if (!res.ok) {
        setSettings(prev);
        setError(`Settings not saved: ${await errorText(res)}`);
      }
    } catch (e) {
      // It may have been saved: neither the old nor the new is shown until read.
      setUnsure(true);
      setError(`Could not confirm that the settings were saved: check them. ${e instanceof Error ? e.message : String(e)}`);
      setSettings(null);
      await voice.again();
      setUnsure(false);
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
      {readNote([['the voice settings', voice]])}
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
