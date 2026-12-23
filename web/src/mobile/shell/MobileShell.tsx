import { useEffect, useState } from 'react';
import '../theme.css';
import { HomeScreen } from '../home/HomeScreen';
import { Sidebar } from '../home/Sidebar';
import { useChat } from '../home/useChat';
import { useSessions } from '../home/useSessions';
import { useKeyboard, useTheme, useWholeScreenViewport } from './device';
import { Icon } from './icons';
import { ICONS } from './iconPaths';
import { switchLayout } from './layout';
import { MoreScreen } from './MoreScreen';
import { keepShellFiles, useReachable } from './offline';
import { PROFILES_KEY, activeProfile, changeActive, forgetChat, opened, readProfiles, type LastScreen, type Profile, type TabId } from './profiles';
import { ProfilesSheet } from './ProfilesSheet';
import { UNREACHABLE } from './reach';
import { EntryRecents, RecentsSheet } from './RecentsSheet';
import { ENTRIES } from './registry';
import { ScreenHost } from './ScreenHost';
import { TabBar } from './TabBar';

keepShellFiles();
document.documentElement.dataset.shell = 'mobile';

const TITLES: Record<TabId, string> = { home: 'Home', agent: 'Agent', images: 'Images', more: 'More' };
const tabEntry = (id: TabId) => ENTRIES.find((e) => e.place === 'tab' && e.id === id);
const tiles = ENTRIES.filter((e) => e.place === 'tile');

const load = () => {
  try {
    return readProfiles(localStorage.getItem(PROFILES_KEY));
  } catch {
    return readProfiles(null);
  }
};

export default function MobileShell() {
  useWholeScreenViewport();
  const [profiles, setProfiles] = useState(load);
  const [theme, setTheme] = useTheme();
  const reachable = useReachable();
  const typing = useKeyboard();
  const [listOpen, setListOpen] = useState(false);
  const [modelsOpen, setModelsOpen] = useState(false);
  const [profilesOpen, setProfilesOpen] = useState(false);
  const [recentsFor, setRecentsFor] = useState<TabId | null>(null);
  const [itemId, setItemId] = useState<string | null>(null);
  const [notice, setNotice] = useState('');

  useEffect(() => {
    try {
      localStorage.setItem(PROFILES_KEY, JSON.stringify(profiles));
    } catch {
      /* private mode: kept until the app closes */
    }
  }, [profiles]);

  const profile = activeProfile(profiles);
  const { tab, screen, chatId } = profile.last;
  const change = (update: (p: Profile) => Profile) => setProfiles((all) => changeActive(all, update));
  const go = (last: Partial<LastScreen>) => change((p) => ({ ...p, last: { ...p.last, ...last } }));

  // The chat open when the app was last closed may be gone by now.
  const [remembered] = useState(chatId);
  const { sessions, problem, refresh } = useSessions(reachable, (list) => {
    if (remembered && !list.some((s) => s.id === remembered)) setProfiles((all) => forgetChat(all, remembered));
  });
  const openChat = (id: string) => {
    setListOpen(false);
    setRecentsFor(null);
    go({ tab: 'home', chatId: id });
  };
  const chat = useChat({
    chatId,
    setChatId: (id) => go({ chatId: id }),
    reachable,
    onListChanged: () => void refresh(),
    showList: () => setListOpen(true),
    showModels: () => setModelsOpen(true),
    notHere: (name) => setNotice(`${name} is not in the phone layout yet. It is in the full layout.`),
  });

  const showTab = (next: TabId) => {
    setItemId(null);
    setNotice('');
    // Tapping More again goes back to the grid.
    go(next === 'more' && tab === 'more' ? { screen: null } : { tab: next });
  };
  const openScreen = (id: string) => {
    setItemId(null);
    change((p) => ({ ...p, recent: opened(p.recent, id), last: { ...p.last, tab: 'more', screen: id } }));
  };

  const agent = tabEntry('agent');
  const current = tab === 'more' ? tiles.find((t) => t.id === screen) : tabEntry(tab);

  const recents = () => {
    const close = () => setRecentsFor(null);
    if (recentsFor === 'home') {
      return (
        <RecentsSheet
          title={TITLES.home}
          items={sessions?.slice(0, 8).map((s) => ({ id: s.id, title: s.title })) ?? []}
          empty={sessions ? 'No chats yet.' : (problem ?? UNREACHABLE)}
          onPick={openChat}
          onClose={close}
        />
      );
    }
    if (recentsFor === 'more') {
      const items = profile.recent.flatMap((id) => tiles.filter((t) => t.id === id));
      return (
        <RecentsSheet
          title={TITLES.more}
          items={items}
          empty="No screen opened yet."
          onPick={(id) => {
            close();
            openScreen(id);
          }}
          onClose={close}
        />
      );
    }
    const entry = recentsFor && tabEntry(recentsFor);
    if (!entry) {
      return <RecentsSheet title={TITLES[recentsFor!]} items={[]} empty="Not available yet." onPick={close} onClose={close} />;
    }
    return (
      <EntryRecents
        entry={entry}
        onPick={(id) => {
          close();
          go({ tab: recentsFor! });
          setItemId(id);
        }}
        onClose={close}
      />
    );
  };

  return (
    <div className="m-root">
      {!reachable && (
        <div className="m-banner" role="status">
          {UNREACHABLE}
        </div>
      )}
      {notice && (
        <div className="m-banner">
          <span role="status">{notice}</span>
          <button type="button" className="m-text-button" onClick={() => switchLayout('full')}>
            Open it
          </button>
          <button type="button" className="m-icon" aria-label="Dismiss" onClick={() => setNotice('')}>
            <Icon path={ICONS.close} />
          </button>
        </div>
      )}

      {/* Home stays mounted, so a reply and a draft survive a change of tab. */}
      <main className="m-main" hidden={tab !== 'home'}>
        <HomeScreen
          chat={chat}
          chatId={chatId}
          sessions={sessions}
          sessionsProblem={problem}
          openChat={openChat}
          showList={() => setListOpen(true)}
          showRecents={() => setRecentsFor('home')}
          modelsOpen={modelsOpen}
          setModelsOpen={setModelsOpen}
          openTask={agent ? () => showTab('agent') : null}
          active={tab === 'home'}
          reachable={reachable}
        />
      </main>

      {tab !== 'home' && (
        <main className="m-main">
          <header className="m-head">
            {tab === 'more' && current && (
              <button type="button" className="m-pill" onClick={() => go({ screen: null })}>
                Back
              </button>
            )}
            <h1>{current?.title ?? TITLES[tab]}</h1>
            <button type="button" className="m-icon" onClick={() => setRecentsFor(tab)} aria-label="Recent">
              <Icon path={ICONS.recent} />
            </button>
          </header>
          {current ? (
            <ScreenHost entry={current} itemId={itemId} />
          ) : tab === 'more' ? (
            <MoreScreen
              tiles={tiles}
              pins={profile.pins}
              setPins={(pins) => change((p) => ({ ...p, pins }))}
              onOpen={openScreen}
              profileName={profile.name}
              showProfiles={() => setProfilesOpen(true)}
              theme={theme}
              setTheme={setTheme}
            />
          ) : (
            <div className="m-scroll m-center">
              <p>Not available yet</p>
            </div>
          )}
        </main>
      )}

      {!typing && <TabBar tab={tab} onTab={showTab} onRecents={setRecentsFor} />}

      {listOpen && (
        <Sidebar
          sessions={sessions}
          problem={problem}
          current={chatId}
          onOpen={openChat}
          onNew={() => {
            setListOpen(false);
            chat.newChat();
            go({ tab: 'home' });
          }}
          onClose={() => setListOpen(false)}
        />
      )}
      {recentsFor && recents()}
      {profilesOpen && <ProfilesSheet profiles={profiles} onChange={setProfiles} onClose={() => setProfilesOpen(false)} />}
    </div>
  );
}
