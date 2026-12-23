import { Icon } from './icons';
import { ICONS } from './iconPaths';
import { useLongPress } from './useLongPress';
import type { TabId } from './profiles';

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
}

export function TabBar({ tab, onTab, onRecents }: Props) {
  const press = useLongPress();
  return (
    <nav className="m-tabs" aria-label="Screens">
      {TABS.map((t) => (
        <button
          key={t.id}
          type="button"
          aria-current={t.id === tab ? 'page' : undefined}
          {...press(
            () => onRecents(t.id),
            () => onTab(t.id),
          )}
        >
          <Icon path={t.icon} />
          <span>{t.title}</span>
        </button>
      ))}
    </nav>
  );
}
