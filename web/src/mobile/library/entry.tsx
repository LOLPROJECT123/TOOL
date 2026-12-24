import { lazy } from 'react';

export const id = 'library';
export const title = 'Library';
export const icon = 'M4 5h6a2 2 0 0 1 2 2v12a2 2 0 0 0-2-2H4zM20 5h-6a2 2 0 0 0-2 2v12a2 2 0 0 1 2-2h6z';
export const place = 'tile' as const;
export const Component = lazy(() => import('./LibraryScreen'));
