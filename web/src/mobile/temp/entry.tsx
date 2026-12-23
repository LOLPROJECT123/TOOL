import { lazy } from 'react';

export const id = 'temp-chat';
export const title = 'Temporary chat';
export const icon = 'M4 5h16v11H9l-5 4V5M9 10.5h6';
export const place = 'tile';
export const Component = lazy(() => import('./TempChatScreen'));
