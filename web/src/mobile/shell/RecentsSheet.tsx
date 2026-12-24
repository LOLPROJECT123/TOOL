import { useEffect, useState } from 'react';
import { readRecents, type MobileEntry, type Recent } from './entries';
import { Sheet } from './Sheet';

interface Props {
  title: string;
  items: Recent[] | null;
  empty: string;
  onPick: (id: string) => void;
  onClose: () => void;
}

export function RecentsSheet({ title, items, empty, onPick, onClose }: Props) {
  return (
    <Sheet title={`Recent in ${title}`} onClose={onClose}>
      <div className="m-scroll">
        {items === null && <p>Loading…</p>}
        {items?.length === 0 && <p>{empty}</p>}
        {items?.map((r) => (
          <button type="button" className="m-row" key={r.id} onClick={() => onPick(r.id)}>
            <span>{r.title}</span>
          </button>
        ))}
      </div>
    </Sheet>
  );
}

/** The recents a later screen offers, or why there are none. */
export function EntryRecents({ entry, onPick, onClose }: { entry: MobileEntry; onPick: (id: string) => void; onClose: () => void }) {
  const [state, setState] = useState<{ entryId: string; items: Recent[] | null; empty: string }>({
    entryId: entry.id,
    items: entry.recents ? null : [],
    empty: 'Nothing recent yet.',
  });
  useEffect(() => {
    let stale = false;
    if (entry.recents) readRecents(entry).then(
      (items) => !stale && setState({ entryId: entry.id, items, empty: 'Nothing recent yet.' }),
      () => !stale && setState({ entryId: entry.id, items: [], empty: 'Could not load the recent items.' }),
    );
    return () => {
      stale = true;
    };
  }, [entry]);
  const current = state.entryId === entry.id;
  return (
    <RecentsSheet
      title={entry.title}
      items={current ? state.items : entry.recents ? null : []}
      empty={current ? state.empty : 'Nothing recent yet.'}
      onPick={onPick}
      onClose={onClose}
    />
  );
}
