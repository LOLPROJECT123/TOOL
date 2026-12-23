import { lazy } from 'react';

export const id = 'projects';
export const title = 'Projects';
export const icon = 'M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Z';
export const place = 'tile';
export const Component = lazy(() => import('./ProjectsScreen'));
