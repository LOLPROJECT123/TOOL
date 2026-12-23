// The model a chat starts with and the privacy level it is sent with.

import type { ChatOption, Selected } from '../../components/ModelPicker';
import type { SystemDiscoveryReport } from '../../types';

export type Privacy = 'local_only' | 'api_ok';

/** The provider name the chat uses for a model found on this computer. */
export const chatProvider = (runtime: string) => (['ollama', 'lmstudio', 'basalt'].includes(runtime) ? runtime : 'llamacpp');

/** The built-in model. All others are found on the computer or picked. */
export const DEFAULT_MODELS: ChatOption[] = [
  { provider: 'local_builtin', model_id: 'qwen3-4b-local', label: 'Local Built-in (Qwen3-4B diagnostic)', residency: 'Local' },
];

export const detectedModels = (discovery: SystemDiscoveryReport | null): ChatOption[] =>
  (discovery?.local_models ?? []).map((m) => ({
    provider: chatProvider(m.source_runtime),
    model_id: m.path_or_ref || m.name,
    label: `${m.name} (${m.source_runtime}, ${m.quant})`,
    residency: 'Local',
    endpoint: m.endpoint ?? undefined,
  }));

/** What `GET /api/model-picker/starting-model` answers (PR #136). */
export interface GatewayStart {
  model: { source_runtime: string; model_id: string } | null;
  local_models?: boolean;
  changed_only?: boolean;
}

const BUILT_IN: Selected = { provider: 'local_builtin', model_id: 'qwen3-4b-local' };
const fromRuntime = (runtime: string, model_id: string): Selected => ({ provider: chatProvider(runtime), model_id });

/**
 * The model a new chat starts with. It is always a local one and always starts
 * as Local Only: a paid provider is used only after the owner chooses it.
 *
 * `gateway` is the answer of the starting-model route. `'absent'` means the
 * gateway has no such route (404): then the first model found on the computer
 * is used. `'failed'` means it has the route but did not answer: then no found
 * model is used unchecked, only the built-in one.
 */
export function startingChoice(discovery: SystemDiscoveryReport, gateway: GatewayStart | 'absent' | 'failed'): Selected {
  if (gateway === 'failed') return BUILT_IN;
  if (gateway !== 'absent') return gateway.model ? fromRuntime(gateway.model.source_runtime, gateway.model.model_id) : BUILT_IN;
  const local = discovery.local_models?.[0];
  return local ? fromRuntime(local.source_runtime, local.path_or_ref || local.name) : BUILT_IN;
}

/**
 * Why the built-in model starts although models were found, or null. Says
 * nothing unless the gateway's answer holds what is needed to know it.
 */
export function builtInReason(gateway: GatewayStart | 'absent' | 'failed'): string | null {
  if (typeof gateway === 'string' || gateway.model || gateway.local_models !== true) return null;
  if (typeof gateway.changed_only !== 'boolean') return null;
  return gateway.changed_only
    ? 'Using the built-in model: the models found were changed to refuse less, or run elsewhere.'
    : 'Using the built-in model: the models found run on another computer.';
}

/** Stricter first; the same order as the gateway's. */
const CLASSES = ['local_only', 'fleet', 'self_hosted', 'api_ok'];
const NAMES: Record<string, string> = { local_only: 'Local Only', fleet: 'Fleet only', self_hosted: 'Self-hosted only', api_ok: 'API allowed' };

/** The level a message of this chat is really sent with: the stricter one. */
export function effectivePrivacy(chosen: string, chat: string | null | undefined): { level: string; name: string } {
  const rank = (c: string) => Math.max(CLASSES.indexOf(c), 0);
  const level = CLASSES[chat == null ? rank(chosen) : Math.min(rank(chosen), rank(chat))];
  return { level, name: NAMES[level] };
}

export async function askStartingModel(): Promise<GatewayStart | 'absent' | 'failed'> {
  try {
    const res = await fetch('/api/model-picker/starting-model', { signal: AbortSignal.timeout(10000) });
    if (res.status === 404) return 'absent';
    if (!res.ok) return 'failed';
    const data = await res.json();
    const m = data?.model;
    if (m === null) return { model: null, local_models: data.local_models, changed_only: data.changed_only };
    return typeof m?.source_runtime === 'string' && typeof m?.model_id === 'string' ? { model: m } : 'failed';
  } catch {
    return 'failed';
  }
}
