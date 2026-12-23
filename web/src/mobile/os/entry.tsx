import { lazy } from 'react';

export const id = 'os-integration';
export const title = 'Device & OS';
// Smartphone outline path (24 x 24 box, stroked).
export const icon = 'M7 3h10a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2ZM12 17h.01';
export const place = 'tile';
export const Component = lazy(() => import('./OsIntegrationScreen'));
