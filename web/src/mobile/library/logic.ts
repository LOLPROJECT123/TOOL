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

export function kindLabel(kind: string): string {
  if (kind === 'files') return 'File';
  if (kind === 'images') return 'Image';
  if (kind === 'chats') return 'Chat';
  return 'Item';
}
