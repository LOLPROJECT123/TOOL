import { useEffect, useRef, useState } from 'react';
import type { MobileEntry } from './entries';
import { Icon } from './icons';
import { ICONS } from './iconPaths';
import { MAX_PINS, arrangeTiles, movePin, togglePin } from './profiles';
import { Sheet } from './Sheet';
import { useLongPress } from './useLongPress';
import { switchLayout } from './layout';
import type { Badge } from './waiting';
import './waiting.css';

export type ThemeChoice = 'system' | 'light' | 'dark';

interface Props {
  tiles: MobileEntry[];
  pins: string[];
  setPins: (pins: string[]) => void;
  onOpen: (id: string) => void;
  profileName: string;
  showProfiles: () => void;
  theme: ThemeChoice;
  setTheme: (theme: ThemeChoice) => void;
  /** Screens left out, and anything else worth saying. */
  problems: string[];
  /** What waits for the owner, shown on Projects, which lists the requests. */
  badge?: Badge | null;
}

export function MoreScreen({ tiles, pins, setPins, onOpen, profileName, showProfiles, theme, setTheme, problems, badge }: Props) {
  const press = useLongPress();
  const [menu, setMenu] = useState<MobileEntry | null>(null);
  const [notice, setNotice] = useState('');
  const refocusTile = useRef<string | null>(null);
  useEffect(() => {
    if (menu || !refocusTile.current) return;
    const id = refocusTile.current;
    refocusTile.current = null;
    document.querySelector<HTMLElement>(`[data-tile="${id}"]`)?.focus();
  }, [menu, pins]);
  const { pinned, rest } = arrangeTiles(tiles, pins);
  // Pins of screens this build does not have take no place.
  const shownPins = pinned.map((t) => t.id);

  const pin = (id: string) => {
    const next = togglePin(shownPins, id);
    setNotice(next.full ? `You can pin at most ${MAX_PINS}. Unpin one first.` : shownPins.includes(id) ? 'Unpinned.' : 'Pinned.');
    if (!next.full) setPins(next.pins);
  };

  const grid = (list: MobileEntry[]) => (
    <ul className="m-grid">
      {list.map((t) => (
        <li key={t.id}>
          <button
            type="button"
            className="m-tile"
            data-tile={t.id}
            aria-label={t.id === 'projects' && badge ? `${t.title}, ${badge.said}` : undefined}
            {...press(
              () => pin(t.id),
              () => onOpen(t.id),
            )}
          >
            <Icon path={t.icon} size={28} />
            <span>{t.title}</span>
            {t.id === 'projects' && badge && (
              <span className="m-badge" aria-hidden={true}>
                {badge.text}
              </span>
            )}
          </button>
          <button type="button" className="m-icon m-tile-menu" aria-label={`Options for ${t.title}`} onClick={() => setMenu(t)}>
            <Icon path={ICONS.dots} size={18} />
          </button>
        </li>
      ))}
    </ul>
  );

  const menuPinned = !!menu && shownPins.includes(menu.id);
  return (
    <div className="m-scroll">
      {pinned.length > 0 && (
        <>
          <h2 className="m-subhead">Pinned</h2>
          {grid(pinned)}
        </>
      )}
      {rest.length > 0 && (
        <>
          <h2 className="m-subhead">{pinned.length > 0 ? 'Others' : 'Screens'}</h2>
          {grid(rest)}
        </>
      )}
      {tiles.length === 0 && <p>No other screens are available on the phone yet.</p>}
      <p role="status" className="m-note">
        {notice}
      </p>
      {problems.map((p) => (
        <p key={p} className="m-problem">
          {p}
        </p>
      ))}

      <h2 className="m-subhead">This device</h2>
      <button type="button" className="m-row" onClick={showProfiles}>
        <span>Profile</span>
        <small>{profileName}</small>
      </button>
      <label className="m-row">
        <span>Appearance</span>
        <select value={theme} onChange={(e) => setTheme(e.target.value as ThemeChoice)}>
          <option value="system">As the device</option>
          <option value="light">Light</option>
          <option value="dark">Dark</option>
        </select>
      </label>
      <button type="button" className="m-row" onClick={() => switchLayout('full')}>
        <span>Open the full layout</span>
        <small>Everything Harness has. You can switch back.</small>
      </button>

      {menu && (
        <Sheet title={menu.title} onClose={() => setMenu(null)}>
          <div className="m-scroll">
            <button
              type="button"
              className="m-row"
              onClick={() => {
                refocusTile.current = menu.id;
                pin(menu.id);
                setMenu(null);
              }}
            >
              <span>{menuPinned ? 'Unpin' : 'Pin'}</span>
            </button>
            {menuPinned &&
              ([-1, 1] as const).map((step) => (
                <button
                  key={step}
                  type="button"
                  className="m-row"
                  disabled={shownPins[shownPins.indexOf(menu.id) + step] === undefined}
                  onClick={() => setPins(movePin(shownPins, menu.id, step))}
                >
                  <span>{step < 0 ? 'Move earlier' : 'Move later'}</span>
                </button>
              ))}
          </div>
        </Sheet>
      )}
    </div>
  );
}
