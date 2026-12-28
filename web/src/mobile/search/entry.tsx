import { lazy } from 'react';

export const id = 'cited-search';
export const title = 'Cited search';
export const icon = 'M11 4a7 7 0 1 0 0 14a7 7 0 1 0 0-14M20 20l-4-4';
export const place = 'tile';
export const Component = lazy(() => import('./SearchScreen'));
