import { lazy } from 'react';

export const id = 'strategist';
export const title = 'Repeat until done';
// Two arrows in a circle, 24x24 stroked SVG path.
export const icon = 'M17 2l4 4-4 4M3 11v-1a4 4 0 0 1 4-4h14M7 22l-4-4 4-4M21 13v1a4 4 0 0 1-4 4H3';
export const place = 'tile';
export const Component = lazy(() => import('./StrategistScreen'));
