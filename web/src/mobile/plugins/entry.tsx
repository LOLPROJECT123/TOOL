import { lazy } from 'react';

export const id = 'plugins';
export const title = 'Plugins';
/** 24x24 stroked grid/plug icon for the More tile. */
export const icon =
  'M12 3v4M9 7h6v4a3 3 0 0 1-3 3 3 3 0 0 1-3-3V7ZM12 14v7M6 7h2M16 7h2M9 3v4M15 3v4';
export const place = 'tile';
export const Component = lazy(() => import('./PluginsScreen'));
