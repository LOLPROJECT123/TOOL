import { useCallback, useEffect, useRef, useState } from 'react';
import type { ScreenProps } from '../shell/entries';
import { Icon } from '../shell/icons';
import { ICONS } from '../shell/iconPaths';
import { UNREACHABLE, getJson, messageOf, postJson } from '../shell/reach';
import { Sheet } from '../shell/Sheet';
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
} from './logic';
import type { VoiceProviderInfo, VoiceSettings, VoiceSttResult, VoiceTtsResult } from './logic';
import { AIRPLANE_BADGE, TREATED_AS_ON, airplaneHolds } from '../../components/airplane';
import { onShownAgain } from '../../components/shownAgain';
import './voice.css';

const MIC_PATH = 'M12 3a3 3 0 0 0-3 3v6a3 3 0 0 0 6 0V6a3 3 0 0 0-3-3ZM6 11a6 6 0 0 0 12 0M12 17v4M8 21h8';

export default function VoiceScreen(_props: ScreenProps) {
  const [providers, setProviders] = useState<VoiceProviderInfo[]>([]);
  const [settings, setSettings] = useState<VoiceSettings | null>(null);
  const [localOnly, setLocalOnly] = useState<boolean | null>(null);
  const [localOnlyError, setLocalOnlyError] = useState<string | null>(null);
  // Airplane Mode is what holds: offline voices only, and it is named.
  const [airplane, setAirplane] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [sheetOpen, setSheetOpen] = useState(false);

  // Settings editor draft inside Sheet (dirty tracking prevents refresh overwrites)
  const [draft, setDraft] = useState<VoiceSettings | null>(null);
  const [draftDirty, setDraftDirty] = useState(false);
  const draftDirtyRef = useRef(false);
  const [savingSettings, setSavingSettings] = useState(false);
  const [settingsMsg, setSettingsMsg] = useState<string | null>(null);
  const [settingsErr, setSettingsErr] = useState<string | null>(null);

  // Monotonic guards for concurrent loads and settings saves
  const mountedRef = useRef(true);
  const loadSeqRef = useRef(0);
  const localOnlySeqRef = useRef(0);
  const eventSeqRef = useRef(0);
  const settingsSeqRef = useRef(0);

  // Workspace Speech to text form
  const [wavPath, setWavPath] = useState('');
  const [modelPath, setModelPath] = useState('');
  const [transcribing, setTranscribing] = useState(false);
  const [sttResult, setSttResult] = useState<VoiceSttResult | null>(null);
  const [sttError, setSttError] = useState<string | null>(null);
  const [copyStatus, setCopyStatus] = useState<string | null>(null);
  const [copyError, setCopyError] = useState<string | null>(null);

  // Workspace Text to speech & pipeline check form
  const [ttsText, setTtsText] = useState('');
  const [ttsOutputPath, setTtsOutputPath] = useState('');
  const [makingFile, setMakingFile] = useState(false);
  const [ttsResult, setTtsResult] = useState<VoiceTtsResult | null>(null);
  const [ttsError, setTtsError] = useState<string | null>(null);

  const updateDraftDirty = useCallback((dirty: boolean) => {
    draftDirtyRef.current = dirty;
    setDraftDirty(dirty);
  }, []);

  const editDraft = useCallback(
    (patch: Partial<VoiceSettings>) => {
      updateDraftDirty(true);
      setSettingsMsg(null);
      setSettingsErr(null);
      setDraft((prev) => (prev ? { ...prev, ...patch } : prev));
    },
    [updateDraftDirty],
  );

  const refreshLocalOnly = useCallback(async () => {
    const seq = ++localOnlySeqRef.current;
    try {
      const value = await getJson<unknown>('/api/settings/local-only', 'Could not read Local Only setting');
      if (!mountedRef.current || seq !== localOnlySeqRef.current) return;
      const parsedLocalOnly = parseLocalOnlyStatus(value);
      setAirplane(airplaneHolds(value));
      if (parsedLocalOnly === null) {
        setLocalOnly(null);
        setLocalOnlyError('Could not read the Local Only setting.');
      } else {
        setLocalOnly(parsedLocalOnly);
        setLocalOnlyError(null);
      }
    } catch (e) {
      if (!mountedRef.current || seq !== localOnlySeqRef.current) return;
      setLocalOnly(null);
      setLocalOnlyError(messageOf(e, 'Could not read the Local Only setting.'));
    }
  }, []);

  // Shown again: what was read before being away is not current.
  useEffect(
    () =>
      onShownAgain(() => {
        setLocalOnly(null);
        setAirplane(false);
        setLocalOnlyError(null);
        void refreshLocalOnly();
      }),
    [refreshLocalOnly],
  );

  const fetchVoiceStatus = useCallback(async () => {
    const readSeq = ++loadSeqRef.current;
    const readEventSeq = ++eventSeqRef.current;
    const readLocalOnlySeq = ++localOnlySeqRef.current;
    // The stored settings this read found, if it found them.
    let found: VoiceSettings | null = null;

    try {
      const [providersRes, localOnlyRes] = await Promise.allSettled([
        getJson<unknown>('/api/voice/providers', 'Could not read voice engines'),
        getJson<unknown>('/api/settings/local-only', 'Could not read Local Only setting'),
      ]);

      if (!mountedRef.current || readSeq !== loadSeqRef.current) return;

      if (providersRes.status === 'fulfilled') {
        const parsed = parseProvidersResponse(providersRes.value);
        if (!parsed) {
          setLoadError('The gateway returned an unreadable list of voice engines.');
        } else {
          setLoadError(null);
          setProviders(parsed.providers);
          found = parsed.settings;
          if (shouldApplyLoadedSettings(readEventSeq, settingsSeqRef.current)) {
            setSettings(parsed.settings);
            setDraft((prev) => mergeRefreshedDraft(prev, parsed.settings, draftDirtyRef.current));
          }
        }
      } else {
        setLoadError(messageOf(providersRes.reason, 'Could not read voice engines.'));
      }

      if (readLocalOnlySeq === localOnlySeqRef.current) {
        if (localOnlyRes.status === 'fulfilled') {
          const parsedLocalOnly = parseLocalOnlyStatus(localOnlyRes.value);
          setAirplane(airplaneHolds(localOnlyRes.value));
          if (parsedLocalOnly === null) {
            setLocalOnly(null);
            setLocalOnlyError('Could not read the Local Only setting.');
          } else {
            setLocalOnly(parsedLocalOnly);
            setLocalOnlyError(null);
          }
        } else {
          setLocalOnly(null);
          setLocalOnlyError(messageOf(localOnlyRes.reason, 'Could not read the Local Only setting.'));
        }
      }
    } finally {
      if (mountedRef.current && readSeq === loadSeqRef.current) {
        setLoading(false);
      }
    }
    return found;
  }, []);

  const loadVoiceStatus = useCallback(async () => {
    setLoading(true);
    setLoadError(null);
    setLocalOnlyError(null);
    return fetchVoiceStatus();
  }, [fetchVoiceStatus]);

  useEffect(() => {
    let cancelled = false;
    mountedRef.current = true;
    void Promise.resolve().then(() => {
      if (cancelled || !mountedRef.current) return;
      void fetchVoiceStatus();
    });
    return () => {
      cancelled = true;
      mountedRef.current = false;
      loadSeqRef.current += 1;
      localOnlySeqRef.current += 1;
    };
  }, [fetchVoiceStatus]);

  const handleTranscribeFile = useCallback(async () => {
    setSttError(null);
    setSttResult(null);
    setCopyStatus(null);
    setCopyError(null);
    const built = buildSttRequest(wavPath, modelPath, settings?.stt_provider_id);
    if ('error' in built) {
      setSttError(built.error);
      return;
    }
    setTranscribing(true);
    try {
      const raw = await getJson<unknown>('/api/voice/stt', 'Could not transcribe audio', postJson(built.req));
      if (!mountedRef.current) return;
      const parsed = parseSttResult(raw);
      if (!parsed) {
        setSttError('The gateway returned an unreadable transcript result.');
        return;
      }
      setSttResult(parsed);
    } catch (e) {
      if (!mountedRef.current) return;
      setSttError(messageOf(e, 'Could not transcribe audio.'));
    } finally {
      if (mountedRef.current) setTranscribing(false);
    }
  }, [modelPath, settings?.stt_provider_id, wavPath]);

  const handleCopyTranscript = useCallback(async () => {
    if (!sttResult?.transcript) return;
    setCopyStatus(null);
    setCopyError(null);
    if (typeof navigator === 'undefined' || !navigator.clipboard?.writeText) {
      setCopyError('Could not copy the transcript on this device.');
      return;
    }
    try {
      await navigator.clipboard.writeText(sttResult.transcript);
      if (!mountedRef.current) return;
      setCopyStatus('Copied.');
    } catch {
      if (!mountedRef.current) return;
      setCopyError('Could not copy the transcript.');
    }
  }, [sttResult]);

  const handleMakeAudioFile = useCallback(async () => {
    setTtsError(null);
    setTtsResult(null);
    const useExplicitPath = ttsOutputPath.trim().length > 0;
    const built = useExplicitPath
      ? buildTtsRequest(ttsText, ttsOutputPath, settings?.tts_provider_id)
      : buildDemoRequest(ttsText, settings?.tts_provider_id);
    if ('error' in built) {
      setTtsError(built.error);
      return;
    }
    setMakingFile(true);
    try {
      const endpoint = useExplicitPath ? '/api/voice/tts' : '/api/voice/demo';
      const raw = await getJson<unknown>(endpoint, 'Could not make the audio file', postJson(built.req));
      if (!mountedRef.current) return;
      const parsed = parseTtsResult(raw);
      if (!parsed) {
        setTtsError('The gateway returned an unreadable audio file result.');
        return;
      }
      setTtsResult(parsed);
    } catch (e) {
      if (!mountedRef.current) return;
      setTtsError(messageOf(e, 'Could not make the audio file.'));
    } finally {
      if (mountedRef.current) setMakingFile(false);
    }
  }, [settings?.tts_provider_id, ttsOutputPath, ttsText]);

  const handlePipelineCheck = useCallback(async () => {
    setTtsError(null);
    setTtsResult(null);
    const built = buildDemoRequest(ttsText.trim() || DEFAULT_DEMO_TEXT, settings?.tts_provider_id);
    if ('error' in built) {
      setTtsError(built.error);
      return;
    }
    setMakingFile(true);
    try {
      const raw = await getJson<unknown>('/api/voice/demo', 'Local voice check failed', postJson(built.req));
      if (!mountedRef.current) return;
      const parsed = parseTtsResult(raw);
      if (!parsed) {
        setTtsError('The gateway returned an unreadable check response.');
        return;
      }
      setTtsResult(parsed);
    } catch (e) {
      if (!mountedRef.current) return;
      setTtsError(messageOf(e, 'Local voice check failed.'));
    } finally {
      if (mountedRef.current) setMakingFile(false);
    }
  }, [settings?.tts_provider_id, ttsText]);

  const handleOpenSettings = useCallback(() => {
    setSettingsErr(null);
    setSettingsMsg(null);
    if (!draftDirtyRef.current) {
      setDraft(settings);
    }
    setSheetOpen(true);
    void loadVoiceStatus();
  }, [loadVoiceStatus, settings]);

  const handleSaveSettings = useCallback(async () => {
    if (!draft) return;
    setSettingsErr(null);
    setSettingsMsg(null);
    const payload = prepareSettingsForSave(draft, localOnly, airplane);
    const invalid = canSaveSettings(payload, providers);
    if (invalid) {
      setSettingsErr(invalid);
      return;
    }
    settingsSeqRef.current = ++eventSeqRef.current;
    setSavingSettings(true);
    // The answer was lost or unreadable: it may have been saved, so read again.
    const unconfirmed = async (why: string) => {
      setSettingsErr(`${why} Could not confirm that the settings were saved: check them.`);
      const stored = await loadVoiceStatus();
      if (!mountedRef.current || !stored) return;
      const same = (Object.keys(payload) as (keyof typeof payload)[]).every((k) => stored[k] === payload[k]);
      if (!same) {
        setSettingsErr(`${why} The stored settings differ from what you chose: check them and save again, or press Reset changes to keep what is stored.`);
        return;
      }
      setSettingsErr(null);
      setDraft(stored);
      updateDraftDirty(false);
      setSettingsMsg(SAVED_SETTINGS_MESSAGE);
    };
    try {
      let res: Response;
      try {
        res = await fetch('/api/voice/settings', postJson(payload, 'PUT'));
      } catch {
        if (!mountedRef.current) return;
        await unconfirmed(UNREACHABLE);
        return;
      }
      if (!mountedRef.current) return;
      const raw = await res.json().catch(() => null);
      if (!mountedRef.current) return;
      if (!res.ok) {
        setSettingsErr(settingsSaveErrorText(res.status, raw, 'Could not save voice settings'));
        if (res.status === 403) {
          void refreshLocalOnly();
        }
        return;
      }
      const saved = parseVoiceSettings(raw);
      if (!saved) {
        await unconfirmed('The gateway returned unreadable voice settings.');
        return;
      }
      settingsSeqRef.current = ++eventSeqRef.current;
      setSettings(saved);
      setDraft(saved);
      updateDraftDirty(false);
      setSettingsMsg(SAVED_SETTINGS_MESSAGE);
    } finally {
      if (mountedRef.current) setSavingSettings(false);
    }
  }, [draft, localOnly, airplane, providers, loadVoiceStatus, refreshLocalOnly, updateDraftDirty]);

  const handleResetDraft = useCallback(() => {
    setDraft(settings);
    updateDraftDirty(false);
    setSettingsErr(null);
    setSettingsMsg(null);
  }, [settings, updateDraftDirty]);

  const selectedStt = selectedEngineStatus(providers, settings, 'stt');
  const selectedTts = selectedEngineStatus(providers, settings, 'tts');
  const sttProviders = providers.filter((p) => p.role === 'stt');
  const ttsProviders = providers.filter((p) => p.role === 'tts');
  const offlineLocked = isOfflineOnlyLocked(localOnly);

  return (
    <div className="m-voice">
      <div className="m-voice-top">
        <div className="m-voice-badges">
          <span className="m-voice-badge" data-tone={localOnly === true ? 'ok' : undefined}>
            {localOnly === true && airplane
              ? AIRPLANE_BADGE
              : localOnly === true
              ? 'Local Only lock on'
              : localOnly === false
                ? 'Local Only lock off'
                : `Local Only lock: ${TREATED_AS_ON}`}
          </span>
          {settings && !settings.enabled && (
            <span className="m-voice-badge" data-tone="warn">Voice off</span>
          )}
          {!loading && selectedStt && (
            <span className="m-voice-badge" data-tone={selectedStt.installed ? 'ok' : 'warn'}>
              Speech to text: {selectedStt.label}
            </span>
          )}
          {!loading && selectedTts && (
            <span className="m-voice-badge" data-tone={selectedTts.installed ? 'ok' : 'warn'}>
              Text to speech: {selectedTts.label}
            </span>
          )}
        </div>
        <button type="button" className="m-pill" onClick={handleOpenSettings}>
          <Icon path={ICONS.sliders} size={18} />
          <span>Settings</span>
        </button>
      </div>

      {loadError && (
        <div className="m-strip" role="alert">
          <span className="m-problem">{loadError}</span>
          <button type="button" className="m-text-button" onClick={() => void loadVoiceStatus()}>
            Retry
          </button>
        </div>
      )}

      {localOnlyError && (
        <div className="m-strip" role="alert">
          <span className="m-problem">{localOnlyError}</span>
          <button type="button" className="m-text-button" onClick={() => void loadVoiceStatus()}>
            Retry
          </button>
        </div>
      )}

      {settings && !settings.enabled && (
        <div className="m-strip" role="status">
          <span>Voice is turned off in Settings.</span>
          <button type="button" className="m-text-button" onClick={handleOpenSettings}>
            Turn on
          </button>
        </div>
      )}

      <section className="m-voice-notice" aria-label="Phone microphone status">
        <Icon path={MIC_PATH} size={28} />
        <p className="m-voice-notice-title">Talking to TOOL from the phone isn&apos;t possible yet.</p>
        <p className="m-voice-sub">
          You can still transcribe a .wav file that is already in your workspace, turn text into a .wav file in your workspace, or run a local voice check below.
        </p>
      </section>

      <section className="m-voice-card" aria-label="Speech to text">
        <h2>Speech to text</h2>
        <p className="m-voice-meta">
          Transcribe a .wav file that is already in your workspace using the selected engine.
        </p>
        {selectedStt?.detail && (
          <p className="m-voice-missing" role="status">{selectedStt.detail}</p>
        )}
        <div className="m-voice-field">
          <label htmlFor="m-voice-wav">Audio file (.wav)</label>
          <input
            id="m-voice-wav"
            className="m-voice-input"
            type="text"
            value={wavPath}
            onChange={(e) => setWavPath(e.target.value)}
            placeholder="audio/sample.wav"
            autoComplete="off"
          />
        </div>
        <div className="m-voice-field">
          <label htmlFor="m-voice-model">Model file</label>
          <input
            id="m-voice-model"
            className="m-voice-input"
            type="text"
            value={modelPath}
            onChange={(e) => setModelPath(e.target.value)}
            placeholder="models/ggml-tiny.bin"
            autoComplete="off"
          />
        </div>
        <div className="m-voice-actions">
          <button
            type="button"
            className="m-pill m-strong"
            onClick={() => void handleTranscribeFile()}
            disabled={transcribing}
          >
            {transcribing ? 'Transcribing…' : 'Transcribe'}
          </button>
        </div>
        {sttError && (
          <p className="m-problem" role="alert">
            {sttError}
          </p>
        )}
        {sttResult && (
          <div className="m-voice-result" role="status">
            <p>{sttResult.transcript || '(Empty transcript returned.)'}</p>
            <p className="m-voice-meta">
              Engine: {sttResult.provider_id} · Time: {formatLatency(sttResult.latency_ms)}
            </p>
            {sttResult.transcript && (
              <div className="m-voice-actions">
                <button type="button" className="m-pill" onClick={() => void handleCopyTranscript()}>
                  Copy transcript
                </button>
                {copyStatus && <span className="m-voice-meta">{copyStatus}</span>}
                {copyError && <span className="m-problem">{copyError}</span>}
              </div>
            )}
          </div>
        )}
      </section>

      <section className="m-voice-card" aria-label="Text to speech">
        <h2>Text to speech</h2>
        <p className="m-voice-meta">
          This saves a new .wav file in your workspace instead of playing sound on the phone. Files stay in the workspace until you delete them there.
        </p>
        {selectedTts?.detail && (
          <p className="m-voice-missing" role="status">{selectedTts.detail}</p>
        )}
        <div className="m-voice-field">
          <label htmlFor="m-voice-tts-text">Text ({[...ttsText].length}/{TTS_MAX_CHARS})</label>
          <textarea
            id="m-voice-tts-text"
            className="m-voice-textarea"
            value={ttsText}
            onChange={(e) => setTtsText(e.target.value)}
            placeholder="Write something to turn into an audio file…"
            maxLength={TTS_MAX_CHARS}
          />
        </div>
        <div className="m-voice-field">
          <label htmlFor="m-voice-tts-out">Output file (.wav, optional)</label>
          <input
            id="m-voice-tts-out"
            className="m-voice-input"
            type="text"
            value={ttsOutputPath}
            onChange={(e) => setTtsOutputPath(e.target.value)}
            placeholder="Leave blank for a unique file name"
            autoComplete="off"
          />
        </div>
        <div className="m-voice-actions">
          <button
            type="button"
            className="m-pill m-strong"
            onClick={() => void handleMakeAudioFile()}
            disabled={makingFile}
          >
            {makingFile ? 'Making the file…' : 'Make an audio file'}
          </button>
          <button
            type="button"
            className="m-pill"
            onClick={() => void handlePipelineCheck()}
            disabled={makingFile}
          >
            Try the voice engine
          </button>
        </div>
        <p className="m-voice-meta">
          Try the voice engine writes a new .wav audio file into your workspace.
        </p>
        {ttsError && (
          <p className="m-problem" role="alert">
            {ttsError}
          </p>
        )}
        {ttsResult && (
          <div className="m-voice-result" role="status">
            <p>{ttsResult.ok ? 'Audio file created in your workspace.' : 'Could not create the audio file.'}</p>
            {ttsResult.note && <p>{ttsResult.note}</p>}
            <p className="m-voice-meta">
              File: <code>{ttsResult.output_path}</code> · Size: {formatBytes(ttsResult.bytes_synthesized)} · Time: {formatLatency(ttsResult.latency_ms)}
            </p>
          </div>
        )}
      </section>

      {sheetOpen && (
        <Sheet title="Voice settings" onClose={() => setSheetOpen(false)}>
          <div className="m-scroll">
            {loading && <p>Checking local voice engines…</p>}
            {loadError && (
              <p className="m-problem" role="alert">
                {loadError}
              </p>
            )}

            {draft && (
              <div className="m-voice-sheet-section">
                <label className="m-voice-toggle">
                  <span>Use voice</span>
                  <input
                    type="checkbox"
                    checked={draft.enabled}
                    disabled={savingSettings}
                    onChange={(e) => editDraft({ enabled: e.target.checked })}
                  />
                </label>

                <label className="m-voice-toggle">
                  <span>Use offline voices only</span>
                  <input
                    type="checkbox"
                    checked={offlineOnlyDisplayValue(draft.offline_only, localOnly)}
                    disabled={offlineLocked || savingSettings}
                    onChange={(e) => editDraft({ offline_only: e.target.checked })}
                  />
                </label>
                {localOnly === true && (
                  <p className="m-voice-meta">
                    {airplane ? 'Airplane Mode is on' : 'Local Only mode is on'}, so only offline voices can be used.
                  </p>
                )}
                {localOnly === null && (
                  <p className="m-problem" role="alert">
                    {localOnlyError || 'Local Only: unknown — treating as on.'}
                  </p>
                )}

                <div className="m-voice-field">
                  <label htmlFor="m-voice-stt-select">Speech to text engine</label>
                  <select
                    id="m-voice-stt-select"
                    className="m-voice-select"
                    value={draft.stt_provider_id}
                    disabled={savingSettings}
                    onChange={(e) => editDraft({ stt_provider_id: e.target.value })}
                  >
                    {isUnknownSelectedEngine(draft.stt_provider_id, sttProviders) && (
                      <option value={draft.stt_provider_id} disabled>
                        Unknown engine ({draft.stt_provider_id})
                      </option>
                    )}
                    {sttProviders.map((p) => (
                      <option key={p.id} value={p.id}>
                        {p.display_name} ({providerStatusText(p)})
                      </option>
                    ))}
                  </select>
                </div>

                <div className="m-voice-field">
                  <label htmlFor="m-voice-tts-select">Text to speech engine</label>
                  <select
                    id="m-voice-tts-select"
                    className="m-voice-select"
                    value={draft.tts_provider_id}
                    disabled={savingSettings}
                    onChange={(e) => editDraft({ tts_provider_id: e.target.value })}
                  >
                    {isUnknownSelectedEngine(draft.tts_provider_id, ttsProviders) && (
                      <option value={draft.tts_provider_id} disabled>
                        Unknown engine ({draft.tts_provider_id})
                      </option>
                    )}
                    {ttsProviders.map((p) => (
                      <option key={p.id} value={p.id}>
                        {p.display_name} ({providerStatusText(p)})
                      </option>
                    ))}
                  </select>
                </div>

                <div className="m-voice-actions">
                  <button
                    type="button"
                    className="m-pill m-strong"
                    onClick={() => void handleSaveSettings()}
                    disabled={savingSettings}
                  >
                    {savingSettings ? 'Saving…' : 'Save settings'}
                  </button>
                  {draftDirty && (
                    <button
                      type="button"
                      className="m-pill"
                      onClick={handleResetDraft}
                      disabled={savingSettings}
                    >
                      Reset changes
                    </button>
                  )}
                  <button
                    type="button"
                    className="m-pill"
                    onClick={() => void loadVoiceStatus()}
                    disabled={loading || savingSettings}
                  >
                    Refresh
                  </button>
                </div>

                {draftDirty && !settingsMsg && (
                  <p className="m-voice-meta">You have unsaved changes.</p>
                )}
                {settingsErr && (
                  <p className="m-problem" role="alert">
                    {settingsErr}
                  </p>
                )}
                {settingsMsg && <p role="status">{settingsMsg}</p>}
              </div>
            )}

            <div className="m-voice-sheet-section">
              <h2 className="m-subhead">Detected engines</h2>
              {providers.length === 0 && !loading && !loadError && (
                <p className="m-voice-meta">No voice engines reported by the gateway.</p>
              )}
              <ul className="m-voice-provider-list">
                {providers.map((p) => (
                  <li key={p.id} className="m-voice-provider">
                    <div className="m-voice-provider-head">
                      <span className="m-voice-provider-name">{p.display_name}</span>
                      <span className="m-voice-badge" data-tone={p.installed ? 'ok' : 'warn'}>
                        {providerStatusText(p)}
                      </span>
                    </div>
                    <p className="m-voice-provider-notes">
                      {roleLabel(p.role)} · {p.binary_name} · {p.license} · {p.offline_capable ? 'Offline capable' : 'Online'}
                    </p>
                    {p.notes && <p className="m-voice-provider-notes">{p.notes}</p>}
                  </li>
                ))}
              </ul>
            </div>
          </div>
        </Sheet>
      )}
    </div>
  );
}
