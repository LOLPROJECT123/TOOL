import { lazy } from 'react';

export const id = 'artifacts';
export const title = 'Artifacts';
export const icon = 'M7 3h7l5 5v13H7a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2ZM14 3v5h5M9 13h6M9 17h4';
export const place = 'tile';
export const Component = lazy(() => import('./ArtifactsScreen'));
