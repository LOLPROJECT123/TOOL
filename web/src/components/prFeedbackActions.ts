// Pure payload builders and validators for PR feedback (#38).
// Mirrors the gateway's #[serde(deny_unknown_fields)] schemas in
// gateway/src/pr_feedback/mod.rs so Node's built-in test runner can
// import this module directly (erasable TypeScript only).

export const MAX_PR_NUMBER = 1_000_000_000;
export const MAX_COMMENTS = 100;
export const MAX_CHECKS = 200;
export const MAX_RAW_BYTES = 65_536 * 4;
export const MAX_AUTHOR_LOGIN_LEN = 100;
export const MAX_AUTHOR_ASSOC_LEN = 40;
export const MAX_CHECK_NAME_LEN = 1000;
export const MAX_CHECK_CONCLUSION_LEN = 40;
export const MAX_REPO_PART_LEN = 100;
export const MAX_BRANCH_LEN = 200;

export const MERGEABLE_STATES = [
  { value: 'clean', label: 'No conflicts (clean)' },
  { value: 'conflicting', label: 'Merge conflict' },
  { value: 'unknown', label: 'Unknown' },
] as const;

export type MergeableState = (typeof MERGEABLE_STATES)[number]['value'];

export const COMMENT_KINDS = [
  { value: 'review', label: 'Review comment' },
  { value: 'issue', label: 'PR conversation comment' },
  { value: 'review_summary', label: 'Review summary' },
] as const;

export type CommentKind = (typeof COMMENT_KINDS)[number]['value'];

export const CHECK_CONCLUSIONS = [
  { value: 'failure', label: 'Failed' },
  { value: 'timed_out', label: 'Timed out' },
  { value: 'cancelled', label: 'Cancelled' },
  { value: 'action_required', label: 'Action required' },
  { value: 'startup_failure', label: 'Startup failure' },
  { value: 'success', label: 'Passed' },
] as const;

export interface CheckRunPayload {
  name: string;
  conclusion: string;
}

export interface CommentPayload {
  kind: CommentKind;
  author_login: string;
  author_association?: string;
  body: string;
}

export interface LocalGitPayload {
  repo_path: string;
  base_sha: string;
}

export interface SnapshotPayload {
  repo: string;
  pr_number: number;
  head_sha: string;
  branch?: string;
  mergeable?: MergeableState;
  check_runs?: CheckRunPayload[];
  comments?: CommentPayload[];
  local_git?: LocalGitPayload;
}

export interface IngestDraft {
  repo: string;
  pr_number: string | number;
  head_sha: string;
  branch?: string;
  mergeable?: string;
  check_name?: string;
  check_conclusion?: string;
  comment_kind?: string;
  author_login?: string;
  author_association?: string;
  comment_body?: string;
  include_comment?: boolean;
}

export interface FetchDraft {
  repo: string;
  pr_number: string | number;
  session_id: string;
  manifest_id: string;
}

export interface FetchPayload {
  repo: string;
  pr_number: number;
  session_id: string;
  manifest_id: string;
}

export type BuildResult<T> =
  | { ok: true; payload: T }
  | { ok: false; error: string };

const KNOWN_MERGEABLE = new Set<string>(MERGEABLE_STATES.map((m) => m.value));
const KNOWN_COMMENT_KINDS = new Set<string>(COMMENT_KINDS.map((k) => k.value));

const SNAPSHOT_KEYS = new Set([
  'repo',
  'pr_number',
  'head_sha',
  'branch',
  'mergeable',
  'check_runs',
  'comments',
  'local_git',
]);
const CHECK_RUN_KEYS = new Set(['name', 'conclusion']);
const COMMENT_KEYS = new Set(['kind', 'author_login', 'author_association', 'body']);
const LOCAL_GIT_KEYS = new Set(['repo_path', 'base_sha']);

const REPO_PART_RE = /^[A-Za-z0-9._-]+$/;
const SHA_RE = /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/;
const BRANCH_RE = /^[A-Za-z0-9._/-]+$/;

function utf8Bytes(s: string): number {
  return new TextEncoder().encode(s).length;
}

function isPlainObject(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function firstUnknownKey(obj: Record<string, unknown>, allowed: Set<string>): string | null {
  for (const key of Object.keys(obj)) {
    if (!allowed.has(key)) return key;
  }
  return null;
}

function parsePrNumber(raw: string | number): number | null {
  if (typeof raw === 'number') {
    return Number.isInteger(raw) && raw >= 1 && raw <= MAX_PR_NUMBER ? raw : null;
  }
  const s = raw.trim();
  if (!/^\d+$/.test(s)) return null;
  const n = Number(s);
  if (!Number.isSafeInteger(n) || n < 1 || n > MAX_PR_NUMBER) return null;
  return n;
}

/** Matches Rust `valid_repo`: `owner/name` with ASCII alphanumerics, '-', '_', '.'. */
export function isValidRepo(raw: string): boolean {
  const s = raw.trim();
  const slash = s.indexOf('/');
  if (slash <= 0 || s.indexOf('/', slash + 1) !== -1) return false;
  const owner = s.slice(0, slash);
  const name = s.slice(slash + 1);
  const okPart = (p: string) =>
    p.length > 0 && p.length <= MAX_REPO_PART_LEN && p !== '.' && p !== '..' && REPO_PART_RE.test(p);
  return okPart(owner) && okPart(name);
}

/** Matches Rust `is_sha`: 40 or 64 lowercase hex characters. */
export function isCommitSha(raw: string): boolean {
  return SHA_RE.test(raw.trim());
}

/** Matches Rust `valid_branch`. */
export function isValidBranch(raw: string): boolean {
  const s = raw.trim();
  return (
    s.length > 0 &&
    s.length <= MAX_BRANCH_LEN &&
    !s.startsWith('-') &&
    !s.startsWith('/') &&
    !s.endsWith('/') &&
    !s.endsWith('.lock') &&
    !s.includes('..') &&
    !s.includes('//') &&
    BRANCH_RE.test(s)
  );
}

function validateCheckRun(raw: unknown, index: number): BuildResult<CheckRunPayload> {
  if (!isPlainObject(raw)) {
    return { ok: false, error: `Check run #${index + 1} must be an object.` };
  }
  const unknown = firstUnknownKey(raw, CHECK_RUN_KEYS);
  if (unknown) {
    return { ok: false, error: `Check run #${index + 1} has an unknown field: "${unknown}".` };
  }
  if (typeof raw.name !== 'string' || raw.name.trim() === '') {
    return { ok: false, error: `Check run #${index + 1} needs a name.` };
  }
  if (utf8Bytes(raw.name) > MAX_CHECK_NAME_LEN) {
    return { ok: false, error: `Check run #${index + 1} name is too long (max ${MAX_CHECK_NAME_LEN} bytes).` };
  }
  if (typeof raw.conclusion !== 'string' || raw.conclusion.trim() === '') {
    return { ok: false, error: `Check run #${index + 1} needs a conclusion (for example, "failure").` };
  }
  if (utf8Bytes(raw.conclusion) > MAX_CHECK_CONCLUSION_LEN) {
    return {
      ok: false,
      error: `Check run #${index + 1} conclusion is too long (max ${MAX_CHECK_CONCLUSION_LEN} bytes).`,
    };
  }
  return {
    ok: true,
    payload: { name: raw.name.trim(), conclusion: raw.conclusion.trim() },
  };
}

function validateComment(raw: unknown, index: number): BuildResult<CommentPayload> {
  if (!isPlainObject(raw)) {
    return { ok: false, error: `Comment #${index + 1} must be an object.` };
  }
  const unknown = firstUnknownKey(raw, COMMENT_KEYS);
  if (unknown) {
    return { ok: false, error: `Comment #${index + 1} has an unknown field: "${unknown}".` };
  }
  if (typeof raw.kind !== 'string' || !KNOWN_COMMENT_KINDS.has(raw.kind)) {
    return {
      ok: false,
      error: `Comment #${index + 1} kind must be "review", "issue", or "review_summary".`,
    };
  }
  if (typeof raw.author_login !== 'string') {
    return { ok: false, error: `Comment #${index + 1} needs an author_login string.` };
  }
  const author_login = raw.author_login.trim();
  if (utf8Bytes(author_login) > MAX_AUTHOR_LOGIN_LEN) {
    return {
      ok: false,
      error: `Comment #${index + 1} author_login is too long (max ${MAX_AUTHOR_LOGIN_LEN} bytes).`,
    };
  }
  let author_association: string | undefined;
  if (raw.author_association !== undefined) {
    if (typeof raw.author_association !== 'string') {
      return { ok: false, error: `Comment #${index + 1} author_association must be text.` };
    }
    const assoc = raw.author_association.trim();
    if (utf8Bytes(assoc) > MAX_AUTHOR_ASSOC_LEN) {
      return {
        ok: false,
        error: `Comment #${index + 1} author_association is too long (max ${MAX_AUTHOR_ASSOC_LEN} bytes).`,
      };
    }
    if (assoc.length > 0) author_association = assoc;
  }
  if (typeof raw.body !== 'string' || raw.body.trim() === '') {
    return { ok: false, error: `Comment #${index + 1} text cannot be empty.` };
  }
  if (utf8Bytes(raw.body) > MAX_RAW_BYTES) {
    return { ok: false, error: `Comment #${index + 1} text is too large (max ${MAX_RAW_BYTES} bytes).` };
  }

  const payload: CommentPayload = {
    kind: raw.kind as CommentKind,
    author_login,
    body: raw.body.trim(),
  };
  if (author_association !== undefined) {
    payload.author_association = author_association;
  }
  return { ok: true, payload };
}

/**
 * Validate the compact ingest form draft and build a strict `Snapshot`
 * request body matching `POST /api/pr-feedback/ingest`.
 */
export function buildIngestPayload(draft: IngestDraft): BuildResult<SnapshotPayload> {
  const repo = draft.repo.trim();
  if (!isValidRepo(repo)) {
    return {
      ok: false,
      error: "Repository must be owner/name using only letters, digits, '-', '_', or '.'.",
    };
  }

  const pr_number = parsePrNumber(draft.pr_number);
  if (pr_number === null) {
    return {
      ok: false,
      error: `PR number must be a whole number from 1 to ${MAX_PR_NUMBER}.`,
    };
  }

  const head_sha = draft.head_sha.trim();
  if (!isCommitSha(head_sha)) {
    return {
      ok: false,
      error: 'The latest commit must be its full id (40 or 64 characters, 0-9 and a-f).',
    };
  }

  const payload: SnapshotPayload = { repo, pr_number, head_sha };

  const branch = (draft.branch ?? '').trim();
  if (branch.length > 0) {
    if (!isValidBranch(branch)) {
      return {
        ok: false,
        error: "Branch must be a plain branch name (letters, digits, '-', '_', '.', '/').",
      };
    }
    payload.branch = branch;
  }

  const mergeable = (draft.mergeable ?? '').trim();
  if (mergeable.length > 0) {
    if (!KNOWN_MERGEABLE.has(mergeable)) {
      return { ok: false, error: 'Merge state must be clean, conflicting, or unknown.' };
    }
    payload.mergeable = mergeable as MergeableState;
  }

  const checkName = (draft.check_name ?? '').trim();
  const checkConclusion = (draft.check_conclusion ?? '').trim();
  if (checkName.length > 0 || checkConclusion.length > 0) {
    // A result is never filled in for the person: "failed" opens a card.
    if (checkConclusion.length === 0) {
      return { ok: false, error: 'Choose the result of the check, or clear the check name.' };
    }
    const check = validateCheckRun({ name: checkName, conclusion: checkConclusion }, 0);
    if (!check.ok) return check;
    payload.check_runs = [check.payload];
  }

  const commentBody = draft.comment_body ?? '';
  const authorLogin = (draft.author_login ?? '').trim();
  const authorAssoc = (draft.author_association ?? '').trim();
  const wantsComment =
    Boolean(draft.include_comment) ||
    commentBody.trim().length > 0 ||
    authorLogin.length > 0 ||
    authorAssoc.length > 0;

  if (wantsComment) {
    if (commentBody.trim().length === 0) {
      return { ok: false, error: 'Feedback comment text cannot be empty.' };
    }
    const kind = (draft.comment_kind ?? 'review').trim() || 'review';
    const comment = validateComment(
      {
        kind,
        author_login: authorLogin,
        author_association: authorAssoc || undefined,
        body: commentBody,
      },
      0,
    );
    if (!comment.ok) return comment;
    payload.comments = [comment.payload];
  }

  return { ok: true, payload };
}

/**
 * Parse and strictly validate a pasted JSON snapshot for
 * `POST /api/pr-feedback/ingest`, rejecting any unknown fields.
 */
export function parseSnapshotJson(raw: string): BuildResult<SnapshotPayload> {
  const trimmed = raw.trim();
  if (trimmed.length === 0) {
    return { ok: false, error: 'Paste a PR snapshot JSON object first.' };
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(trimmed);
  } catch {
    return { ok: false, error: 'Snapshot JSON could not be parsed. Check commas, quotes, and braces.' };
  }
  if (!isPlainObject(parsed)) {
    return { ok: false, error: 'Snapshot JSON must be an object.' };
  }
  const unknown = firstUnknownKey(parsed, SNAPSHOT_KEYS);
  if (unknown) {
    return { ok: false, error: `Snapshot has an unknown field: "${unknown}".` };
  }

  if (typeof parsed.repo !== 'string' || !isValidRepo(parsed.repo)) {
    return {
      ok: false,
      error: "repo must be owner/name using only letters, digits, '-', '_', or '.'.",
    };
  }
  if (typeof parsed.pr_number !== 'number' || parsePrNumber(parsed.pr_number) === null) {
    return {
      ok: false,
      error: `pr_number must be a whole number from 1 to ${MAX_PR_NUMBER}.`,
    };
  }
  if (typeof parsed.head_sha !== 'string' || !isCommitSha(parsed.head_sha)) {
    return {
      ok: false,
      error: 'head_sha must be a full commit id (40 or 64 lowercase hex characters).',
    };
  }

  const payload: SnapshotPayload = {
    repo: parsed.repo.trim(),
    pr_number: parsed.pr_number,
    head_sha: parsed.head_sha.trim(),
  };

  if (parsed.branch !== undefined && parsed.branch !== null) {
    if (typeof parsed.branch !== 'string' || !isValidBranch(parsed.branch)) {
      return {
        ok: false,
        error: "branch must be a plain branch name (letters, digits, '-', '_', '.', '/').",
      };
    }
    payload.branch = parsed.branch.trim();
  }

  if (parsed.mergeable !== undefined && parsed.mergeable !== null) {
    if (typeof parsed.mergeable !== 'string' || !KNOWN_MERGEABLE.has(parsed.mergeable)) {
      return { ok: false, error: 'mergeable must be "clean", "conflicting", or "unknown".' };
    }
    payload.mergeable = parsed.mergeable as MergeableState;
  }

  if (parsed.check_runs !== undefined) {
    if (!Array.isArray(parsed.check_runs)) {
      return { ok: false, error: 'check_runs must be a list.' };
    }
    if (parsed.check_runs.length > MAX_CHECKS) {
      return { ok: false, error: `At most ${MAX_CHECKS} checks per snapshot.` };
    }
    const check_runs: CheckRunPayload[] = [];
    for (let i = 0; i < parsed.check_runs.length; i += 1) {
      const check = validateCheckRun(parsed.check_runs[i], i);
      if (!check.ok) return check;
      check_runs.push(check.payload);
    }
    payload.check_runs = check_runs;
  }

  if (parsed.comments !== undefined) {
    if (!Array.isArray(parsed.comments)) {
      return { ok: false, error: 'comments must be a list.' };
    }
    if (parsed.comments.length > MAX_COMMENTS) {
      return { ok: false, error: `At most ${MAX_COMMENTS} comments per snapshot.` };
    }
    const comments: CommentPayload[] = [];
    for (let i = 0; i < parsed.comments.length; i += 1) {
      const comment = validateComment(parsed.comments[i], i);
      if (!comment.ok) return comment;
      comments.push(comment.payload);
    }
    payload.comments = comments;
  }

  if (parsed.local_git !== undefined && parsed.local_git !== null) {
    if (!isPlainObject(parsed.local_git)) {
      return { ok: false, error: 'local_git must be an object.' };
    }
    const unknownGit = firstUnknownKey(parsed.local_git, LOCAL_GIT_KEYS);
    if (unknownGit) {
      return { ok: false, error: `local_git has an unknown field: "${unknownGit}".` };
    }
    if (typeof parsed.local_git.repo_path !== 'string' || parsed.local_git.repo_path.trim() === '') {
      return { ok: false, error: 'local_git.repo_path cannot be empty.' };
    }
    if (typeof parsed.local_git.base_sha !== 'string' || !isCommitSha(parsed.local_git.base_sha)) {
      return { ok: false, error: 'local_git.base_sha must be a full commit id (40 or 64 lowercase hex characters).' };
    }
    payload.local_git = {
      repo_path: parsed.local_git.repo_path.trim(),
      base_sha: parsed.local_git.base_sha.trim(),
    };
  }

  return { ok: true, payload };
}

export interface AgentProgressItem {
  action?: string | null;
  status?: string;
  route_to?: string;
  agent_read_at?: string | null;
  agent_state?: string | null;
  agent_state_at?: string | null;
  agent_commit?: string | null;
}

function when(at: unknown): string {
  const time = typeof at === 'string' ? new Date(at) : null;
  return time && !Number.isNaN(time.getTime()) ? time.toLocaleString() : 'time not known';
}

/**
 * What became of an approved "ask the agent to fix it" request, or null for
 * any other item. The agent's word is shown as its word; anything not
 * understood is "not known".
 */
export function agentProgress(it: AgentProgressItem): string | null {
  if (it.action !== 'ask_agent_to_fix' || it.status !== 'approved' || !it.route_to?.startsWith('agent:')) return null;
  const unknown = 'What the agent has done with this is not known';
  const { agent_state: state, agent_read_at: read } = it;
  if (state === null) {
    if (read === null) return 'Waiting for the agent to read it';
    return typeof read === 'string' ? `The agent has read it (${when(read)})` : unknown;
  }
  const at = when(it.agent_state_at);
  if (state === 'working') return `The agent says it is working on it (${at})`;
  if (state === 'could_not') return `The agent says it could not do it (${at})`;
  if (state === 'done') {
    const commit = typeof it.agent_commit === 'string' && it.agent_commit ? `, commit ${it.agent_commit.slice(0, 12)}` : '';
    return `The agent says it is done (not checked by TOOL)${commit} (${at})`;
  }
  return unknown;
}

export interface WorkingAgent {
  id: string;
  agent_id: string;
  /** Null when TOOL did not say what the token may do. */
  mayRead: boolean | null;
}

/** The agent tokens that still work, from the rows of `GET /api/principals`. */
export function workingAgents(rows: readonly unknown[]): WorkingAgent[] {
  return rows.flatMap((row) => {
    if (!isPlainObject(row) || row.kind !== 'agent' || row.active !== true) return [];
    if (typeof row.id !== 'string' || typeof row.agent_id !== 'string') return [];
    return [{ id: row.id, agent_id: row.agent_id, mayRead: Array.isArray(row.caps) ? row.caps.includes('pr.requests') : null }];
  });
}

/** One choice in "Send to an agent". A shared name gets the start of the id. */
export function agentChoice(agent: WorkingAgent, all: readonly WorkingAgent[]): string {
  const shared = all.some((other) => other.id !== agent.id && other.agent_id === agent.agent_id);
  const name = shared ? `${agent.agent_id} (${agent.id.slice(0, 8)})` : agent.agent_id;
  if (agent.mayRead === null) return `${name}: not known whether it may read fix requests`;
  return agent.mayRead
    ? `${name}: may read fix requests`
    : `${name}: may not read fix requests (needs the Pull request fixes permission)`;
}

/**
 * Validate the fetch form draft and build a strict `FetchReq` request body
 * matching `POST /api/pr-feedback/fetch`.
 */
export function buildFetchPayload(draft: FetchDraft): BuildResult<FetchPayload> {
  const repo = draft.repo.trim();
  if (!isValidRepo(repo)) {
    return {
      ok: false,
      error: "Repository must be owner/name using only letters, digits, '-', '_', or '.'.",
    };
  }

  const pr_number = parsePrNumber(draft.pr_number);
  if (pr_number === null) {
    return {
      ok: false,
      error: `PR number must be a whole number from 1 to ${MAX_PR_NUMBER}.`,
    };
  }

  const session_id = draft.session_id.trim();
  if (session_id.length === 0) {
    return { ok: false, error: 'Chat session ID is required so privacy rules can be checked.' };
  }

  const manifest_id = draft.manifest_id.trim();
  if (manifest_id.length === 0) {
    return {
      ok: false,
      error: 'Enter the ID of your approved network entry for api.github.com.',
    };
  }

  return {
    ok: true,
    payload: { repo, pr_number, session_id, manifest_id },
  };
}
