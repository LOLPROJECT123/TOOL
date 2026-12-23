// The model and privacy level a chat starts with: the full app's rules.
// Plain functions.

import type { ChatOption, Selected } from '../../components/ModelPicker';
import type { SystemDiscoveryReport } from '../../types';

export type Privacy = 'local_only' | 'api_ok';

/** The provider name the chat uses for a model found on this computer. */
export const chatProvider = (runtime: string) => (['ollama', 'lmstudio', 'basalt'].includes(runtime) ? runtime : 'llamacpp');

/** The models the start-up rules can choose. All others come from the picker. */
export const DEFAULT_MODELS: ChatOption[] = [
  { provider: 'gemini', model_id: 'gemini-3.5-flash-lite', label: 'Gemini 3.5 Flash Lite (BYOK)', residency: 'Third-party API' },
  { provider: 'openrouter', model_id: 'openai/gpt-4.1-mini', label: 'OpenRouter — GPT-4.1 Mini (BYOK)', residency: 'Third-party API' },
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

export function startingChoice(discovery: SystemDiscoveryReport, locked: boolean): { model: Selected; privacy: Privacy } {
  const local = discovery.local_models?.[0];
  if (local) return { model: { provider: chatProvider(local.source_runtime), model_id: local.path_or_ref || local.name }, privacy: 'local_only' };
  const has = (provider: string) => !locked && !!discovery.api_providers?.some((p) => p.provider === provider && p.configured);
  if (has('gemini')) return { model: { provider: 'gemini', model_id: 'gemini-3.5-flash-lite' }, privacy: 'api_ok' };
  if (has('openrouter')) return { model: { provider: 'openrouter', model_id: 'openai/gpt-4.1-mini' }, privacy: 'api_ok' };
  return { model: { provider: 'local_builtin', model_id: 'qwen3-4b-local' }, privacy: 'local_only' };
}
