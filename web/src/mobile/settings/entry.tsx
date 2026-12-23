import { lazy } from 'react';

export const id = 'settings';
export const title = 'Settings';
export const icon = 'M4 21v-7M4 10V3M12 21v-9M12 8V3M20 21v-5M20 12V3M1 14h6M9 8h6M17 16h6';
export const place = 'tile';
export const Component = lazy(() => import('./SettingsScreen'));
