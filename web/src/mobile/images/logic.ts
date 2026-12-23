export type ImageBackend = 'local' | 'fleet' | 'byok';
export type ImageAspect = '1:1' | '4:3' | '3:4' | '16:9';
export type ImageStyle = 'minimal' | 'blueprint' | 'poster' | 'diagram' | 'aurora';

export interface ImageRecord {
  id: string;
  prompt: string;
  aspect: ImageAspect | string;
  width: number;
  height: number;
  backend: ImageBackend | string;
  model_id: string;
  style: ImageStyle | string;
  cost_usd: number;
  cost_label: string;
  status: string;
  seed: number;
  version: number;
  parent_id: string | null;
  bytes: number;
  svg: string;
  created_at: string;
  updated_at: string;
}

export interface PromptTemplate {
  id: string;
  title: string;
  category: string;
  prompt: string;
  aspect: ImageAspect;
  style: ImageStyle;
  source: string;
}

export interface ImagesResponse {
  images: ImageRecord[];
  local_only: boolean;
  local_only_source: string | null;
}

export interface TemplatesResponse {
  templates: PromptTemplate[];
  offline: boolean;
  external_feed: boolean;
}

export const ASPECT_OPTIONS: readonly ImageAspect[] = ['1:1', '4:3', '3:4', '16:9'];
export const STYLE_OPTIONS: readonly ImageStyle[] = ['minimal', 'blueprint', 'poster', 'diagram', 'aurora'];
export const BACKEND_OPTIONS: readonly ImageBackend[] = ['local', 'fleet', 'byok'];
export const MAX_PROMPT_CHARS = 1000;

export function costLabelFor(backend: ImageBackend): string {
  if (backend === 'fleet') return 'fleet (self-hosted)';
  if (backend === 'byok') return 'BYOK est';
  return '$0.00 (local)';
}

export function validatePrompt(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return 'Enter a prompt first.';
  if (trimmed.length > MAX_PROMPT_CHARS) return `Prompt must be ${MAX_PROMPT_CHARS} characters or fewer.`;
  return null;
}

export function backendNotice(backend: ImageBackend, localOnly: boolean): string | null {
  if (backend === 'byok' && localOnly) {
    return 'Local Only is on, so BYOK is blocked on this gateway.';
  }
  if (backend === 'byok') {
    return 'BYOK image generation is not configured yet. No remote request will be faked.';
  }
  if (backend === 'fleet') {
    return 'No fleet image server is configured yet. Switch to Local to create offline.';
  }
  return null;
}

export function svgToDataUrl(svg: string): string {
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
}

export function splitMasonry<T>(items: readonly T[]): [T[], T[]] {
  const left: T[] = [];
  const right: T[] = [];
  items.forEach((item, index) => {
    if (index % 2 === 0) left.push(item);
    else right.push(item);
  });
  return [left, right];
}

export function formatImageBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return 'Unavailable';
  if (bytes < 1024) return `${bytes} B`;
  const kb = bytes / 1024;
  if (kb < 1024) return `${kb.toFixed(1)} KB`;
  return `${(kb / 1024).toFixed(1)} MB`;
}
