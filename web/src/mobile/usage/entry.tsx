import { lazy } from 'react';

export const id = 'usage';
export const title = 'Usage and limits';
export const icon = 'M4 20V11M10 20V4M16 20v-7M2 20h20';
export const place = 'tile';
export const Component = lazy(() => import('./UsageScreen'));
