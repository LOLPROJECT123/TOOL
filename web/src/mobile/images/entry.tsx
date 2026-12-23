import { lazy } from 'react';
import { getJson } from '../shell/reach';
import type { ImagesResponse } from './logic';

export const id = 'images';
export const title = 'Images';
export const icon = 'M5 5h14v14H5zM5 16l4.5-4.5 4 4 2.5-2.5 3 3M15 9h.01';
export const place = 'tab' as const;
export const Component = lazy(() => import('./ImagesScreen'));

export async function recents(): Promise<{ id: string; title: string }[]> {
  const data = await getJson<ImagesResponse>('/api/images', 'Could not read images.');
  return data.images.slice(0, 8).map((img) => ({
    id: img.id,
    title: img.prompt.slice(0, 48) || 'Untitled image',
  }));
}
