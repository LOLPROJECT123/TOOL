import { useEffect, useRef, useState } from 'react';
import '../theme.css';
import { HomeScreen } from '../home/HomeScreen';
import { Sidebar } from '../home/Sidebar';
import { useChat } from '../home/useChat';
import { useSessions } from '../home/useSessions';
import { storageWorks, useHeight, useKeyboard, useSignInNotice, useTheme, useWholeScreenViewport } from './device';
import { Icon } from './icons';
import { ICONS } from './iconPaths';
import { NOT_SWITCHED, switchLayout } from './layout';
import { MoreScreen } from './MoreScreen';
import { keepShellFiles, useReachable } from './offline';
import { PROFILES_KEY, activeProfile, changeActive, forgetChat, opened, readProfiles, type LastScreen, type Profile, type TabId } from './profiles';
import { ProfilesSheet } from './ProfilesSheet';
import { UNREACHABLE } from './reach';
import { EntryRecents, RecentsSheet } from './RecentsSheet';
import { useRegistry } from './registry';
import { ScreenHost } from './ScreenHost';
import { TabBar } from './TabBar';
import { useWaitingBadge, waiting } from './waiting';

keepShellFiles();
document.documentElement.dataset.shell = 'mobile';

const TITLES: Record<TabId, string> = { home: 'Home', agent: 'Agent', images: 'Images', more: 'More' };
const canStore = storageWorks();
const NOT_STORED = 'This device does not let Harness save settings: pins, profiles and the last screen last only until you close it.';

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
  const height = useHeight();
  const short = height !== 'enough';
  const signIn = useSignInNotice();
  const registry = useRegistry();
  const badge = useWaitingBadge(reachable, !!signIn);
  const tabEntry = (id: TabId) => registry.entries.find((e) => e.place === 'tab' && e.id === id);
  const tiles = registry.entries.filter((e) => e.place === 'tile');
  /** Where focus goes after a screen was opened or left. */
  const focusNext = useRef<string | null>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  const [listOpen, setListOpen] = useState(false);
  const [modelsOpen, setModelsOpen] = useState(false);
  const [profilesOpen, setProfilesOpen] = useState(false);
  const [recentsFor, setRecentsFor] = useState<TabId | null>(null);
  const [itemId, setItemId] = useState<string | null>(null);
  const [homeVisit, setHomeVisit] = useState(0);
  const [notice, setNotice] = useState<{ text: string; openFull?: boolean; isError?: boolean } | null>(null);
  /** The screen a chat was opened from, for the way back to it. */
  const [cameFrom, setCameFrom] = useState<{ id: string; title: string } | null>(null);
  useEffect(() => {
    const say = () =>
      setNotice({ text: 'This device does not let Harness save settings, so the layout cannot be changed.', isError: true });
    window.addEventListener(NOT_SWITCHED, say);
    return () => window.removeEventListener(NOT_SWITCHED, say);
  }, []);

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
    setCameFrom(null);
    setListOpen(false);
    setRecentsFor(null);
    setHomeVisit((v) => v + 1);
    go({ tab: 'home', chatId: id });
  };
  const chat = useChat({
    chatId,
    chatPrivacy: sessions?.find((s) => s.id === chatId)?.privacy_class ?? null,
    setChatId: (id) => go({ chatId: id }),
    reachable,
    onListChanged: () => void refresh(),
    showList: () => setListOpen(true),
    showModels: () => setModelsOpen(true),
    notHere: (name) => setNotice({ text: `${name} is not in the phone layout yet. It is in the full layout.`, openFull: true }),
    showTasks: () => showTab('agent'),
    openScreen: (id, item) => openScreen(id, item),
  });

  const showTab = (next: TabId) => {
    setCameFrom(null);
    setItemId(null);
    setNotice(null);
    if (next === 'home' || tab === 'home') setHomeVisit((v) => v + 1);
    // Tapping More again goes back to the grid.
    go(next === 'more' && tab === 'more' ? { screen: null } : { tab: next });
  };
  // Signed in again: read what could not be read before.
  const wasSignedOut = useRef(false);
  const readAgain = useRef(() => {});
  useEffect(() => {
    readAgain.current = () => {
      chat.retrySetup();
      void refresh();
      waiting.signedIn();
    };
  });
  useEffect(() => {
    if (!signIn && wasSignedOut.current) readAgain.current();
    wasSignedOut.current = !!signIn;
  }, [signIn]);
  /** `item` is the place on that screen to start at. */
  const openScreen = (id: string, item?: string) => {
    setCameFrom(null);
    setItemId(item ?? null);
    focusNext.current = 'heading';
    change((p) => ({ ...p, recent: opened(p.recent, id), last: { ...p.last, tab: 'more', screen: id } }));
  };

  useEffect(() => {
    const next = focusNext.current;
    if (!next) return;
    focusNext.current = null;
    if (next === 'heading') heading.current?.focus();
    else document.querySelector<HTMLElement>(`[data-tile="${next}"]`)?.focus();
  }, [tab, screen]);

  // On a short screen the tabs would cover the chat: they move into the chat list.
  const tabsInList = short && tab === 'home';

  const agent = tabEntry('agent');
  const current = tab === 'more' ? tiles.find((t) => t.id === screen) : tabEntry(tab);

  const recents = () => {
    const close = () => setRecentsFor(null);
    if (recentsFor === 'home') {
      return (
        <RecentsSheet
          title={TITLES.home}
          items={sessions ? sessions.slice(0, 8).map((s) => ({ id: s.id, title: s.title })) : problem || !reachable ? [] : null}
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
        key={entry.id}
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
    <div className="m-root" data-tiny={height === 'tiny' ? (typing || chat.sending ? 'busy' : 'idle') : undefined}>
      {!reachable && (
        <div className="m-banner" role="status">
          {UNREACHABLE}
        </div>
      )}
      {signIn && (
        <div className="m-banner" role="alert">
          {signIn}
        </div>
      )}
      {notice && (
        <div className="m-banner">
          <span role={notice.isError ? 'alert' : 'status'}>{notice.text}</span>
          {notice.openFull && (
            <button type="button" className="m-text-button" onClick={() => switchLayout('full')}>
              Open it
            </button>
          )}
          <button type="button" className="m-icon" aria-label="Dismiss" onClick={() => setNotice(null)}>
            <Icon path={ICONS.close} />
          </button>
        </div>
      )}

      {cameFrom && tab === 'home' && (
        <div className="m-banner">
          <button
            type="button"
            className="m-text-button"
            autoFocus
            onClick={() => {
              setCameFrom(null);
              go({ tab: 'more', screen: cameFrom.id });
            }}
          >
            {`Back to ${cameFrom.title}`}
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
          openScreen={openScreen}
          active={tab === 'home'}
          homeVisit={homeVisit}
          reachable={reachable}
          signedOut={!!signIn}
        />
      </main>

      {tab !== 'home' && (
        <main className="m-main">
          <header className="m-head">
            {tab === 'more' && current && (
              <button
                type="button"
                className="m-pill"
                onClick={() => {
                  focusNext.current = screen;
                  go({ screen: null });
                }}
              >
                Back
              </button>
            )}
            <h1 ref={heading} tabIndex={-1}>
              {current?.title ?? TITLES[tab]}
            </h1>
            <button type="button" className="m-icon" onClick={() => setRecentsFor(tab)} aria-label="Recent">
              <Icon path={ICONS.recent} />
            </button>
          </header>
          {current ? (
            <ScreenHost
              entry={current}
              itemId={itemId}
              // Only a More screen has the way back below.
              openChat={
                current.place !== 'tile'
                  ? undefined
                  : (id) => {
                      openChat(id);
                      setCameFrom({ id: current.id, title: current.title });
                      // A chat made since the list was read: its privacy comes with it.
                      void refresh();
                    }
              }
            />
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
              problems={[...registry.problems, ...(canStore ? [] : [NOT_STORED])]}
              badge={badge}
            />
          ) : (
            <div className="m-scroll m-center">
              <p>{registry.loaded ? 'Not available yet' : 'Loading…'}</p>
            </div>
          )}
        </main>
      )}

      {!typing && !tabsInList && <TabBar tab={tab} onTab={showTab} onRecents={setRecentsFor} badge={badge} />}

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
          tabs={
            tabsInList && (
              <TabBar
                badge={badge}
                tab={tab}
                onTab={(next) => {
                  setListOpen(false);
                  showTab(next);
                }}
                onRecents={(next) => {
                  setListOpen(false);
                  setRecentsFor(next);
                }}
              />
            )
          }
        />
      )}
      {recentsFor && recents()}
      {profilesOpen && <ProfilesSheet profiles={profiles} onChange={setProfiles} onClose={() => setProfilesOpen(false)} />}
    </div>
  );
}
