// Plain-language metadata and payload validation for issuing agent tokens
// (POST /api/principals/agents). Pure helpers with erasable TypeScript so
// Node's built-in test runner can import this module directly.

export const AGENT_DEFAULT_TTL_MINUTES = 60;
export const AGENT_MAX_TTL_MINUTES = 7 * 24 * 60; // 10080 (7 days)
export const MAX_DELEGATION_DEPTH = 3;

export const AGENT_CAPABILITIES = [
  {
    id: 'tools.call',
    label: 'Run built-in tools',
    description: 'Let this agent call allowed tools inside its chat session.',
  },
  {
    id: 'sandbox.exec',
    label: 'Run sandboxed commands',
    description: 'Let this agent run shell commands inside the OS sandbox.',
  },
  {
    id: 'inbox.cards',
    label: 'Send inbox cards',
    description: 'Let this agent post review or approval cards to your inbox.',
  },
  {
    id: 'memory.propose',
    label: 'Propose memory notes',
    description: 'Let this agent suggest memory notes for you to review.',
  },
  {
    id: 'devices',
    label: 'Reserve shared devices',
    description: 'Let this agent claim and release advisory device reservations (e.g. GPU).',
  },
  {
    id: 'egress.proxy',
    label: 'Use approved outside APIs',
    description: 'Let this agent call outside APIs through the credential proxy without seeing the key.',
  },
  {
    id: 'agents.delegate',
    label: 'Create helper tokens',
    description: 'Let this agent issue helper tokens for itself with at most its own rights (also needs helper depth > 0).',
  },
  {
    id: 'pr.requests',
    label: 'Pull request fixes',
    description: 'Read pull request fixes you approved for it, and report back.',
  },
  {
    id: 'agents.team',
    label: 'Team messages',
    description: 'See the other agents of this chat, exchange short messages with them and claim files.',
  },
] as const;

export type AgentCapId = (typeof AGENT_CAPABILITIES)[number]['id'];

export const SANDBOX_MODES = [
  { id: 'read_only', label: 'Read-only (safest)' },
  { id: 'workspace_write', label: 'Workspace write' },
  { id: 'container', label: 'Container (widest)' },
] as const;

export type SandboxModeId = (typeof SANDBOX_MODES)[number]['id'];

export interface IssueAgentDraft {
  agent_id: string;
  session_id: string;
  caps: readonly string[];
  max_sandbox_mode?: string;
  ttl_minutes?: string | number | null;
  max_calls?: string | number | null;
  max_depth?: string | number | null;
}

export interface IssueAgentPayload {
  agent_id: string;
  session_id: string;
  caps: AgentCapId[];
  max_sandbox_mode: SandboxModeId;
  ttl_minutes: number;
  max_calls?: number;
  max_depth: number;
}

export type BuildIssueAgentResult =
  | { ok: true; payload: IssueAgentPayload }
  | { ok: false; error: string };

const KNOWN_CAPS = new Set<string>(AGENT_CAPABILITIES.map((c) => c.id));
const KNOWN_MODES = new Set<string>(SANDBOX_MODES.map((m) => m.id));
const LABEL_RE = /^[A-Za-z0-9._:-]+$/;

function parseStrictInt(raw: string | number): number | null {
  if (typeof raw === 'number') {
    return Number.isInteger(raw) ? raw : null;
  }
  const s = raw.trim();
  if (!/^-?\d+$/.test(s)) return null;
  const n = Number(s);
  return Number.isSafeInteger(n) ? n : null;
}

function isBlank(v: string | number | null | undefined): boolean {
  return v === undefined || v === null || (typeof v === 'string' && v.trim() === '');
}

/**
 * True when helper depth > 0 is requested without the `agents.delegate`
 * capability. Used to show a plain-language note without silently adding caps.
 */
export function needsDelegateCapWarning(
  caps: readonly string[],
  maxDepth: string | number | null | undefined,
): boolean {
  if (isBlank(maxDepth)) return false;
  const d = parseStrictInt(maxDepth as string | number);
  return d !== null && d > 0 && !caps.includes('agents.delegate');
}

/** True when `agents.delegate` is ticked while helper depth is 0 (or blank, which means 0). */
export function needsDelegateDepthNote(
  caps: readonly string[],
  maxDepth: string | number | null | undefined,
): boolean {
  if (!caps.includes('agents.delegate')) return false;
  return isBlank(maxDepth) || parseStrictInt(maxDepth as string | number) === 0;
}

/**
 * Validate the form draft and produce a strict `IssueAgent` request body
 * matching the gateway's `#[serde(deny_unknown_fields)]` schema.
 */
export function buildIssueAgentPayload(draft: IssueAgentDraft): BuildIssueAgentResult {
  const agent_id = draft.agent_id.trim();
  if (agent_id.length < 1 || agent_id.length > 64 || !LABEL_RE.test(agent_id)) {
    return {
      ok: false,
      error: "Agent name must be 1–64 characters using only letters, digits, '.', '_', ':', or '-'.",
    };
  }
  if (agent_id.toLowerCase().startsWith('sub:')) {
    return {
      ok: false,
      error: "Agent name cannot start with 'sub:'. That prefix is reserved for helper agents.",
    };
  }

  const session_id = draft.session_id.trim();
  if (session_id.length < 1 || session_id.length > 128 || !LABEL_RE.test(session_id)) {
    return {
      ok: false,
      error: "Chat session ID must be 1–128 characters using only letters, digits, '.', '_', ':', or '-'.",
    };
  }

  const caps: AgentCapId[] = [];
  for (const cap of draft.caps) {
    if (!KNOWN_CAPS.has(cap)) {
      return { ok: false, error: `Unknown capability: ${cap}.` };
    }
    if (!caps.includes(cap as AgentCapId)) {
      caps.push(cap as AgentCapId);
    }
  }

  const modeRaw = (draft.max_sandbox_mode ?? 'read_only').trim() || 'read_only';
  if (!KNOWN_MODES.has(modeRaw)) {
    return {
      ok: false,
      error: 'Sandbox limit must be read_only, workspace_write, or container.',
    };
  }
  const max_sandbox_mode = modeRaw as SandboxModeId;

  let ttl_minutes = AGENT_DEFAULT_TTL_MINUTES;
  if (!isBlank(draft.ttl_minutes)) {
    const parsed = parseStrictInt(draft.ttl_minutes as string | number);
    if (parsed === null || parsed < 1 || parsed > AGENT_MAX_TTL_MINUTES) {
      return {
        ok: false,
        error: `Lifetime must be a whole number from 1 to ${AGENT_MAX_TTL_MINUTES} minutes.`,
      };
    }
    ttl_minutes = parsed;
  }

  let max_calls: number | undefined;
  if (!isBlank(draft.max_calls)) {
    const parsed = parseStrictInt(draft.max_calls as string | number);
    if (parsed === null || parsed < 1) {
      return {
        ok: false,
        error: 'Call limit must be a whole number of at least 1 (or leave blank for no limit).',
      };
    }
    max_calls = parsed;
  }

  let max_depth = 0;
  if (!isBlank(draft.max_depth)) {
    const parsed = parseStrictInt(draft.max_depth as string | number);
    if (parsed === null || parsed < 0 || parsed > MAX_DELEGATION_DEPTH) {
      return {
        ok: false,
        error: `Helper depth must be a whole number from 0 to ${MAX_DELEGATION_DEPTH}.`,
      };
    }
    max_depth = parsed;
  }

  const payload: IssueAgentPayload = {
    agent_id,
    session_id,
    caps,
    max_sandbox_mode,
    ttl_minutes,
    max_depth,
  };
  if (max_calls !== undefined) {
    payload.max_calls = max_calls;
  }

  return { ok: true, payload };
}
