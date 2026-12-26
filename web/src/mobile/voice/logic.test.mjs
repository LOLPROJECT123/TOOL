import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  DEFAULT_DEMO_TEXT,
  SAVED_SETTINGS_MESSAGE,
  TTS_MAX_CHARS,
  buildDemoRequest,
  buildSttRequest,
  buildTtsRequest,
  canSaveSettings,
  formatBytes,
  formatLatency,
  isOfflineOnlyLocked,
  isUnknownSelectedEngine,
  mergeRefreshedDraft,
  offlineOnlyDisplayValue,
  parseLocalOnlyStatus,
  parseProviderInfo,
  parseProvidersResponse,
  parseSttResult,
  parseTtsResult,
  parseVoiceSettings,
  prepareSettingsForSave,
  providerStatusText,
  roleLabel,
  selectedEngineStatus,
  settingsSaveErrorText,
  shouldApplyLoadedSettings,
} from './logic.ts';

const whisperMissing = {
  id: 'whisper_cpp',
  display_name: 'Whisper.cpp',
  role: 'stt',
  license: 'MIT',
  binary_name: 'whisper-cli',
  offline_capable: true,
  installed: false,
  notes: 'Local speech to text.',
};

const phononMissing = {
  id: 'phonon_tts',
  display_name: 'Phonon',
  role: 'tts',
  license: 'MIT',
  binary_name: 'phonon',
  offline_capable: true,
  installed: false,
  notes: 'Local neural voice.',
};

const sapiInstalled = {
  id: 'windows_sapi_offline',
  display_name: 'Windows Offline SAPI',
  role: 'tts',
  license: 'OS-Builtin',
  binary_name: 'powershell',
  offline_capable: true,
  installed: true,
  notes: 'Built-in Windows speech.',
};

const sampleSettings = {
  enabled: false,
  stt_provider_id: 'whisper_cpp',
  tts_provider_id: 'phonon_tts',
  offline_only: true,
};

describe('voice settings & provider normalization', () => {
  it('parses valid settings and rejects malformed payloads', () => {
    assert.deepEqual(parseVoiceSettings(sampleSettings), sampleSettings);
    assert.equal(parseVoiceSettings(null), null);
    assert.equal(parseVoiceSettings({ enabled: 'yes' }), null);
    assert.equal(parseVoiceSettings({ ...sampleSettings, stt_provider_id: '' }), null);
    assert.equal(parseVoiceSettings({ ...sampleSettings, offline_only: 1 }), null);
  });

  it('parses valid provider info and rejects invalid roles or missing fields', () => {
    assert.deepEqual(parseProviderInfo(whisperMissing), whisperMissing);
    assert.equal(parseProviderInfo({ ...whisperMissing, role: 'cloud' }), null);
    assert.equal(parseProviderInfo({ ...whisperMissing, installed: 'true' }), null);
    assert.equal(parseProviderInfo([]), null);
  });

  it('parses full providers response and rejects partial corruption', () => {
    const parsed = parseProvidersResponse({
      providers: [whisperMissing, phononMissing, sapiInstalled],
      settings: sampleSettings,
    });
    assert.equal(parsed?.providers.length, 3);
    assert.equal(parsed?.settings.offline_only, true);
    assert.equal(
      parseProvidersResponse({ providers: [whisperMissing, { bad: true }], settings: sampleSettings }),
      null,
    );
    assert.equal(parseProvidersResponse({ providers: [], settings: null }), null);
  });

  it('uses plain-word role labels and installed status text', () => {
    assert.equal(providerStatusText(whisperMissing), 'Missing');
    assert.equal(providerStatusText(sapiInstalled), 'Installed');
    assert.equal(roleLabel('stt'), 'Speech to text');
    assert.equal(roleLabel('tts'), 'Text to speech');
  });

  it('validates settings engine selection against discovered providers', () => {
    const providers = [whisperMissing, phononMissing, sapiInstalled];
    assert.equal(canSaveSettings(sampleSettings, providers), null);
    assert.match(canSaveSettings({ ...sampleSettings, stt_provider_id: 'nope' }, providers) ?? '', /speech to text/i);
    assert.match(canSaveSettings({ ...sampleSettings, tts_provider_id: 'nope' }, providers) ?? '', /text to speech/i);
  });
});

describe('Local Only lock vs offline_only', () => {
  it('parses /api/settings/local-only strictly without guessing', () => {
    assert.equal(parseLocalOnlyStatus({ enabled: true }), true);
    assert.equal(parseLocalOnlyStatus({ enabled: false }), false);
    assert.equal(parseLocalOnlyStatus({ enabled: 'yes' }), null);
    assert.equal(parseLocalOnlyStatus(null), null);
  });

  it('locks offline_only on when Local Only is enabled', () => {
    assert.equal(isOfflineOnlyLocked(true), true);
    assert.equal(isOfflineOnlyLocked(false), false);
    // Not known counts as locked.
    assert.equal(isOfflineOnlyLocked(null), true);
    // What Airplane Mode asks for is not stored, and neither is a guess.
    const stored = { ...sampleSettings, offline_only: false };
    assert.equal(prepareSettingsForSave(stored, true, true).offline_only, false);
    assert.equal(prepareSettingsForSave(stored, null).offline_only, false);

    assert.equal(offlineOnlyDisplayValue(false, true), true);
    assert.equal(offlineOnlyDisplayValue(false, false), false);
    assert.equal(offlineOnlyDisplayValue(true, false), true);

    const unlocked = { ...sampleSettings, offline_only: false };
    assert.equal(prepareSettingsForSave(unlocked, true).offline_only, true);
    assert.equal(prepareSettingsForSave(unlocked, false).offline_only, false);
  });

  it('surfaces the gateway reason on 403 when saving voice settings', () => {
    assert.equal(
      settingsSaveErrorText(403, { error: 'Local Only mode requires offline_only=true for voice providers.' }, 'Save failed'),
      'Local Only mode requires offline_only=true for voice providers.',
    );
    assert.equal(settingsSaveErrorText(403, {}, 'Save failed'), 'This device may not do this.');
    assert.equal(settingsSaveErrorText(401, {}, 'Save failed'), 'Not signed in.');
    assert.match(SAVED_SETTINGS_MESSAGE, /until the gateway restarts/i);
  });
});

describe('selected engine installed/missing status', () => {
  const providers = [whisperMissing, phononMissing, sapiInstalled];

  it('ignores other installed engines and names the missing selected one', () => {
    // sapiInstalled IS installed, but phonon_tts is selected and missing.
    const tts = selectedEngineStatus(providers, sampleSettings, 'tts');
    assert.equal(tts?.installed, false);
    assert.equal(tts?.label, 'Missing');
    assert.match(tts?.detail ?? '', /Phonon is missing/);
    assert.match(tts?.detail ?? '', /Install phonon or pick an installed engine/i);

    const stt = selectedEngineStatus(providers, sampleSettings, 'stt');
    assert.equal(stt?.installed, false);
    assert.match(stt?.detail ?? '', /Whisper\.cpp is missing/);
    assert.match(stt?.detail ?? '', /Install whisper-cli/i);
  });

  it('reports Installed when the selected engine is installed', () => {
    const tts = selectedEngineStatus(providers, { ...sampleSettings, tts_provider_id: 'windows_sapi_offline' }, 'tts');
    assert.equal(tts?.installed, true);
    assert.equal(tts?.label, 'Installed');
    assert.equal(tts?.detail, null);
  });

  it('handles unknown selected engines honestly', () => {
    const missing = selectedEngineStatus(providers, { ...sampleSettings, tts_provider_id: 'custom_tts' }, 'tts');
    assert.equal(missing?.installed, null);
    assert.equal(missing?.label, 'Not found');
    assert.match(missing?.detail ?? '', /custom_tts/);
  });
});

describe('dirty settings draft preservation', () => {
  it('keeps the edited draft when a slow provider refresh finishes', () => {
    const edited = { ...sampleSettings, enabled: true, tts_provider_id: 'windows_sapi_offline' };
    const staleServer = { ...sampleSettings, enabled: false, tts_provider_id: 'phonon_tts' };

    assert.deepEqual(mergeRefreshedDraft(edited, staleServer, true), edited);
    assert.deepEqual(mergeRefreshedDraft(edited, staleServer, false), staleServer);
    assert.deepEqual(mergeRefreshedDraft(null, staleServer, true), staleServer);
  });

  it('ignores settings from reads started before a save started or succeeded', () => {
    // Initial read before any save (latestSettingsSeq = 0)
    assert.equal(shouldApplyLoadedSettings(1, 0), true);
    // Read started at seq 1, then save started at seq 2
    assert.equal(shouldApplyLoadedSettings(1, 2), false);
    // Save succeeded at seq 3; read started at seq 1 or seq 2 is still stale
    assert.equal(shouldApplyLoadedSettings(1, 3), false);
    assert.equal(shouldApplyLoadedSettings(2, 3), false);
    assert.equal(shouldApplyLoadedSettings(3, 3), false);
    // Fresh read started at seq 4 after save succeeded at seq 3
    assert.equal(shouldApplyLoadedSettings(4, 3), true);
  });
});

describe('unknown engine select option handling', () => {
  it('flags non-empty engine IDs missing from the role provider list', () => {
    const sttProviders = [whisperMissing];
    const ttsProviders = [sapiInstalled];

    assert.equal(isUnknownSelectedEngine('whisper_cpp', sttProviders), false);
    assert.equal(isUnknownSelectedEngine('custom_stt', sttProviders), true);
    assert.equal(isUnknownSelectedEngine('windows_sapi_offline', ttsProviders), false);
    assert.equal(isUnknownSelectedEngine('phonon_tts', ttsProviders), true);
    assert.equal(isUnknownSelectedEngine('', ttsProviders), false);
    assert.equal(isUnknownSelectedEngine('   ', ttsProviders), false);
  });
});

describe('gateway response parsing', () => {
  it('parses STT results and refuses to coerce unreadable latency to 0', () => {
    const ok = parseSttResult({
      provider_id: 'whisper_cpp',
      transcript: 'hello local world',
      latency_ms: 42.5,
      metric_source: 'measured',
    });
    assert.deepEqual(ok, {
      provider_id: 'whisper_cpp',
      transcript: 'hello local world',
      latency_ms: 42.5,
      metric_source: 'measured',
    });

    const badMetric = parseSttResult({
      provider_id: 'whisper_cpp',
      transcript: 'hi',
      latency_ms: 'fast',
    });
    assert.equal(badMetric?.latency_ms, null);
    assert.equal(badMetric?.metric_source, 'unreported');
    assert.equal(parseSttResult({ transcript: 'missing id' }), null);
  });

  it('parses TTS results and keeps unreadable byte counts as null', () => {
    const ok = parseTtsResult({
      ok: true,
      provider_id: 'windows_sapi_offline',
      output_path: 'voice_demo_123.wav',
      bytes_synthesized: 48200,
      latency_ms: 310.2,
      metric_source: 'measured',
      note: 'Offline speech WAV synthesized.',
    });
    assert.equal(ok?.bytes_synthesized, 48200);
    assert.equal(ok?.output_path, 'voice_demo_123.wav');

    const badBytes = parseTtsResult({
      ok: true,
      provider_id: 'phonon_tts',
      output_path: 'out.wav',
      bytes_synthesized: -5,
      latency_ms: Number.NaN,
    });
    assert.equal(badBytes?.bytes_synthesized, null);
    assert.equal(badBytes?.latency_ms, null);
    assert.equal(parseTtsResult({ ok: 'yes' }), null);
  });
});

describe('request builders & formatting', () => {
  it('builds STT request matching gateway VoiceSttReq', () => {
    assert.deepEqual(buildSttRequest('  clip.wav ', ' ggml-tiny.bin ', 'whisper_cpp'), {
      req: { wav_path: 'clip.wav', model_path: 'ggml-tiny.bin', provider_id: 'whisper_cpp' },
    });
    assert.ok('error' in buildSttRequest('', 'ggml-tiny.bin'));
    assert.ok('error' in buildSttRequest('clip.mp3', 'ggml-tiny.bin'));
    assert.ok('error' in buildSttRequest('clip.wav', ''));
  });

  it('builds TTS and Demo requests matching gateway limits', () => {
    assert.deepEqual(buildTtsRequest('Hello', 'speech.wav', 'phonon_tts'), {
      req: { text: 'Hello', output_path: 'speech.wav', provider_id: 'phonon_tts' },
    });
    assert.ok('error' in buildTtsRequest('', 'speech.wav'));
    assert.ok('error' in buildTtsRequest('Hello', 'speech.txt'));
    assert.ok('error' in buildTtsRequest('a'.repeat(TTS_MAX_CHARS + 1), 'speech.wav'));

    assert.deepEqual(buildDemoRequest(DEFAULT_DEMO_TEXT), {
      req: { text: DEFAULT_DEMO_TEXT },
    });
    assert.ok('error' in buildDemoRequest('   '));
  });

  it('formats latency and bytes without inventing zero', () => {
    assert.equal(formatLatency(null), 'Unreadable');
    assert.equal(formatLatency(Number.NaN), 'Unreadable');
    assert.equal(formatLatency(42.34), '42.3 ms');
    assert.equal(formatLatency(240.6), '241 ms');

    assert.equal(formatBytes(null), 'Unreadable');
    assert.equal(formatBytes(512), '512 B');
    assert.equal(formatBytes(2048), '2.0 KB');
    assert.equal(formatBytes(2 * 1024 * 1024), '2.00 MB');
  });
});
