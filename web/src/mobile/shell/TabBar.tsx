import { Icon } from './icons';
import { ICONS } from './iconPaths';
import { useLongPress } from './useLongPress';
import type { TabId } from './profiles';
import type { Badge } from './waiting';
import './waiting.css';

const TABS: { id: TabId; title: string; icon: string }[] = [
  { id: 'home', title: 'Home', icon: ICONS.home },
  { id: 'agent', title: 'Agent', icon: ICONS.agent },
  { id: 'images', title: 'Images', icon: ICONS.images },
  { id: 'more', title: 'More', icon: ICONS.more },
];

interface Props {
  tab: TabId;
  onTab: (tab: TabId) => void;
  /** Long press. The same list opens from the Recent button on each screen. */
  onRecents: (tab: TabId) => void;
  /** What waits for the owner, shown on More. */
  badge?: Badge | null;
}

export function TabBar({ tab, onTab, onRecents, badge }: Props) {
  const press = useLongPress();
  return (
    <nav className="m-tabs" aria-label="Screens">
      {TABS.map((t) => (
        <button
          key={t.id}
          type="button"
          aria-current={t.id === tab ? 'page' : undefined}
          aria-label={t.id === 'more' && badge ? `${t.title}, ${badge.said}` : undefined}
          {...press(
            () => onRecents(t.id),
            () => onTab(t.id),
          )}
        >
          <Icon path={t.icon} />
          <span>{t.title}</span>
          {t.id === 'more' && badge && (
            <span className="m-badge" aria-hidden={true}>
              {badge.text}
            </span>
          )}
        </button>
      ))}
    </nav>
  );
}
