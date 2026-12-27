// Pure helper for starting a blind council review (#39) from OpenSpecPanel.
// Every field name, enum value, and bound mirrors gateway/src/ensemble/council_gate.rs
// (`#[serde(deny_unknown_fields)]`) and gateway/src/providers/mod.rs.

export const COUNCIL_LENSES = [
  {
    id: 'security',
    label: 'Security',
    description: 'Auth, injection, secrets, privacy boundaries, and fail-closed behavior.',
  },
  {
    id: 'architecture',
    label: 'Architecture',
    description: 'Modularity, invariants, state consistency, failure handling, and maintainability.',
  },
  {
    id: 'verification',
    label: 'Verification',
    description: 'Testability, edge cases, observability, resource bounds, and correctness.',
  },
] as const;

export type CouncilLensId = (typeof COUNCIL_LENSES)[number]['id'];

export const LOCAL_PROVIDERS = [
  'ollama',
  'llamacpp',
  'lmstudio',
  'vllm',
  'basalt',
  'magnitude',
] as const;

export const THIRD_PARTY_PROVIDERS = [
  'claude',
  'gemini',
  'openai',
  'openrouter',
  'opencode',
  'deepseek',
  'minimax',
  'qwen',
  'bedrock',
  'azure_foundry',
  'databricks',
  'openai_compat',
] as const;

export const ALL_PROVIDERS = [...LOCAL_PROVIDERS, ...THIRD_PARTY_PROVIDERS] as const;

export type CouncilProvider = (typeof ALL_PROVIDERS)[number];

export const PRIVACY_CLASSES = ['local_only', 'fleet', 'self_hosted', 'api_ok'] as const;

export type CouncilPrivacyClass = (typeof PRIVACY_CLASSES)[number];

export const PRIVACY_CLASS_LABEL: Record<CouncilPrivacyClass, string> = {
  local_only: 'Local only (this computer)',
  fleet: 'Linked devices (this computer until linked)',
  self_hosted: 'My own computers (local network)',
  api_ok: 'API allowed (internet / third-party)',
};

export const BUDGET_BOUNDS = {
  max_tokens_per_reviewer: { min: 512, max: 4000, default: 1024 },
  max_input_tokens_per_reviewer: { min: 512, max: 64000, default: 16000 },
  max_total_cost_usd: { minExclusive: 0, max: 0.5, default: 0.5 },
  ttl_secs: { min: 60, max: 3600, default: 900 },
} as const;

export const MAX_MODEL_ID_CHARS = 200;
export const MAX_ENDPOINT_CHARS = 300;

export interface ReviewerDraft {
  provider: string;
  model_id: string;
  endpoint?: string;
}

export interface BudgetDraft {
  max_tokens_per_reviewer?: string | number;
  max_input_tokens_per_reviewer?: string | number;
  max_total_cost_usd?: string | number;
  ttl_secs?: string | number;
}

export interface CouncilStartDraft {
  reviewers: ReviewerDraft[];
  privacy_class?: string;
  allow_paid?: boolean;
  budget?: BudgetDraft;
}

export interface CouncilReviewerPayload {
  provider: string;
  model_id: string;
  endpoint?: string;
}

export interface CouncilBudgetPayload {
  max_tokens_per_reviewer?: number;
  max_input_tokens_per_reviewer?: number;
  max_total_cost_usd?: number;
  ttl_secs?: number;
}

export interface CouncilStartPayload {
  openspec_change_id: string;
  reviewers: CouncilReviewerPayload[];
  privacy_class: CouncilPrivacyClass;
  allow_paid: boolean;
  budget?: CouncilBudgetPayload;
}

export type CouncilStartResult =
  | { ok: true; payload: CouncilStartPayload }
  | { ok: false; error: string };

const LOCAL_SET: ReadonlySet<string> = new Set(LOCAL_PROVIDERS);
const THIRD_PARTY_SET: ReadonlySet<string> = new Set(THIRD_PARTY_PROVIDERS);
const ALL_PROVIDER_SET: ReadonlySet<string> = new Set(ALL_PROVIDERS);
const PRIVACY_SET: ReadonlySet<string> = new Set(PRIVACY_CLASSES);

export function isLocalProvider(provider: string): boolean {
  return LOCAL_SET.has(provider.trim().toLowerCase());
}

export function isThirdPartyProvider(provider: string): boolean {
  return THIRD_PARTY_SET.has(provider.trim().toLowerCase());
}

export function allowsEndpoint(provider: string): boolean {
  const p = provider.trim().toLowerCase();
  return LOCAL_SET.has(p) || p === 'openai_compat';
}

export function createDefaultCouncilDraft(): CouncilStartDraft {
  return {
    reviewers: COUNCIL_LENSES.map(() => ({
      provider: 'ollama',
      model_id: '',
      endpoint: '',
    })),
    privacy_class: 'local_only',
    allow_paid: false,
    budget: {
      max_tokens_per_reviewer: '',
      max_input_tokens_per_reviewer: '',
      max_total_cost_usd: '',
      ttl_secs: '',
    },
  };
}

function hasControlChars(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code < 0x20 || code === 0x7f) return true;
  }
  return false;
}

function validateModelId(provider: string, modelId: string): string | null {
  if (!modelId || modelId.length > MAX_MODEL_ID_CHARS) {
    return 'Give a model name of 1 to 200 characters.';
  }
  if (hasControlChars(modelId)) {
    return 'The model name must not contain control characters.';
  }
  if (
    modelId.includes('..') ||
    modelId.includes('?') ||
    modelId.includes('#') ||
    modelId.includes('\\') ||
    modelId.includes('%')
  ) {
    return 'The model name must not contain "..", "?", "#", "%" or a backslash.';
  }
  if (provider === 'gemini' && modelId.includes('/')) {
    return "A Gemini model name must not contain '/'.";
  }
  return null;
}

function parseOptionalInt(
  raw: string | number | undefined,
  name: string,
  min: number,
  max: number,
): { ok: true; value?: number } | { ok: false; error: string } {
  if (raw === undefined || raw === null) return { ok: true };
  const s = typeof raw === 'number' ? String(raw) : raw.trim();
  if (s === '') return { ok: true };
  if (!/^-?\d+$/.test(s)) {
    return { ok: false, error: `${name} must be a whole number between ${min} and ${max}.` };
  }
  const n = Number(s);
  if (!Number.isSafeInteger(n) || n < min || n > max) {
    return { ok: false, error: `${name} must be between ${min} and ${max}.` };
  }
  return { ok: true, value: n };
}

function parseOptionalCost(
  raw: string | number | undefined,
): { ok: true; value?: number } | { ok: false; error: string } {
  if (raw === undefined || raw === null) return { ok: true };
  const s = typeof raw === 'number' ? String(raw) : raw.trim();
  if (s === '') return { ok: true };
  const n = Number(s);
  const { minExclusive, max } = BUDGET_BOUNDS.max_total_cost_usd;
  if (!Number.isFinite(n) || n <= minExclusive || n > max) {
    return { ok: false, error: `Max total cost (USD) must be above 0 and at most ${max.toFixed(2)}.` };
  }
  return { ok: true, value: n };
}

export function buildCouncilStartPayload(
  openspecChangeId: string,
  draft: CouncilStartDraft,
): CouncilStartResult {
  const changeId = (openspecChangeId ?? '').trim();
  if (!changeId) {
    return { ok: false, error: 'Open a change first.' };
  }

  const rawPrivacy = (draft.privacy_class ?? 'local_only').trim().toLowerCase();
  if (!PRIVACY_SET.has(rawPrivacy)) {
    return {
      ok: false,
      error: 'Choose a privacy level from the list.',
    };
  }
  const privacyClass = rawPrivacy as CouncilPrivacyClass;

  const allowPaid = draft.allow_paid === true;

  if (!Array.isArray(draft.reviewers) || draft.reviewers.length !== COUNCIL_LENSES.length) {
    return {
      ok: false,
      error: 'Choose all three reviewers: security, architecture and verification.',
    };
  }

  const reviewers: CouncilReviewerPayload[] = [];
  for (let i = 0; i < COUNCIL_LENSES.length; i += 1) {
    const lensLabel = COUNCIL_LENSES[i].label;
    const raw = draft.reviewers[i];
    const provider = (raw?.provider ?? '').trim().toLowerCase();
    const modelId = (raw?.model_id ?? '').trim();
    const endpoint = (raw?.endpoint ?? '').trim();

    if (!provider || !ALL_PROVIDER_SET.has(provider)) {
      return { ok: false, error: `${lensLabel}: choose a provider from the list.` };
    }
    if (!modelId) {
      return { ok: false, error: `${lensLabel}: enter a model name.` };
    }
    const modelErr = validateModelId(provider, modelId);
    if (modelErr) {
      return { ok: false, error: `${lensLabel}: ${modelErr}` };
    }
    if (endpoint && !allowsEndpoint(provider)) {
      return {
        ok: false,
        error: `${lensLabel}: an endpoint URL can only be set for a local engine or openai_compat.`,
      };
    }
    if (provider === 'openai_compat' && !endpoint) {
      return { ok: false, error: `${lensLabel}: openai_compat needs an endpoint URL.` };
    }
    if (endpoint.length > MAX_ENDPOINT_CHARS) {
      return { ok: false, error: `${lensLabel}: the endpoint URL is too long.` };
    }

    const spec: CouncilReviewerPayload = endpoint
      ? { provider, model_id: modelId, endpoint }
      : { provider, model_id: modelId };
    reviewers.push(spec);
  }

  const b = draft.budget ?? {};
  const maxOut = parseOptionalInt(
    b.max_tokens_per_reviewer,
    'Max output tokens per reviewer',
    BUDGET_BOUNDS.max_tokens_per_reviewer.min,
    BUDGET_BOUNDS.max_tokens_per_reviewer.max,
  );
  if (!maxOut.ok) return maxOut;

  const maxIn = parseOptionalInt(
    b.max_input_tokens_per_reviewer,
    'Max input tokens per reviewer',
    BUDGET_BOUNDS.max_input_tokens_per_reviewer.min,
    BUDGET_BOUNDS.max_input_tokens_per_reviewer.max,
  );
  if (!maxIn.ok) return maxIn;

  const maxCost = parseOptionalCost(b.max_total_cost_usd);
  if (!maxCost.ok) return maxCost;

  const ttl = parseOptionalInt(
    b.ttl_secs,
    'Expiry seconds',
    BUDGET_BOUNDS.ttl_secs.min,
    BUDGET_BOUNDS.ttl_secs.max,
  );
  if (!ttl.ok) return ttl;

  const budget: CouncilBudgetPayload = {};
  if (maxOut.value !== undefined) budget.max_tokens_per_reviewer = maxOut.value;
  if (maxIn.value !== undefined) budget.max_input_tokens_per_reviewer = maxIn.value;
  if (maxCost.value !== undefined) budget.max_total_cost_usd = maxCost.value;
  if (ttl.value !== undefined) budget.ttl_secs = ttl.value;

  const payload: CouncilStartPayload = {
    openspec_change_id: changeId,
    reviewers,
    privacy_class: privacyClass,
    allow_paid: allowPaid,
  };
  if (Object.keys(budget).length > 0) {
    payload.budget = budget;
  }

  return { ok: true, payload };
}

export function councilStartStatusMessage(data: { status?: string } | null | undefined): string {
  switch (data?.status) {
    case 'approved':
      return 'Council review finished: approved.';
    case 'not_approved':
      return 'Council review finished: did not approve.';
    case 'stopped':
      return 'Council review stopped before finishing.';
    case 'running':
      return 'Council review started and is still running.';
    case 'interrupted':
      return 'The council review did not finish, so its result is not known.';
    default:
      return 'The answer could not be read, so how the council review ended is not known. Check the result below.';
  }
}
