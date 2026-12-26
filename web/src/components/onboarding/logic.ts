// Pure logic for the first-launch readiness flow and reusable empty states.
// Kept DOM-free and erasable-syntax-only so Node can test it directly.

import { AIRPLANE_BADGE, TREATED_AS_ON, airplaneHolds } from '../airplane.ts';

export const DISMISS_KEY ='harness.onboarding.dismissed.v1';
export const FORBIDDEN_TEXT = 'This device may not do this.';
export const UNKNOWN_MODEL_TEXT = 'Unknown — could not read models';
export const TOTAL_STEPS = 3;

export type StepIndex = 0 | 1 | 2;

export type GatewayStatus = 'checking' | 'reachable' | 'unreachable' | 'forbidden';
export type LocalOnlyStatus = 'checking' | 'on' | 'off' | 'locked_by_host' | 'unknown' | 'forbidden';
export type StartingModelStatus = 'checking' | 'ready' | 'builtin' | 'unknown' | 'forbidden';

export interface ReadinessCheck {
  gateway: GatewayStatus;
  gatewayDetail: string;
  localOnly: LocalOnlyStatus;
  localOnlyLabel: string;
  startingModel: StartingModelStatus;
  startingModelLabel: string;
  checkedAt: number | null;
}

export type EmptyStateKey =
  | 'chat'
  | 'projects'
  | 'artifacts'
  | 'images'
  | 'library'
  | 'scheduled'
  | 'agent'
  | 'code'
  | 'plugins'
  | 'voice';

export interface EmptyStatePreset {
  key: EmptyStateKey;
  icon: string;
  title: string;
  description: string;
  note?: string;
  primaryActionLabel?: string;
  secondaryActionLabel?: string;
  role?: 'status';
}

export type ErrorStateKey = 'offline' | 'forbidden' | 'unreadable' | 'timeout' | 'not_available' | 'stale';

export interface ErrorStatePreset {
  key: ErrorStateKey;
  icon: string;
  title: string;
  description: string;
  note?: string;
  primaryActionLabel?: string;
  role: 'alert' | 'status';
}

export const ERROR_STATE_PRESETS: Record<ErrorStateKey, ErrorStatePreset> = {
  offline: {
    key: 'offline',
    icon: '📡',
    title: "Can't reach Harness.",
    description: 'This computer did not answer right now. Check that Harness is running and try again.',
    primaryActionLabel: 'Retry',
    role: 'alert',
  },
  forbidden: {
    key: 'forbidden',
    icon: '🔒',
    title: FORBIDDEN_TEXT,
    description: 'This paired device does not have permission for this action.',
    note: 'Open Harness on the main computer to change what this device is allowed to do.',
    role: 'alert',
  },
  unreadable: {
    key: 'unreadable',
    icon: '⚠️',
    title: 'Could not read this right now.',
    description: 'The response was incomplete or unexpected, so nothing was guessed or shown as zero.',
    primaryActionLabel: 'Retry',
    role: 'alert',
  },
  timeout: {
    key: 'timeout',
    icon: '⏱️',
    title: 'That took too long to answer.',
    description: 'The request timed out before finishing. Try again in a moment.',
    primaryActionLabel: 'Retry',
    role: 'alert',
  },
  not_available: {
    key: 'not_available',
    icon: '🧭',
    title: 'Not available yet.',
    description: 'This view is not ready here yet.',
    primaryActionLabel: 'Open the full layout',
    role: 'status',
  },
  stale: {
    key: 'stale',
    icon: '🔄',
    title: 'Showing an older copy.',
    description: 'We could not load the latest update yet, so you are seeing the last saved copy.',
    primaryActionLabel: 'Refresh',
    role: 'status',
  },
};

export function getErrorStatePreset(key: ErrorStateKey): ErrorStatePreset {
  return ERROR_STATE_PRESETS[key];
}

export function classifyReadinessError(status: number, message?: string | null): ErrorStateKey {
  const text = (message ?? '').toLowerCase();
  if (status === 403) {
    return 'forbidden';
  }
  if (status === 408 || status === 504 || /\b(time ?out|timed out|abort)/i.test(text)) {
    return 'timeout';
  }
  if (status >= 500 || /\b(malformed|invalid json|unexpected token|parse|unreadable|bad json)\b/.test(text)) {
    return 'unreadable';
  }
  if (status === 0) {
    return 'offline';
  }
  return 'unreadable';
}

export function clampStep(step: number): StepIndex {
  if (!Number.isFinite(step) || step <= 0) return 0;
  if (step >= TOTAL_STEPS - 1) return 2;
  return Math.trunc(step) as StepIndex;
}

export function nextStep(step: StepIndex): StepIndex {
  return clampStep(step + 1);
}

export function prevStep(step: StepIndex): StepIndex {
  return clampStep(step - 1);
}

export function createInitialReadiness(): ReadinessCheck {
  return {
    gateway: 'checking',
    gatewayDetail: 'Checking local gateway...',
    localOnly: 'checking',
    localOnlyLabel: TREATED_AS_ON,
    startingModel: 'checking',
    startingModelLabel: 'Checking...',
    checkedAt: null,
  };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

export function parseHealthResult(
  status: number,
  ok: boolean,
  body: unknown,
  errorMessage?: string,
): { status: GatewayStatus; detail: string } {
  if (status === 403) {
    return { status: 'forbidden', detail: FORBIDDEN_TEXT };
  }
  if (status === 401) {
    return { status: 'unreachable', detail: 'Not signed in to this gateway.' };
  }
  if (status === 0 || status >= 500 || !ok) {
    return { status: 'unreachable', detail: 'Could not reach the gateway on this computer.' };
  }
  if (errorMessage && errorMessage.trim()) {
    return { status: 'unreachable', detail: 'Could not read gateway health response.' };
  }
  if (body !== null && typeof body === 'object' && 'status' in body && typeof (body as { status?: unknown }).status === 'string') {
    const reported = (body as { status: string }).status.trim();
    if (reported) {
      return { status: 'reachable', detail: `Reachable (${reported})` };
    }
  }
  return { status: 'reachable', detail: 'Reachable' };
}

export interface ReadinessErrorInput {
  health: { status: GatewayStatus };
  localOnly: { status: LocalOnlyStatus };
  startingModel: { status: StartingModelStatus };
  healthRes: { status: number; errorMessage?: string };
  localOnlyRes: { status: number; errorMessage?: string };
  modelRes: { status: number; errorMessage?: string };
}

export function resolveReadinessError({
  health,
  localOnly,
  startingModel,
  healthRes,
  localOnlyRes,
  modelRes,
}: ReadinessErrorInput): ErrorStateKey | null {
  if (health.status === 'forbidden' || localOnly.status === 'forbidden' || startingModel.status === 'forbidden') {
    return classifyReadinessError(403);
  }
  if (healthRes.errorMessage) {
    return classifyReadinessError(healthRes.status, healthRes.errorMessage);
  }
  if (health.status === 'unreachable') {
    return classifyReadinessError(healthRes.status, healthRes.errorMessage);
  }
  if (
    localOnlyRes.errorMessage ||
    modelRes.errorMessage ||
    localOnlyRes.status >= 500 ||
    modelRes.status >= 500
  ) {
    const failed =
      localOnlyRes.status >= 500 || localOnlyRes.errorMessage
        ? localOnlyRes
        : modelRes;
    return classifyReadinessError(failed.status, failed.errorMessage);
  }
  return null;
}

export function parseLocalOnlyResult(status: number, body: unknown): { status: LocalOnlyStatus; label: string } {
  if (status === 403) {
    return { status: 'forbidden', label: FORBIDDEN_TEXT };
  }
  if (status === 0 || status < 200 || status >= 300 || !isRecord(body)) {
    return { status: 'unknown', label: 'Unknown' };
  }
  if (body.source === 'env') {
    return { status: 'locked_by_host', label: 'Locked by host' };
  }
  if (airplaneHolds(body)) {
    return { status: 'on', label: AIRPLANE_BADGE };
  }
  if (body.enabled === true) {
    return { status: 'on', label: 'On' };
  }
  if (body.enabled === false) {
    return { status: 'off', label: 'Off' };
  }
  return { status: 'unknown', label: 'Unknown' };
}

export function parseStartingModelResult(status: number, body: unknown): { status: StartingModelStatus; label: string } {
  if (status === 403) {
    return { status: 'forbidden', label: FORBIDDEN_TEXT };
  }
  if (status === 404 || status === 0 || status < 200 || status >= 300 || !isRecord(body)) {
    return { status: 'unknown', label: UNKNOWN_MODEL_TEXT };
  }
  if (!('model' in body)) {
    return { status: 'unknown', label: UNKNOWN_MODEL_TEXT };
  }
  if (body.model === null) {
    return {
      status: 'builtin',
      label:
        body.local_models === true
          ? 'Built-in local model (detected models cannot be used as starting model)'
          : 'Built-in local model',
    };
  }
  if (!isRecord(body.model)) {
    return { status: 'unknown', label: UNKNOWN_MODEL_TEXT };
  }
  const modelId = typeof body.model.model_id === 'string' ? body.model.model_id.trim() : '';
  const runtime = typeof body.model.source_runtime === 'string' ? body.model.source_runtime.trim() : '';
  if (!modelId) {
    return { status: 'unknown', label: UNKNOWN_MODEL_TEXT };
  }
  return {
    status: 'ready',
    label: runtime ? `${modelId} (${runtime})` : modelId,
  };
}

export interface StorageLike {
  getItem: (key: string) => string | null;
  setItem: (key: string, value: string) => void;
  removeItem: (key: string) => void;
}

function defaultStorage(): StorageLike | null {
  try {
    return typeof globalThis !== 'undefined' && 'localStorage' in globalThis
      ? (globalThis.localStorage as StorageLike)
      : null;
  } catch {
    return null;
  }
}

export function isOnboardingDismissed(storage: Pick<StorageLike, 'getItem'> | null | undefined = defaultStorage()): boolean {
  if (!storage) return false;
  try {
    const raw = storage.getItem(DISMISS_KEY);
    return raw === '1' || raw === 'true';
  } catch {
    return false;
  }
}

export function setOnboardingDismissed(
  dismissed: boolean,
  storage: Pick<StorageLike, 'setItem' | 'removeItem'> | null | undefined = defaultStorage(),
): boolean {
  if (!storage) return false;
  try {
    if (dismissed) {
      storage.setItem(DISMISS_KEY, '1');
    } else {
      storage.removeItem(DISMISS_KEY);
    }
    return true;
  } catch {
    return false;
  }
}

export const EMPTY_STATE_PRESETS: Record<EmptyStateKey, EmptyStatePreset> = {
  chat: {
    key: 'chat',
    icon: '💬',
    title: 'Start a conversation',
    description: 'Ask a question, draft notes, or think through a problem. Messages stay on this computer when Local Only is on.',
    primaryActionLabel: 'New chat',
    secondaryActionLabel: 'Choose model',
    role: 'status',
  },
  projects: {
    key: 'projects',
    icon: '📁',
    title: 'No projects yet',
    description: 'Group related chats, instructions, and files in one place so you can pick up right where you left off.',
    primaryActionLabel: 'Create project',
    role: 'status',
  },
  artifacts: {
    key: 'artifacts',
    icon: '🧩',
    title: 'No artifacts saved yet',
    description: 'Generated documents, snippets, and structured outputs you save from chats will appear here.',
    role: 'status',
  },
  images: {
    key: 'images',
    icon: '🖼️',
    title: 'No images yet',
    description: 'Images created or attached in your workspace will be listed here.',
    note: 'Image generation depends on the models and providers you have configured.',
    role: 'status',
  },
  library: {
    key: 'library',
    icon: '📚',
    title: 'Your library is empty',
    description: 'Reference files, saved outputs, and reusable prompts appear here as you collect them.',
    primaryActionLabel: 'Start a chat',
    role: 'status',
  },
  scheduled: {
    key: 'scheduled',
    icon: '🕒',
    title: 'No scheduled tasks',
    description: 'Set up recurring checks or reminders to run automatically while your gateway is running.',
    note: 'Tasks only run when this computer and the local gateway are active.',
    primaryActionLabel: 'Create task',
    role: 'status',
  },
  agent: {
    key: 'agent',
    icon: '🧭',
    title: 'No agent runs yet',
    description: 'Delegate multi-step work and review every approval request before actions take effect.',
    primaryActionLabel: 'Start a run',
    secondaryActionLabel: 'Review approvals',
    role: 'status',
  },
  code: {
    key: 'code',
    icon: '⌘',
    title: 'No coding sessions open',
    description: 'Inspect diffs, run repository commands, and collaborate on code changes in your local workspace.',
    primaryActionLabel: 'Open workspace',
    role: 'status',
  },
  plugins: {
    key: 'plugins',
    icon: '🔌',
    title: 'No plugins connected',
    description: 'Connect optional local or external tools to extend what your assistant can read and do.',
    note: 'Review permissions carefully before enabling any tool.',
    primaryActionLabel: 'Browse plugins',
    role: 'status',
  },
  voice: {
    key: 'voice',
    icon: '🎙️',
    title: 'Voice is ready when you are',
    description: 'Talk hands-free using the speech engine configured on this computer.',
    note: 'Voice features depend on your browser microphone permission and configured speech backend.',
    primaryActionLabel: 'Voice settings',
    role: 'status',
  },
};

export function getEmptyStatePreset(key: EmptyStateKey): EmptyStatePreset {
  return EMPTY_STATE_PRESETS[key];
}
