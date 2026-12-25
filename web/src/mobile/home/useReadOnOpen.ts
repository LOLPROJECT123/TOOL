import { useEffect } from 'react';

/** Reads again each time `open` turns true, also the first time. */
export function useReadOnOpen(open: boolean, read: () => unknown) {
  useEffect(() => {
    if (open) void read();
  }, [open, read]);
}
