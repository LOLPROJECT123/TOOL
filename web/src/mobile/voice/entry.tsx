import { lazy } from 'react';

export const id = 'voice';
export const title = 'Voice';
/** Stroked microphone icon inside a 24 x 24 box. */
export const icon = 'M12 3a3 3 0 0 0-3 3v6a3 3 0 0 0 6 0V6a3 3 0 0 0-3-3ZM6 11a6 6 0 0 0 12 0M12 17v4M8 21h8';
export const place = 'tile';
export const Component = lazy(() => import('./VoiceScreen'));
