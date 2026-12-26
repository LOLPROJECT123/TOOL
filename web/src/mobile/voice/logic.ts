// Pure logic for the mobile Voice screen. Zero React/DOM imports so Node can test directly.

export type VoiceRole = 'stt' | 'tts';

export interface VoiceProviderInfo {
  id: string;
  display_name: string;
  role: VoiceRole;
  license: string;
  binary_name: string;
  offline_capable: boolean;
  installed: boolean;
  notes: string;
}

export interface VoiceSettings {
  enabled: boolean;
  stt_provider_id: string;
  tts_provider_id: string;
  offline_only: boolean;
}

export interface VoiceProvidersResponse {
  providers: VoiceProviderInfo[];
  settings: VoiceSettings;
}

export interface VoiceSttRequest {
  wav_path: string;
  model_path: string;
  provider_id?: string;
}

export interface VoiceSttResult {
  provider_id: string;
  transcript: string;
  latency_ms: number | null;
  metric_source: string;
}

export interface VoiceTtsRequest {
  text: string;
  output_path: string;
  provider_id?: string;
}

export interface VoiceDemoRequest {
  text: string;
  provider_id?: string;
}

export interface VoiceTtsResult {
  ok: boolean;
  provider_id: string;
  output_path: string;
  bytes_synthesized: number | null;
  latency_ms: number | null;
  metric_source: string;
  note: string;
}

export interface SelectedEngineStatus {
  providerId: string;
  name: string;
  binaryName: string | null;
  installed: boolean | null;
  label: string;
  detail: string | null;
}

export const TTS_MAX_CHARS = 2000;
export const DEFAULT_DEMO_TEXT = 'Local offline voice check.';
export const SAVED_SETTINGS_MESSAGE = 'Voice settings saved. These settings last until the gateway restarts.';

const isRecord = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);

const finiteNumberOrNull = (v: unknown): number | null =>
  typeof v === 'number' && Number.isFinite(v) && v >= 0 ? v : null;

export function parseVoiceSettings(raw: unknown): VoiceSettings | null {
  if (!isRecord(raw)) return null;
  if (
    typeof raw.enabled !== 'boolean' ||
    typeof raw.stt_provider_id !== 'string' ||
    !raw.stt_provider_id.trim() ||
    typeof raw.tts_provider_id !== 'string' ||
    !raw.tts_provider_id.trim() ||
    typeof raw.offline_only !== 'boolean'
  ) {
    return null;
  }
  return {
    enabled: raw.enabled,
    stt_provider_id: raw.stt_provider_id,
    tts_provider_id: raw.tts_provider_id,
    offline_only: raw.offline_only,
  };
}

export function parseLocalOnlyStatus(raw: unknown): boolean | null {
  if (!isRecord(raw) || typeof raw.enabled !== 'boolean') return null;
  return raw.enabled;
}

export function parseProviderInfo(raw: unknown): VoiceProviderInfo | null {
  if (!isRecord(raw)) return null;
  if (
    typeof raw.id !== 'string' ||
    !raw.id.trim() ||
    typeof raw.display_name !== 'string' ||
    !raw.display_name.trim() ||
    (raw.role !== 'stt' && raw.role !== 'tts') ||
    typeof raw.license !== 'string' ||
    typeof raw.binary_name !== 'string' ||
    typeof raw.offline_capable !== 'boolean' ||
    typeof raw.installed !== 'boolean' ||
    typeof raw.notes !== 'string'
  ) {
    return null;
  }
  return {
    id: raw.id,
    display_name: raw.display_name,
    role: raw.role,
    license: raw.license,
    binary_name: raw.binary_name,
    offline_capable: raw.offline_capable,
    installed: raw.installed,
    notes: raw.notes,
  };
}

export function parseProvidersResponse(raw: unknown): VoiceProvidersResponse | null {
  if (!isRecord(raw) || !Array.isArray(raw.providers)) return null;
  const settings = parseVoiceSettings(raw.settings);
  if (!settings) return null;
  const providers: VoiceProviderInfo[] = [];
  for (const item of raw.providers) {
    const parsed = parseProviderInfo(item);
    if (!parsed) return null;
    providers.push(parsed);
  }
  return { providers, settings };
}

export function parseSttResult(raw: unknown): VoiceSttResult | null {
  if (!isRecord(raw)) return null;
  if (typeof raw.provider_id !== 'string' || typeof raw.transcript !== 'string') {
    return null;
  }
  return {
    provider_id: raw.provider_id,
    transcript: raw.transcript,
    latency_ms: finiteNumberOrNull(raw.latency_ms),
    metric_source: typeof raw.metric_source === 'string' && raw.metric_source ? raw.metric_source : 'unreported',
  };
}

export function parseTtsResult(raw: unknown): VoiceTtsResult | null {
  if (!isRecord(raw)) return null;
  if (
    typeof raw.ok !== 'boolean' ||
    typeof raw.provider_id !== 'string' ||
    typeof raw.output_path !== 'string'
  ) {
    return null;
  }
  return {
    ok: raw.ok,
    provider_id: raw.provider_id,
    output_path: raw.output_path,
    bytes_synthesized: finiteNumberOrNull(raw.bytes_synthesized),
    latency_ms: finiteNumberOrNull(raw.latency_ms),
    metric_source: typeof raw.metric_source === 'string' && raw.metric_source ? raw.metric_source : 'unreported',
    note: typeof raw.note === 'string' ? raw.note : '',
  };
}

export function buildSttRequest(
  wavPath: string,
  modelPath: string,
  providerId?: string,
): { req: VoiceSttRequest } | { error: string } {
  const wav = wavPath.trim();
  const model = modelPath.trim();
  if (!wav) return { error: 'Enter the .wav file name in your workspace.' };
  if (!wav.toLowerCase().endsWith('.wav')) return { error: 'The audio file must end in .wav.' };
  if (!model) return { error: 'Enter the model file name in your workspace (for example, ggml-tiny.bin).' };
  const req: VoiceSttRequest = { wav_path: wav, model_path: model };
  const pid = providerId?.trim();
  if (pid) req.provider_id = pid;
  return { req };
}

export function buildTtsRequest(
  text: string,
  outputPath: string,
  providerId?: string,
): { req: VoiceTtsRequest } | { error: string } {
  const trimmed = text.trim();
  if (!trimmed) return { error: 'Enter text to turn into an audio file.' };
  if ([...trimmed].length > TTS_MAX_CHARS) {
    return { error: `Text must be ${TTS_MAX_CHARS} characters or fewer.` };
  }
  const out = outputPath.trim();
  if (!out) return { error: 'Enter a new .wav file name for your workspace.' };
  if (!out.toLowerCase().endsWith('.wav')) {
    return { error: 'The output file must end in .wav.' };
  }
  const req: VoiceTtsRequest = { text: trimmed, output_path: out };
  const pid = providerId?.trim();
  if (pid) req.provider_id = pid;
  return { req };
}

export function buildDemoRequest(
  text: string,
  providerId?: string,
): { req: VoiceDemoRequest } | { error: string } {
  const trimmed = text.trim();
  if (!trimmed) return { error: 'Enter text for the local voice check.' };
  if ([...trimmed].length > TTS_MAX_CHARS) {
    return { error: `Text must be ${TTS_MAX_CHARS} characters or fewer.` };
  }
  const req: VoiceDemoRequest = { text: trimmed };
  const pid = providerId?.trim();
  if (pid) req.provider_id = pid;
  return { req };
}

export function formatLatency(ms: number | null | undefined): string {
  if (typeof ms !== 'number' || !Number.isFinite(ms) || ms < 0) return 'Unreadable';
  return `${ms.toFixed(ms >= 100 ? 0 : 1)} ms`;
}

export function formatBytes(bytes: number | null | undefined): string {
  if (typeof bytes !== 'number' || !Number.isFinite(bytes) || bytes < 0) return 'Unreadable';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

export function providerStatusText(provider: VoiceProviderInfo): string {
  return provider.installed ? 'Installed' : 'Missing';
}

export function roleLabel(role: VoiceRole): string {
  return role === 'stt' ? 'Speech to text' : 'Text to speech';
}

export function selectedEngineStatus(
  providers: VoiceProviderInfo[],
  settings: VoiceSettings | null,
  role: VoiceRole,
): SelectedEngineStatus | null {
  if (!settings) return null;
  const providerId = role === 'stt' ? settings.stt_provider_id : settings.tts_provider_id;
  const match = providers.find((p) => p.role === role && p.id === providerId);
  if (!match) {
    return {
      providerId,
      name: providerId,
      binaryName: null,
      installed: null,
      label: 'Not found',
      detail: `${providerId} was not reported by the gateway. Pick an available ${roleLabel(role).toLowerCase()} engine in Settings.`,
    };
  }
  if (match.installed) {
    return {
      providerId: match.id,
      name: match.display_name,
      binaryName: match.binary_name,
      installed: true,
      label: 'Installed',
      detail: null,
    };
  }
  const hasAlternative = providers.some((p) => p.role === role && p.id !== match.id && p.installed);
  const nextStep = hasAlternative
    ? `Install ${match.binary_name} or pick an installed engine in Settings.`
    : `Install ${match.binary_name} on the computer running TOOL.`;
  return {
    providerId: match.id,
    name: match.display_name,
    binaryName: match.binary_name,
    installed: false,
    label: 'Missing',
    detail: `${match.display_name} is missing. ${nextStep}`,
  };
}

export function isOfflineOnlyLocked(localOnly: boolean | null): boolean {
  // Not known counts as locked.
  return localOnly !== false;
}

export function offlineOnlyDisplayValue(draftOfflineOnly: boolean, localOnly: boolean | null): boolean {
  return isOfflineOnlyLocked(localOnly) ? true : draftOfflineOnly;
}

/**
 * What is stored. Only the Local Only lock writes into it: what Airplane Mode
 * asks for holds while it is on, and leaves the stored choice alone.
 */
export function prepareSettingsForSave(draft: VoiceSettings, localOnly: boolean | null, airplane = false): VoiceSettings {
  if (localOnly === true && !airplane) {
    return { ...draft, offline_only: true };
  }
  return { ...draft };
}

export function settingsSaveErrorText(status: number, data: unknown, otherwise: string): string {
  if (status === 401) return 'Not signed in.';
  const gatewayError = isRecord(data) && typeof data.error === 'string' ? data.error.trim() : '';
  if (status === 403) {
    return gatewayError || 'This device may not do this.';
  }
  return gatewayError || `${otherwise} (${status})`;
}

export function mergeRefreshedDraft(
  currentDraft: VoiceSettings | null,
  freshSettings: VoiceSettings,
  isDirty: boolean,
): VoiceSettings {
  if (isDirty && currentDraft !== null) {
    return currentDraft;
  }
  return freshSettings;
}

export function shouldApplyLoadedSettings(readSeq: number, latestSettingsSeq: number): boolean {
  return readSeq > latestSettingsSeq;
}

export function isUnknownSelectedEngine(selectedId: string, roleProviders: VoiceProviderInfo[]): boolean {
  const trimmed = selectedId.trim();
  if (!trimmed) return false;
  return !roleProviders.some((p) => p.id === trimmed);
}

export function canSaveSettings(next: VoiceSettings, providers: VoiceProviderInfo[]): string | null {
  const stt = providers.filter((p) => p.role === 'stt');
  const tts = providers.filter((p) => p.role === 'tts');
  if (stt.length > 0 && !stt.some((p) => p.id === next.stt_provider_id)) {
    return `Unknown speech to text engine "${next.stt_provider_id}".`;
  }
  if (tts.length > 0 && !tts.some((p) => p.id === next.tts_provider_id)) {
    return `Unknown text to speech engine "${next.tts_provider_id}".`;
  }
  return null;
}
