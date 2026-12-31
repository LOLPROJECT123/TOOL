export type LibraryKind = 'all' | 'files' | 'images' | 'chats';

export interface SearchResultItem {
  id: string;
  kind: 'files' | 'images' | 'chats' | string;
  title: string;
  subtitle: string;
  snippet: string;
  bytes: number | null;
  updated_at: string | null;
}

export interface SearchResponse {
  query: string;
  kind: LibraryKind;
  results: SearchResultItem[];
  truncated: boolean;
  errors: string[];
}

export interface StorageBucket {
  readable: boolean;
  bytes: number | null;
  count: number | null;
  error: string | null;
}

export interface StorageResponse {
  total_bytes: number | null;
  workspace: StorageBucket;
  images: StorageBucket;
  database: StorageBucket;
  chats: StorageBucket;
}

export const KIND_FILTERS: readonly { id: LibraryKind; label: string }[] = [
  { id: 'all', label: 'All' },
  { id: 'files', label: 'Files' },
  { id: 'images', label: 'Images' },
  { id: 'chats', label: 'Chats' },
];

export const QUICK_FILTERS: readonly { label: string; token: string }[] = [
  { label: 'Markdown', token: 'ext:md' },
  { label: 'Rust', token: 'ext:rs' },
  { label: '≥ 1 KB', token: 'min_bytes:1024' },
];

function normalizeFilterToken(token: string): string {
  const lower = token.trim().toLowerCase();
  if (lower.startsWith('ext:')) {
    return `ext:${lower.slice(4).replace(/^\./, '')}`;
  }
  return lower;
}

/** Whether a structured filter token is currently present in the query string. */
export function hasQueryFilter(current: string, filterToken: string): boolean {
  const target = normalizeFilterToken(filterToken);
  if (!target) return false;
  return current
    .trim()
    .split(/\s+/)
    .some((t) => normalizeFilterToken(t) === target);
}

/** Idempotently add or remove a structured filter token while preserving other tokens. */
export function toggleQueryFilter(current: string, filterToken: string): string {
  const trimmed = filterToken.trim();
  if (!trimmed) return current.trim();
  const target = normalizeFilterToken(trimmed);
  const tokens = current.trim() ? current.trim().split(/\s+/) : [];
  const filtered = tokens.filter((t) => normalizeFilterToken(t) !== target);
  if (filtered.length !== tokens.length) {
    return filtered.join(' ');
  }
  return [...tokens, trimmed].join(' ');
}

export function buildSearchUrl(query: string, kind: LibraryKind): string {
  const params = new URLSearchParams();
  params.set('q', query.trim());
  params.set('kind', kind);
  return `/api/library/search?${params.toString()}`;
}

export function formatBytes(bytes: number | null): string {
  if (bytes === null || !Number.isFinite(bytes) || bytes < 0) return 'Unavailable';
  if (bytes < 1024) return `${bytes} B`;
  const kb = bytes / 1024;
  if (kb < 1024) return `${kb.toFixed(1)} KB`;
  const mb = kb / 1024;
  if (mb < 1024) return `${mb.toFixed(1)} MB`;
  return `${(mb / 1024).toFixed(2)} GB`;
}

export function formatCount(count: number | null, singular: string, plural: string): string {
  if (count === null || !Number.isFinite(count) || count < 0) return 'Unavailable';
  return `${count} ${count === 1 ? singular : plural}`;
}

/** What a result opens, or null when the phone cannot open its kind. */
export function targetOf(item: SearchResultItem): { kind: 'chat' | 'picture'; id: string } | null {
  if (item.kind === 'chats' && item.id.startsWith('chat:')) return { kind: 'chat', id: item.id.slice(5) };
  if (item.kind === 'images' && item.id.startsWith('image:')) return { kind: 'picture', id: item.id.slice(6) };
  return null;
}

export const cannotOpen = (kind: string): string =>
  kind === 'files' ? "Files can't be opened on the phone yet." : "This can't be opened on the phone yet.";

export interface Picture {
  id: string;
  prompt: string;
  aspect: string;
  style: string;
  svg: string;
}

/**
 * The row with this id in a whole list, or null when the list does not have it.
 * Anything that is not such a list is a failed read, so it is never "not there".
 */
export function rowOf<T extends { id: string }>(list: unknown, id: string, fits: (row: T) => boolean = () => true): T | null {
  const rows = Array.isArray(list) ? (list as T[]) : null;
  if (!rows || !rows.every((row) => typeof row?.id === 'string' && fits(row))) throw new Error('unreadable list');
  return rows.find((row) => row.id === id) ?? null;
}

export function kindLabel(kind: string): string {
  if (kind === 'files') return 'File';
  if (kind === 'images') return 'Image';
  if (kind === 'chats') return 'Chat';
  return 'Item';
}
