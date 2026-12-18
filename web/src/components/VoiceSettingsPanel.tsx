import React, { useEffect, useState } from 'react';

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

export const VoiceSettingsPanel: React.FC = () => {
  const [providers, setProviders] = useState<VoiceProvider[]>([]);
  const [settings, setSettings] = useState<VoiceSettings>({
    enabled: false,
    stt_provider_id: 'whisper_cpp',
    tts_provider_id: 'phonon_tts',
    offline_only: true,
  });
  const [demoResult, setDemoResult] = useState<string>('');

  useEffect(() => {
    fetch('/api/voice/providers')
      .then((r) => (r.ok ? r.json() : null))
      .then((d) => {
        if (d) {
          setProviders(d.providers ?? []);
          if (d.settings) setSettings(d.settings);
        }
      })
      .catch(() => {});
  }, []);

  const save = async (next: VoiceSettings) => {
    setSettings(next);
    await fetch('/api/voice/settings', {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(next),
    }).catch(() => {});
  };

  const runDemo = async () => {
    const res = await fetch('/api/voice/demo', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ text: 'Offline local voice pipeline check', sample_rate_hz: 16000 }),
    });
    if (res.ok) {
      const d = await res.json();
      setDemoResult(
        `Offline WAV demo: ${d.bytes_synthesized} bytes in ${d.latency_ms} ms (${d.metric_source})`,
      );
    }
  };

  return (
    <div className="card" style={{ marginBottom: 16 }}>
      <h3 className="card-title">Settings → Voice (Local Whisper STT + Phonon/Supertonic TTS)</h3>
      <p className="muted">100% offline-first voice pipeline. Permissive licenses only.</p>
      <div className="control-group" style={{ gap: 10, flexWrap: 'wrap', marginTop: 8 }}>
        <label style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
          <input
            type="checkbox"
            checked={settings.enabled}
            onChange={(e) => save({ ...settings, enabled: e.target.checked })}
          />
          Enable Local Voice
        </label>
        <select
          className="select-pill"
          aria-label="STT provider"
          value={settings.stt_provider_id}
          onChange={(e) => save({ ...settings, stt_provider_id: e.target.value })}
        >
          {providers
            .filter((p) => p.role === 'stt')
            .map((p) => (
              <option key={p.id} value={p.id}>
                {p.display_name} ({p.license})
              </option>
            ))}
        </select>
        <select
          className="select-pill"
          aria-label="TTS provider"
          value={settings.tts_provider_id}
          onChange={(e) => save({ ...settings, tts_provider_id: e.target.value })}
        >
          {providers
            .filter((p) => p.role === 'tts')
            .map((p) => (
              <option key={p.id} value={p.id}>
                {p.display_name} ({p.license})
              </option>
            ))}
        </select>
        <button className="btn-secondary" onClick={runDemo}>
          Run Offline Voice Demo
        </button>
      </div>
      {demoResult && (
        <p style={{ marginTop: 8, fontSize: 12 }}>
          <strong>{demoResult}</strong>
        </p>
      )}
    </div>
  );
};
