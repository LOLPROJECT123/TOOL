// Pure normalization, filtering, and validation helpers for the mobile Plugins screen.

import { answerLost } from '../shell/reach.ts';

export type PluginTab = 'skills' | 'adapters' | 'tools';

export interface SkillVersionSummary {
  id: string;
  version_no: number | null;
  state: 'candidate' | 'approved' | 'rejected' | 'unknown';
  blocked: boolean | null;
  block_count: number | null;
  warn_count: number | null;
  description: string;
  commit: string;
  license: string;
  created_at: string;
}

export interface SkillPack {
  name: string;
  active_version_id: string | null;
  versions: SkillVersionSummary[];
  approx_tokens: number | null;
  eval_status: string | null;
}

export interface SkillFinding {
  code: string;
  severity: 'block' | 'warn';
  path: string;
  line: number | null;
  message: string;
}

export interface SkillFile {
  path: string;
  sha256: string;
  size: number | null;
  body: string;
}

export interface SkillVersionChanges {
  against_version_id: string | null;
  added: string[];
  removed: string[];
  changed: string[];
}

export interface SkillVersionDetail {
  id: string;
  name: string;
  version_no: number | null;
  description: string;
  source_repo: string;
  source_path: string;
  commit: string;
  license: string;
  license_basis: string;
  content_sha256: string;
  findings_sha256: string;
  scan_version: number | null;
  findings: SkillFinding[];
  findingsReadable: boolean;
  hasBlockingFinding: boolean;
  files: SkillFile[];
  filesReadable: boolean;
  changes: SkillVersionChanges;
  blocked: boolean | null;
  state: 'candidate' | 'approved' | 'rejected' | 'unknown';
  active: boolean;
  origin: string;
  approx_tokens: number | null;
  eval_status: string | null;
  imported_by: string;
  decided_by: string | null;
  created_at: string;
  decided_at: string | null;
}

export interface LockedFile {
  path: string;
  sha256: string;
}

export interface LockedSkill {
  name: string;
  source_repo: string;
  source_path: string;
  commit: string;
  license: string;
  content_sha256: string;
  files: LockedFile[];
}

export interface Lockfile {
  lockfile_version: number;
  skills: LockedSkill[];
}

export interface LockCheckResult {
  matches: boolean;
  missing: string[];
  extra: string[];
  changed: string[];
}

export interface AdapterItem {
  row_id: number | null;
  name: string;
  version_no: number | null;
  damaged: boolean | null;
  blocked: boolean | null;
  problem: string | null;
  problemKnown: boolean;
  declared_rank: number | null;
  detected_rank: number | null;
  served_as: string[];
  manifest_sha256: string;
  adapter_sha256: string;
  base_sha256: string | null;
  created_at: string;
  eval_status: string | null;
}

export interface McpTool {
  name: string;
  description: string;
  protocol: string;
  model: string | null;
  permission_mode: string | null;
  max_budget_usd: number | null;
}

export interface ImportFormInput {
  repo_path: string;
  commit: string;
  path: string;
  own_work: boolean;
  expected_content_sha256: string;
}

export interface ImportPayload {
  repo_path: string;
  commit: string;
  path: string;
  own_work: boolean;
  expected_content_sha256?: string;
}

export interface ImportResult {
  version_id: string;
  name: string;
  content_sha256: string;
  existing: boolean;
  earlier_rejected: boolean;
}

export type ParseResult<T> = { ok: true; value: T } | { ok: false; error: string };

const isRecord = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);

const asString = (v: unknown): string | null => (typeof v === 'string' ? v : null);

const asBoolean = (v: unknown): boolean | null => (typeof v === 'boolean' ? v : null);

const asFiniteNumber = (v: unknown): number | null =>
  typeof v === 'number' && Number.isFinite(v) ? v : null;

const asStringArray = (v: unknown): string[] =>
  Array.isArray(v) ? v.filter((item): item is string => typeof item === 'string') : [];

const asSkillState = (v: unknown): SkillVersionSummary['state'] =>
  v === 'candidate' || v === 'approved' || v === 'rejected' ? v : 'unknown';

export function parseSkillPacks(
  raw: unknown,
): ParseResult<{ packs: SkillPack[]; evalStatus: string | null; unreadableCount: number }> {
  if (!isRecord(raw) || !Array.isArray(raw.skills)) {
    return { ok: false, error: 'Could not read the skill packs list.' };
  }
  const packs: SkillPack[] = [];
  let unreadableCount = 0;
  for (const entry of raw.skills) {
    if (!isRecord(entry)) {
      unreadableCount += 1;
      continue;
    }
    const name = asString(entry.name);
    if (!name) {
      unreadableCount += 1;
      continue;
    }
    const rawVersions = Array.isArray(entry.versions) ? entry.versions : [];
    const versions: SkillVersionSummary[] = [];
    for (const v of rawVersions) {
      if (!isRecord(v)) {
        unreadableCount += 1;
        continue;
      }
      const id = asString(v.id);
      if (!id) {
        unreadableCount += 1;
        continue;
      }
      versions.push({
        id,
        version_no: asFiniteNumber(v.version_no),
        state: asSkillState(v.state),
        blocked: asBoolean(v.blocked),
        block_count: asFiniteNumber(v.block_count),
        warn_count: asFiniteNumber(v.warn_count),
        description: asString(v.description) ?? '',
        commit: asString(v.commit) ?? '',
        license: asString(v.license) ?? '',
        created_at: asString(v.created_at) ?? '',
      });
    }
    packs.push({
      name,
      active_version_id: asString(entry.active_version_id),
      versions,
      approx_tokens: asFiniteNumber(entry.approx_tokens),
      eval_status: asString(entry.eval_status),
    });
  }
  return {
    ok: true,
    value: {
      packs,
      evalStatus: asString(raw.eval_status),
      unreadableCount,
    },
  };
}

export function parseSkillVersionDetail(raw: unknown): ParseResult<SkillVersionDetail> {
  if (!isRecord(raw)) {
    return { ok: false, error: 'Could not read this skill pack version.' };
  }
  const id = asString(raw.id);
  const name = asString(raw.name);
  const contentSha = asString(raw.content_sha256);
  const findingsSha = asString(raw.findings_sha256);
  if (!id || !name || !contentSha || !findingsSha) {
    return { ok: false, error: 'This skill pack version is missing required integrity fields.' };
  }

  let findingsReadable = Array.isArray(raw.findings);
  const findings: SkillFinding[] = [];
  if (Array.isArray(raw.findings)) {
    for (const f of raw.findings) {
      if (!isRecord(f)) {
        findingsReadable = false;
        continue;
      }
      const code = asString(f.code);
      const sev = f.severity;
      const path = asString(f.path);
      const message = asString(f.message);
      if (!code || (sev !== 'block' && sev !== 'warn') || path === null || message === null) {
        findingsReadable = false;
        continue;
      }
      findings.push({ code, severity: sev, path, line: asFiniteNumber(f.line), message });
    }
  }

  let filesReadable = Array.isArray(raw.files);
  const files: SkillFile[] = [];
  if (Array.isArray(raw.files)) {
    for (const f of raw.files) {
      if (!isRecord(f)) {
        filesReadable = false;
        continue;
      }
      const path = asString(f.path);
      const body = asString(f.body);
      if (!path || body === null) {
        filesReadable = false;
        continue;
      }
      files.push({
        path,
        sha256: asString(f.sha256) ?? '',
        size: asFiniteNumber(f.size),
        body,
      });
    }
  }

  const rawChanges = isRecord(raw.changes) ? raw.changes : {};
  const hasBlockingFinding = findings.some((f) => f.severity === 'block');

  return {
    ok: true,
    value: {
      id,
      name,
      version_no: asFiniteNumber(raw.version_no),
      description: asString(raw.description) ?? '',
      source_repo: asString(raw.source_repo) ?? '',
      source_path: asString(raw.source_path) ?? '',
      commit: asString(raw.commit) ?? '',
      license: asString(raw.license) ?? '',
      license_basis: asString(raw.license_basis) ?? '',
      content_sha256: contentSha,
      findings_sha256: findingsSha,
      scan_version: asFiniteNumber(raw.scan_version),
      findings,
      findingsReadable,
      hasBlockingFinding,
      files,
      filesReadable,
      changes: {
        against_version_id: asString(rawChanges.against_version_id),
        added: asStringArray(rawChanges.added),
        removed: asStringArray(rawChanges.removed),
        changed: asStringArray(rawChanges.changed),
      },
      blocked: asBoolean(raw.blocked),
      state: asSkillState(raw.state),
      active: raw.active === true,
      origin: asString(raw.origin) ?? 'unknown',
      approx_tokens: asFiniteNumber(raw.approx_tokens),
      eval_status: asString(raw.eval_status),
      imported_by: asString(raw.imported_by) ?? '',
      decided_by: asString(raw.decided_by),
      created_at: asString(raw.created_at) ?? '',
      decided_at: asString(raw.decided_at),
    },
  };
}

export function canApproveVersion(detail: SkillVersionDetail): { allowed: boolean; reason: string | null } {
  if (detail.state !== 'candidate') {
    return { allowed: false, reason: null };
  }
  if (detail.blocked === null) {
    return {
      allowed: false,
      reason: 'Could not read whether this version is blocked. Approval is disabled.',
    };
  }
  if (detail.blocked || detail.hasBlockingFinding) {
    return {
      allowed: false,
      reason: 'This version is blocked and can only be rejected.',
    };
  }
  if (!detail.findingsReadable) {
    return {
      allowed: false,
      reason: 'Could not read the scan findings. Approval is disabled.',
    };
  }
  if (!detail.filesReadable) {
    return {
      allowed: false,
      reason: 'Could not read the skill files. Approval is disabled.',
    };
  }
  return { allowed: true, reason: null };
}

export function isCurrentDetailRequest(
  requestSeq: number,
  activeSeq: number,
  requestVersionId: string,
  openVersionId: string | null,
): boolean {
  return requestSeq === activeSeq && openVersionId !== null && requestVersionId === openVersionId;
}

/**
 * The result of an action belongs in the open sheet when that sheet shows the
 * same version, even if it was closed and opened again in the meantime.
 */
export function resultBelongsInSheet(actionVersionId: string | null, openVersionId: string | null): boolean {
  return actionVersionId !== null && actionVersionId === openVersionId;
}

/** Names one import request: the thing that is busy. */
export function importKey(input: Pick<ImportFormInput, 'repo_path' | 'commit' | 'path'>): string {
  return [input.repo_path.trim(), input.commit.trim().toLowerCase(), input.path.trim()].join('\n');
}

/** Failures that stay on the page, one per thing. */
export type Failures = Record<string, string>;

export function withFailure(failures: Failures, key: string, text: string): Failures {
  return { ...failures, [key]: text };
}

export function importFailureText(repoPath: string, message: string): string {
  return `Could not import from ${repoPath.trim()}: ${message}`;
}

/** A successful import settles the failures of that repository, not of others. */
export function withoutRepoFailures(failures: Failures, repoPath: string): Failures {
  const prefix = `${repoPath.trim()}\n`;
  return Object.fromEntries(Object.entries(failures).filter(([key]) => !key.startsWith(prefix)));
}

/** What the page says about a pack: at most one message each. */
export interface PackMessage {
  text: string;
  failed: boolean;
}
export type PackMessages = Record<string, PackMessage>;

/** A new action or result replaces the pack's message; `null` only takes it away. */
export function packSays(all: PackMessages, name: string, message: PackMessage | null): PackMessages {
  if (message === null && !(name in all)) return all;
  const next = { ...all };
  delete next[name];
  if (message) next[name] = message;
  return next;
}

/** Refresh takes away what worked and keeps what failed. */
export function failedPackMessages(all: PackMessages): PackMessages {
  return Object.fromEntries(Object.entries(all).filter(([, m]) => m.failed));
}

/**
 * Use and Disable of one pack share this, whichever version and wherever
 * started: a late answer must not speak over a newer action.
 */
export const packBusyKey = (name: string): string => `use:${name}`;

/** Takes the thing if it is free. */
export function claim(busy: Set<string>, key: string): boolean {
  if (busy.has(key)) return false;
  busy.add(key);
  return true;
}

/** What a failed Use or Disable says; `version` is null for Disable. */
export function packChangeFailed(name: string, version: string | null, lost: boolean): string {
  if (version === null) return lost ? `Could not confirm that ${name} is disabled` : `Could not disable ${name}`;
  return lost ? `Could not confirm that ${name} now uses ${version}` : `Could not use ${version} of ${name}`;
}

export function actionFailedText(what: string, message: string): string {
  return `${what}: ${message}`;
}

/**
 * After a Use or Disable that failed. If it may have happened all the same, the
 * list and the open version are read first, so that one message says all that
 * is known.
 */
export async function sayFailedSwitch(
  failure: { name: string; version: string | null; status: number | null; said: string },
  calls: {
    /** Whether the screen is still there. */
    here: () => boolean;
    /** False: the list could not be read. */
    readList: () => Promise<boolean>;
    reopen: () => Promise<void>;
    say: (text: string) => void;
  },
): Promise<void> {
  if (!calls.here()) return;
  const lost = answerLost(failure.status);
  let listRead = true;
  if (lost) {
    listRead = await calls.readList();
    if (!calls.here()) return;
    await calls.reopen();
    if (!calls.here()) return;
  }
  const text = actionFailedText(packChangeFailed(failure.name, failure.version, lost), failure.said);
  calls.say(listRead ? text : `${text.replace(/\.?$/, '.')} The list could not be read again.`);
}

/** A read overtaken by a newer one answers what the newer one answers. */
export function newestRead() {
  let count = 0;
  let latest = Promise.resolve(false);
  return (read: () => Promise<boolean>): Promise<boolean> => {
    const mine = ++count;
    latest = read().then((ok) => (mine === count ? ok : latest));
    return latest;
  };
}

export function canAutoOpenImported(openVersionId: string | null, lockOpen: boolean): boolean {
  return openVersionId === null && !lockOpen;
}

export function parseLockfile(raw: unknown): ParseResult<Lockfile> {
  if (!isRecord(raw) || raw.lockfile_version !== 1 || !Array.isArray(raw.skills)) {
    return { ok: false, error: 'Could not read the lockfile (expected lockfile_version 1).' };
  }
  const skills: LockedSkill[] = [];
  for (const s of raw.skills) {
    if (!isRecord(s)) {
      return { ok: false, error: 'The lockfile contains an unreadable skill entry.' };
    }
    const name = asString(s.name);
    const source_repo = asString(s.source_repo);
    const source_path = asString(s.source_path);
    const commit = asString(s.commit);
    const license = asString(s.license);
    const content_sha256 = asString(s.content_sha256);
    if (!name || source_repo === null || source_path === null || !commit || license === null || !content_sha256) {
      return { ok: false, error: 'The lockfile is missing required skill metadata.' };
    }
    if (!Array.isArray(s.files)) {
      return { ok: false, error: `The lockfile files list for "${name}" could not be read.` };
    }
    const files: LockedFile[] = [];
    for (const f of s.files) {
      if (!isRecord(f)) {
        return { ok: false, error: `The lockfile has an unreadable file entry in "${name}".` };
      }
      const path = asString(f.path);
      const sha256 = asString(f.sha256);
      if (!path || !sha256) {
        return { ok: false, error: `The lockfile is missing a file path or hash in "${name}".` };
      }
      files.push({ path, sha256 });
    }
    skills.push({ name, source_repo, source_path, commit, license, content_sha256, files });
  }
  return { ok: true, value: { lockfile_version: 1, skills } };
}

export function parseLockCheckResult(raw: unknown): ParseResult<LockCheckResult> {
  if (!isRecord(raw) || typeof raw.matches !== 'boolean') {
    return { ok: false, error: 'Could not read the lockfile check result.' };
  }
  return {
    ok: true,
    value: {
      matches: raw.matches,
      missing: asStringArray(raw.missing),
      extra: asStringArray(raw.extra),
      changed: asStringArray(raw.changed),
    },
  };
}

export function parseAdapters(
  raw: unknown,
): ParseResult<{ adapters: AdapterItem[]; evalStatus: string | null; unreadableCount: number }> {
  if (!isRecord(raw) || !Array.isArray(raw.adapters)) {
    return { ok: false, error: 'Could not read the LoRA adapters list.' };
  }
  const adapters: AdapterItem[] = [];
  let unreadableCount = 0;
  for (const a of raw.adapters) {
    if (!isRecord(a)) {
      unreadableCount += 1;
      continue;
    }
    const rawName = asString(a.name);
    const hasProblemField = Object.prototype.hasOwnProperty.call(a, 'problem');
    const problemKnown = hasProblemField && (a.problem === null || typeof a.problem === 'string');
    const problem = asString(a.problem);
    const name = rawName && rawName.trim() ? rawName : 'Unnamed record';
    if (!rawName || !rawName.trim()) {
      unreadableCount += 1;
    }
    adapters.push({
      row_id: asFiniteNumber(a.row_id),
      name,
      version_no: asFiniteNumber(a.version_no),
      damaged: asBoolean(a.damaged),
      blocked: asBoolean(a.blocked),
      problem,
      problemKnown,
      declared_rank: asFiniteNumber(a.declared_rank),
      detected_rank: asFiniteNumber(a.detected_rank),
      served_as: asStringArray(a.served_as),
      manifest_sha256: asString(a.manifest_sha256) ?? '',
      adapter_sha256: asString(a.adapter_sha256) ?? '',
      base_sha256: asString(a.base_sha256),
      created_at: asString(a.created_at) ?? '',
      eval_status: asString(a.eval_status),
    });
  }
  return {
    ok: true,
    value: {
      adapters,
      evalStatus: asString(raw.eval_status),
      unreadableCount,
    },
  };
}

export type AdapterStatusKind = 'damaged' | 'blocked' | 'problem' | 'ok' | 'unknown';

export function adapterStatus(adapter: AdapterItem): { kind: AdapterStatusKind; label: string } {
  if (adapter.damaged === true) return { kind: 'damaged', label: 'Damaged' };
  if (adapter.blocked === true) return { kind: 'blocked', label: 'Blocked' };
  if (adapter.problem) return { kind: 'problem', label: 'Needs attention' };
  if (adapter.damaged === false && adapter.blocked === false && adapter.problemKnown) {
    return { kind: 'ok', label: 'No problem found' };
  }
  return { kind: 'unknown', label: 'Unknown' };
}

export function parseMcpTools(
  raw: unknown,
): ParseResult<{ tools: McpTool[]; protocol: string | null; toolCount: number | null; unreadableCount: number }> {
  if (!isRecord(raw) || !Array.isArray(raw.tools)) {
    return { ok: false, error: 'Could not read the agent descriptions list.' };
  }
  const tools: McpTool[] = [];
  let unreadableCount = 0;
  for (const t of raw.tools) {
    if (!isRecord(t)) {
      unreadableCount += 1;
      continue;
    }
    const name = asString(t.name);
    if (!name) {
      unreadableCount += 1;
      continue;
    }
    tools.push({
      name,
      description: asString(t.description) ?? '',
      protocol: asString(t.protocol) ?? '',
      model: asString(t.model),
      permission_mode: asString(t.permission_mode),
      max_budget_usd: asFiniteNumber(t.max_budget_usd),
    });
  }
  return {
    ok: true,
    value: {
      tools,
      protocol: asString(raw.protocol),
      toolCount: asFiniteNumber(raw.tool_count),
      unreadableCount,
    },
  };
}

export function parseImportResult(raw: unknown): ParseResult<ImportResult> {
  if (!isRecord(raw)) {
    return { ok: false, error: 'Could not read the import result.' };
  }
  const version_id = asString(raw.version_id);
  const name = asString(raw.name);
  const content_sha256 = asString(raw.content_sha256);
  if (!version_id || !name || !content_sha256) {
    return { ok: false, error: 'The import response is missing version details.' };
  }
  return {
    ok: true,
    value: {
      version_id,
      name,
      content_sha256,
      existing: raw.existing === true,
      earlier_rejected: raw.earlier_rejected === true,
    },
  };
}

export type SkillPackStatus = 'active' | 'pending' | 'blocked' | 'disabled';

export function pickActiveVersion(pack: SkillPack): SkillVersionSummary | null {
  if (!pack.active_version_id) return null;
  return pack.versions.find((v) => v.id === pack.active_version_id) ?? null;
}

export function pickPendingVersion(pack: SkillPack): SkillVersionSummary | null {
  return pack.versions.find((v) => v.state === 'candidate' && v.blocked !== true) ?? null;
}

export function pickRecommendedActivateVersion(pack: SkillPack): SkillVersionSummary | null {
  if (pack.active_version_id) return null;
  return pack.versions.find((v) => v.state === 'approved' && v.blocked === false) ?? null;
}

/** Single coherent version for card description and license: active -> recommended -> newest. */
export function pickCardDisplayVersion(pack: SkillPack): SkillVersionSummary | null {
  return pickActiveVersion(pack) ?? pickRecommendedActivateVersion(pack) ?? pack.versions[0] ?? null;
}

export function pluralize(count: number, singular: string, plural: string): string {
  return count === 1 ? `1 ${singular}` : `${count} ${plural}`;
}

export function needsFullLayoutHint(problem: string | null): boolean {
  if (!problem) return false;
  return /re-?check|remove it/i.test(problem);
}

export function skillPackStatus(pack: SkillPack): SkillPackStatus {
  if (pack.active_version_id) return 'active';
  const latest = pack.versions[0];
  if (!latest) return 'disabled';
  if (latest.state === 'candidate') return latest.blocked === true ? 'blocked' : 'pending';
  if (latest.blocked === true) return 'blocked';
  return 'disabled';
}

export function statusLabel(status: SkillPackStatus): string {
  switch (status) {
    case 'active':
      return 'In use';
    case 'pending':
      return 'Waiting for review';
    case 'blocked':
      return 'Blocked';
    case 'disabled':
      return 'Not in use';
  }
}

export function versionStateLabel(state: SkillVersionSummary['state'], blocked: boolean | null, active: boolean): string {
  if (active) return 'In use';
  if (blocked === true) return 'Blocked';
  switch (state) {
    case 'candidate':
      return 'Waiting for review';
    case 'approved':
      return 'Approved';
    case 'rejected':
      return 'Rejected';
    default:
      return 'Unknown';
  }
}

export function originLabel(origin: string): string {
  if (origin === 'own_work') return 'My own work';
  if (origin === 'third_party') return "Someone else's work";
  return origin || 'Unknown';
}

export function filterByQuery<T>(
  items: T[],
  query: string,
  fields: (item: T) => Array<string | null | undefined>,
): T[] {
  const needle = query.trim().toLowerCase();
  if (!needle) return items;
  return items.filter((item) =>
    fields(item).some((field) => typeof field === 'string' && field.toLowerCase().includes(needle)),
  );
}

export function updateImportField<K extends keyof ImportFormInput>(
  form: ImportFormInput,
  field: K,
  value: ImportFormInput[K],
): ImportFormInput {
  const next: ImportFormInput = { ...form, [field]: value };
  // Reset own-work confirmation whenever the source coordinates change.
  if (field === 'repo_path' || field === 'commit' || field === 'path') {
    next.own_work = false;
  }
  return next;
}

const COMMIT_RE = /^[0-9a-f]{40}([0-9a-f]{24})?$/i;
const SHA256_RE = /^[0-9a-f]{64}$/;

export function validateImportForm(input: ImportFormInput): ParseResult<ImportPayload> {
  const repo_path = input.repo_path.trim();
  const commit = input.commit.trim().toLowerCase();
  const path = input.path.trim();
  const expected = input.expected_content_sha256.trim().toLowerCase();

  if (!repo_path) {
    return { ok: false, error: 'Enter the local repository path.' };
  }
  if (repo_path.includes('..')) {
    return { ok: false, error: 'Repository path cannot contain "..".' };
  }
  if (!COMMIT_RE.test(commit)) {
    return { ok: false, error: 'Enter a full commit id (40 or 64 hex characters).' };
  }
  if (path && (path.startsWith('/') || path.includes('..'))) {
    return { ok: false, error: 'Skill folder path must be relative and cannot contain "..".' };
  }
  if (expected && !SHA256_RE.test(expected)) {
    return { ok: false, error: 'Expected content hash must be 64 lowercase hex characters.' };
  }

  const payload: ImportPayload = {
    repo_path,
    commit,
    path,
    own_work: input.own_work,
  };
  if (expected) {
    payload.expected_content_sha256 = expected;
  }
  return { ok: true, value: payload };
}

export function shortHash(hash: string | null | undefined, len = 10): string {
  if (!hash) return 'Unreadable';
  return hash.length <= len ? hash : `${hash.slice(0, len)}…`;
}

export function formatTokens(tokens: number | null): string {
  if (tokens === null) return 'Unreadable';
  return `about ${tokens.toLocaleString()} tokens`;
}

export function formatNumber(value: number | null): string {
  if (value === null) return 'Unreadable';
  return String(value);
}

export function formatRank(value: number | null): string {
  if (value === null) return 'Not detected';
  return String(value);
}

export function formatBudget(usd: number | null): string {
  if (usd === null) return 'Unreadable';
  return `$${usd.toFixed(2)}`;
}
