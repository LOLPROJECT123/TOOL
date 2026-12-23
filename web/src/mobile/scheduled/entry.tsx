import { lazy } from 'react';

export const id = 'scheduled';
export const title = 'Scheduled';
// Calendar with clock-like mark, 24x24 stroked SVG path.
export const icon = 'M7 3v3M17 3v3M4 9h16M5 6h14a1 1 0 0 1 1 1v12a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1zM12 13v3l2 1';
export const place = 'tile';
export const Component = lazy(() => import('./ScheduledScreen'));
