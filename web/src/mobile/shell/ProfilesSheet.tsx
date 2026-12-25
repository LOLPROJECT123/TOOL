import { useState } from 'react';
import { MAX_PROFILES, addProfile, removeProfile, type Profiles } from './profiles';
import { Sheet } from './Sheet';

export function ProfilesSheet({ profiles, onChange, onClose }: { profiles: Profiles; onChange: (p: Profiles) => void; onClose: () => void }) {
  const [name, setName] = useState('');
  return (
    <Sheet title="Profiles" onClose={onClose}>
      {/* The explanation scrolls with the list, so large text leaves the list room. */}
      <div className="m-scroll">
        <p>Profiles only change how the app looks. They don't protect or separate chats.</p>
        {profiles.list.map((p) => (
          <div className="m-profile" key={p.id}>
            <button type="button" className="m-row" aria-pressed={p.id === profiles.active} onClick={() => onChange({ ...profiles, active: p.id })}>
              <span>{p.name}</span>
              {p.id === profiles.active && <small>In use</small>}
            </button>
            {profiles.list.length > 1 && (
              <button type="button" className="m-text-button" aria-label={`Remove profile ${p.name}`} onClick={() => onChange(removeProfile(profiles, p.id))}>
                Remove
              </button>
            )}
          </div>
        ))}
      </div>
      {profiles.list.length < MAX_PROFILES && (
        <form
          className="m-bottom-bar"
          onSubmit={(e) => {
            e.preventDefault();
            if (!name.trim()) return;
            const existing = new Set(profiles.list.map((p) => p.id));
            let id = `p${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`;
            while (existing.has(id)) {
              id = `p${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`;
            }
            onChange(addProfile(profiles, id, name));
            setName('');
          }}
        >
          <input aria-label="New profile name" placeholder="New profile name" maxLength={40} value={name} onChange={(e) => setName(e.target.value)} />
          <button type="submit" className="m-pill m-strong" disabled={!name.trim()}>
            Add
          </button>
        </form>
      )}
    </Sheet>
  );
}
