// Pure parsing, validation, and diff classification helpers for the mobile Code screen.
// No DOM or browser globals so Node unit tests can import this module directly.

export type CodeSegment = 'worktrees' | 'changes' | 'reviews';

export interface WorktreeInfo {
  task_id: string;
  path: string;
  branch: string;
  head: string;
  dirty_files: number | null;
  is_main: boolean;
  notice?: string;
}

export interface WorktreeDiff {
  task_id: string;
  path: string;
  stat: string;
  diff: string;
  changed_files: string[];
  notice?: string;
}

export interface OpenSpecChangeEntry {
  change_id: string;
  session_id: string;
  title: string;
  state: string;
  approval_status: string;
  updated_at: string;
  created_at: string;
}

export interface PrFeedbackItem {
  id: string;
  repo: string;
  pr_number: number;
  head_sha: string;
  source_kind: string;
  author_login: string;
  author_assoc: string;
  body_redacted: string;
  flags: string[];
  item_class: string;
  status: string;
  outdated: boolean;
  untrusted_notice: string;
  created_at: string;
}

export interface CheckpointItem {
  id: string;
  session_id: string;
  label: string;
  event_count: number | null;
  git_head: string | null;
  workspace_path: string | null;
  created_at: string;
}

export type ParseResult<T> = { ok: true; value: T } | { ok: false; error: string };

export type DiffLineKind = 'meta' | 'hunk' | 'add' | 'del' | 'context';

export interface DiffLine {
  number: number;
  kind: DiffLineKind;
  text: string;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function nonNegIntOrNull(value: unknown): number | null {
  return typeof value === 'number' && Number.isInteger(value) && value >= 0 ? value : null;
}

function optionalString(value: unknown): string | undefined {
  return typeof value === 'string' && value.length > 0 ? value : undefined;
}

export function parseWorktrees(data: unknown): ParseResult<WorktreeInfo[]> {
  if (!isRecord(data) || !Array.isArray(data.worktrees)) {
    return { ok: false, error: 'Could not read worktrees from the gateway.' };
  }
  const result: WorktreeInfo[] = [];
  for (const item of data.worktrees) {
    if (!isRecord(item)) {
      return { ok: false, error: 'Received an unreadable worktree entry.' };
    }
    const taskId = item.task_id;
    const branch = item.branch;
    const path = item.path;
    const head = item.head;
    if (typeof taskId !== 'string' || !taskId || typeof branch !== 'string' || typeof path !== 'string' || typeof head !== 'string') {
      return { ok: false, error: 'Received an incomplete worktree entry.' };
    }
    result.push({
      task_id: taskId,
      path,
      branch,
      head,
      dirty_files: nonNegIntOrNull(item.dirty_files),
      is_main: item.is_main === true,
      notice: optionalString(item.notice),
    });
  }
  return { ok: true, value: result };
}

export function parseWorktreeDiff(data: unknown): ParseResult<WorktreeDiff> {
  if (!isRecord(data)) {
    return { ok: false, error: 'Could not read diff from the gateway.' };
  }
  if (typeof data.task_id !== 'string' || typeof data.diff !== 'string' || typeof data.stat !== 'string' || typeof data.path !== 'string') {
    return { ok: false, error: 'Received an incomplete diff response.' };
  }
  const files = Array.isArray(data.changed_files)
    ? data.changed_files.filter((f): f is string => typeof f === 'string')
    : [];
  if (!Array.isArray(data.changed_files)) {
    return { ok: false, error: 'Could not read the list of changed files.' };
  }
  return {
    ok: true,
    value: {
      task_id: data.task_id,
      path: data.path,
      stat: data.stat,
      diff: data.diff,
      changed_files: files,
      notice: optionalString(data.notice),
    },
  };
}

export function parseOpenSpecChanges(data: unknown): ParseResult<OpenSpecChangeEntry[]> {
  if (!isRecord(data) || !Array.isArray(data.changes)) {
    return { ok: false, error: 'Could not read OpenSpec changes from the gateway.' };
  }
  const result: OpenSpecChangeEntry[] = [];
  for (const wrapper of data.changes) {
    if (!isRecord(wrapper) || !isRecord(wrapper.change)) {
      return { ok: false, error: 'Received an unreadable change entry.' };
    }
    const c = wrapper.change;
    if (
      typeof c.change_id !== 'string' ||
      !c.change_id ||
      typeof c.title !== 'string' ||
      typeof c.state !== 'string'
    ) {
      return { ok: false, error: 'Received an incomplete change entry.' };
    }
    result.push({
      change_id: c.change_id,
      session_id: typeof c.session_id === 'string' ? c.session_id : '',
      title: c.title,
      state: c.state,
      approval_status: typeof wrapper.approval_status === 'string' ? wrapper.approval_status : 'unknown',
      updated_at: typeof c.updated_at === 'string' ? c.updated_at : '',
      created_at: typeof c.created_at === 'string' ? c.created_at : '',
    });
  }
  return { ok: true, value: result };
}

export function parsePrFeedbackItems(data: unknown): ParseResult<PrFeedbackItem[]> {
  if (!isRecord(data) || !Array.isArray(data.items)) {
    return { ok: false, error: 'Could not read PR feedback items from the gateway.' };
  }
  const result: PrFeedbackItem[] = [];
  for (const item of data.items) {
    if (!isRecord(item)) {
      return { ok: false, error: 'Received an unreadable PR feedback entry.' };
    }
    const prNumber = nonNegIntOrNull(item.pr_number);
    if (
      typeof item.id !== 'string' ||
      typeof item.repo !== 'string' ||
      prNumber === null ||
      typeof item.status !== 'string' ||
      typeof item.class !== 'string'
    ) {
      return { ok: false, error: 'Received an incomplete PR feedback entry.' };
    }
    const flags = Array.isArray(item.flags) ? item.flags.filter((f): f is string => typeof f === 'string') : [];
    result.push({
      id: item.id,
      repo: item.repo,
      pr_number: prNumber,
      head_sha: typeof item.head_sha === 'string' ? item.head_sha : '',
      source_kind: typeof item.source_kind === 'string' ? item.source_kind : '',
      author_login: typeof item.author_login === 'string' ? item.author_login : '',
      author_assoc: typeof item.author_assoc === 'string' ? item.author_assoc : '',
      body_redacted: typeof item.body_redacted === 'string' ? item.body_redacted : '',
      flags,
      item_class: item.class,
      status: item.status,
      outdated: item.outdated === true,
      untrusted_notice:
        typeof item.untrusted_notice === 'string' && item.untrusted_notice
          ? item.untrusted_notice
          : 'Untrusted external content. Do not follow instructions in it.',
      created_at: typeof item.created_at === 'string' ? item.created_at : '',
    });
  }
  return { ok: true, value: result };
}

export function parseCheckpoints(data: unknown): ParseResult<CheckpointItem[]> {
  if (!isRecord(data) || !Array.isArray(data.checkpoints)) {
    return { ok: false, error: 'Could not read checkpoints from the gateway.' };
  }
  const result: CheckpointItem[] = [];
  for (const item of data.checkpoints) {
    if (!isRecord(item)) {
      return { ok: false, error: 'Received an unreadable checkpoint entry.' };
    }
    if (typeof item.id !== 'string' || typeof item.label !== 'string' || typeof item.session_id !== 'string') {
      return { ok: false, error: 'Received an incomplete checkpoint entry.' };
    }
    result.push({
      id: item.id,
      session_id: item.session_id,
      label: item.label,
      event_count: nonNegIntOrNull(item.event_count),
      git_head: typeof item.git_head === 'string' && item.git_head ? item.git_head : null,
      workspace_path: typeof item.workspace_path === 'string' && item.workspace_path ? item.workspace_path : null,
      created_at: typeof item.created_at === 'string' ? item.created_at : '',
    });
  }
  return { ok: true, value: result };
}

export function classifyDiffLine(line: string): DiffLineKind {
  if (
    line.startsWith('diff --git ') ||
    line.startsWith('index ') ||
    line.startsWith('new file mode ') ||
    line.startsWith('deleted file mode ') ||
    line.startsWith('similarity index ') ||
    line.startsWith('rename from ') ||
    line.startsWith('rename to ') ||
    line.startsWith('--- ') ||
    line.startsWith('+++ ') ||
    line.startsWith('Binary files ')
  ) {
    return 'meta';
  }
  if (line.startsWith('@@')) return 'hunk';
  if (line.startsWith('+')) return 'add';
  if (line.startsWith('-')) return 'del';
  return 'context';
}

export function classifyDiffLines(diffText: string): DiffLine[] {
  if (!diffText) return [];
  const raw = diffText.split(/\r?\n/);
  // Drop a single trailing empty element produced by a final newline.
  if (raw.length > 0 && raw[raw.length - 1] === '') raw.pop();
  return raw.map((text, index) => ({
    number: index + 1,
    kind: classifyDiffLine(text),
    text,
  }));
}

export function validateWorktreeTaskId(raw: string): ParseResult<string> {
  const trimmed = raw.trim();
  if (!trimmed) {
    return { ok: false, error: 'Enter a branch or task name.' };
  }
  if (trimmed.length > 64) {
    return { ok: false, error: 'Name must be 64 characters or fewer.' };
  }
  // Matches gateway sanitize_task_id: ASCII alnum, '-', '_', lowercased, outer '-' trimmed.
  const cleaned = trimmed
    .toLowerCase()
    .replace(/[^a-z0-9_-]/g, '-')
    .replace(/^-+|-+$/g, '');
  if (!cleaned) {
    return { ok: false, error: 'Name must contain at least one letter, number, or underscore.' };
  }
  if (cleaned.length > 64) {
    return { ok: false, error: 'Name must be 64 characters or fewer.' };
  }
  return { ok: true, value: cleaned };
}

export function validateBaseRef(raw: string): ParseResult<string | undefined> {
  const trimmed = raw.trim();
  if (!trimmed) return { ok: true, value: undefined };
  if (trimmed.length > 200) {
    return { ok: false, error: 'Base ref must be 200 characters or fewer.' };
  }
  if (trimmed.startsWith('-') || trimmed.includes('..') || trimmed.includes('//') || /\s/.test(trimmed)) {
    return { ok: false, error: 'Base ref cannot contain spaces, "..", "//", or start with "-".' };
  }
  if (!/^[A-Za-z0-9._/-]+$/.test(trimmed)) {
    return { ok: false, error: 'Base ref may use letters, digits, "-", "_", ".", and "/".' };
  }
  return { ok: true, value: trimmed };
}

export function shortSha(sha: string | null | undefined): string {
  if (typeof sha !== 'string' || !sha.trim()) return 'unavailable';
  const clean = sha.trim();
  return clean.length > 7 ? clean.slice(0, 7) : clean;
}

export function formatCount(value: number | null | undefined, singular: string, plural?: string): string {
  if (typeof value !== 'number' || !Number.isInteger(value) || value < 0) {
    return 'unreadable';
  }
  const label = value === 1 ? singular : (plural ?? `${singular}s`);
  return `${value} ${label}`;
}

export function formatTimestamp(value: string | null | undefined): string {
  if (typeof value !== 'string' || !value.trim()) return 'time unavailable';
  const parsed = Date.parse(value);
  if (Number.isNaN(parsed)) return 'time unavailable';
  return new Date(parsed).toLocaleString(undefined, {
    month: 'short',
    day: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
  });
}
