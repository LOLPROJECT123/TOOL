import { lazy } from 'react';

export const id = 'code';
export const title = 'Code';
export const icon = 'M8.5 7 3.5 12l5 5M15.5 7l5 5-5 5M13.5 5l-3 14';
export const place = 'tile';
export const Component = lazy(() => import('./CodeScreen'));
