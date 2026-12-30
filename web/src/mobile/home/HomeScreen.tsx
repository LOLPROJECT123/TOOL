import { useRef, useState } from 'react';
import { AutoCompactNotices, AutoCompactPanel } from '../../components/autocompact/AutoCompactPanel';
import { ModelPicker } from '../../components/ModelPicker';
import { EFFORTS, PIN_UNREAD, notKnownModel } from '../../components/autoModel';
import { Sheet } from '../shell/Sheet';
import { Icon } from '../shell/icons';
import { ICONS } from '../shell/iconPaths';
import { switchLayout } from '../shell/layout';
import type { SessionRecord } from '../../types';
import { Composer } from './Composer';
import { Messages } from './Messages';
import { NeedsYou } from './NeedsYou';
import { ChatRows } from './Sidebar';
import { Agenda } from './agenda/Agenda';
import { AIRPLANE_NOTE, AIRPLANE_WORDS } from '../../components/airplane';
import { LOCK_BUTTON, LOCK_RULES, LOCK_WORDS, OFFERED, ONLY_HERE, choiceName, mayChoose, phoneBadge, type LockState } from '../../components/privacyLevel';
import { lockLine } from './normalize';
import { insertQuoteIntoDraft } from './quoteToComposer';
import type { Chat } from './useChat';
import { useImprove } from './useImprove';
import { useReadOnOpen } from './useReadOnOpen';

interface Props {
  chat: Chat;
  chatId: string | null;
  sessions: SessionRecord[] | null;
  sessionsProblem: string | null;
  openChat: (id: string) => void;
  showList: () => void;
  showRecents: () => void;
  modelsOpen: boolean;
  setModelsOpen: (open: boolean) => void;
  /** Goes to the Agent screen, when this build has one. */
  openTask: (() => void) | null;
  /** Opens a screen under More. */
  openScreen: (id: string) => void;
  active: boolean;
  /** Incremented whenever Home is visited or left, so transient UI resets cleanly. */
  homeVisit: number;
  reachable: boolean;
  /** The sign-in notice is up: it says why nothing loads, once. */
  signedOut: boolean;
}

const greeting = (hour: number) => (hour < 12 ? 'Good morning' : hour < 18 ? 'Good afternoon' : 'Good evening');

export function HomeScreen(props: Props) {
  const { chat, chatId, sessions, sessionsProblem, modelsOpen, setModelsOpen, openTask, homeVisit } = props;
  const [taskFor, setTaskFor] = useState<{ chatId: string | null; visit: number } | null>(null);
  const [privacyOpen, setPrivacyOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [modelNote, setModelNote] = useState('');
  /** The chat whose "Long chats" panel is open. */
  const [compactFor, setCompactFor] = useState<string | null>(null);
  const chatName = sessions?.find((s) => s.id === chatId)?.title ?? 'this chat';
  // Home is shown again: the lock may have changed meanwhile.
  const { readLock } = chat;
  useReadOnOpen(props.active, readLock);
  useReadOnOpen(privacyOpen, readLock);
  const messageBox = useRef<HTMLTextAreaElement>(null);
  const improve = useImprove({ chat, chatId, active: props.active, box: messageBox });
  const openModels = () => {
    if (!chat.ready) return;
    setModelNote('');
    setModelsOpen(true);
  };
  const showTask = !openTask && taskFor !== null && taskFor.chatId === chatId && taskFor.visit === homeVisit;
  const [hello] = useState(() => greeting(new Date().getHours()));
  const fresh = !chatId && chat.streamingText === null;
  const known = chat.ready && !chat.lockUnknown;
  const lockState: LockState = chat.gatewayLock !== 'unknown' ? chat.gatewayLock : chat.lockUnknown ? 'unreadable' : 'loading';
  // An open chat has a level of its own, which only the list can tell.
  const listed = sessions?.find((s) => s.id === chatId);
  // Words that are stricter than any chat's level stay true without it.
  const levelUnread = chatId !== null && !listed && known && chat.effective.level !== 'local_only'
    && chat.gatewayLock !== 'on' && chat.airplane === 'off';
  const privacyName = levelUnread
    ? 'Level not known'
    : phoneBadge(known, chat.effective.level, lockState, chat.airplane, listed?.privacy_class);
  const stricter = known && chat.effective.level !== chat.privacy;
  // Said as long as it holds, also before the models have been found.
  // With Airplane Mode on nothing leaves, so this is not said then.
  const offLine = chat.airplane === 'on' ? null : lockLine(chat.privacy, chat.gatewayLock, chat.lockWarn);
  const { auto, autoOn, picked } = chat;
  const effortWord = EFFORTS.find(([value]) => value === (auto.effort === 'auto' ? 'medium' : auto.effort))?.[1];
  // A failure is said once: not here while the error below says it.
  const autoProblem = auto.problem && chat.error?.includes(auto.problem) ? null : auto.problem;
  const chips = (before: () => void) => (
    <>
      <button
        type="button"
        className="m-pill m-model"
        onClick={() => {
          before();
          openModels();
        }}
        disabled={!chat.ready}
      >
        <span>
          Model: {!chat.ready ? 'unknown' : autoOn ? `Automatic · ${effortWord}` : auto.unknown && !chat.pinModel ? notKnownModel(chat.selected.label) : chat.selected.label}
          {chat.pinModel ? ' (pinned)' : ''}
        </span>
      </button>
      <button
        type="button"
        className="m-pill"
        onClick={() => {
          before();
          setPrivacyOpen(true);
        }}
        disabled={!chat.ready}
      >
        {privacyName}
      </button>
    </>
  );

  return (
    <>
      <header className="m-head">
        <button type="button" className="m-icon" onClick={props.showList} aria-label="Chats">
          <Icon path={ICONS.menu} />
        </button>
        <div className="m-switch" role="group" aria-label="Chat or task">
          <button type="button" aria-pressed={!showTask} onClick={() => setTaskFor(null)}>
            Chat
          </button>
          <button type="button" aria-pressed={showTask} onClick={() => (openTask ? openTask() : setTaskFor({ chatId, visit: homeVisit }))}>
            Task
          </button>
        </div>
        <button type="button" className="m-icon" onClick={props.showRecents} aria-label="Recent">
          <Icon path={ICONS.recent} />
        </button>
        <button
          type="button"
          className="m-icon"
          onClick={() => {
            setTaskFor(null);
            chat.newChat();
          }}
          aria-label="New chat"
        >
          <Icon path={ICONS.new} />
        </button>
      </header>

      {showTask ? (
        <div className="m-scroll m-center">
          <h1>Tasks are not available here yet</h1>
          <p>The phone layout cannot start a task. Agents and their tasks are in the full layout.</p>
          <button type="button" className="m-pill m-strong" onClick={() => switchLayout('full')}>
            Open the full layout
          </button>
        </div>
      ) : (
        <>
          <div className="m-chips">{chips(() => {})}</div>
          {offLine && (
            <p className="m-note m-lockline" role="status">
              {offLine}
            </p>
          )}
          <AutoCompactNotices active={props.active && !props.modelsOpen && compactFor === null && !settingsOpen && !privacyOpen} />
          {!chat.ready && !chat.setupProblem && !props.signedOut && props.reachable && (
            <p className="m-note" role="status">
              Looking for models…
            </p>
          )}
          {chat.setupProblem && !props.signedOut && (
            <p className="m-problem">
              <span role="alert">{chat.setupProblem}</span>
              <button type="button" className="m-text-button" onClick={chat.retrySetup}>
                Try again
              </button>
            </p>
          )}

          {fresh ? (
            <div className="m-scroll">
              <h1 className="m-greeting">{hello}</h1>
              {chat.startNote && <p className="m-note">{chat.startNote}</p>}
              {!props.signedOut && <NeedsYou active={props.active} reachable={props.reachable} />}
              {!props.signedOut && <Agenda active={props.active} reachable={props.reachable} open={props.openScreen} />}
              <h2 className="m-subhead">Recent chats</h2>
              {sessionsProblem && !props.signedOut && (
                <p className="m-problem" role="alert">
                  {sessionsProblem}
                </p>
              )}
              {!sessionsProblem && sessions?.length === 0 && <p>No chats yet.</p>}
              <ChatRows sessions={(sessions ?? []).slice(0, 5)} onOpen={props.openChat} />
            </div>
          ) : (
            <Messages
              key={chatId}
              chat={chat}
              onQuote={(text) => {
                const next = insertQuoteIntoDraft(chat.prompt, text);
                if (!next) return;
                chat.changePrompt(next.draft);
                const box = messageBox.current;
                if (box) {
                  box.focus();
                  requestAnimationFrame(() => {
                    const el = messageBox.current;
                    if (!el) return;
                    const end = el.value.length;
                    el.setSelectionRange(end, end);
                  });
                }
              }}
            />
          )}
          {/* Always there, so a screen reader hears what appears in it. */}
          <div className="m-autoline" role="status">
            {autoProblem && <p>{autoProblem}</p>}
            {chat.pinUnread && (
              <p>
                {PIN_UNREAD} <button type="button" className="btn sm" onClick={chat.pinChanged}>Try again</button>
              </p>
            )}
          </div>
          <Composer
            chat={chat}
            chatId={chatId}
            onSettings={() => setSettingsOpen(true)}
            active={props.active}
            openVoice={() => props.openScreen('voice')}
            above={improve.line}
            boxRef={messageBox}
          />
        </>
      )}

      {improve.sheet}
      {settingsOpen && (
        <Sheet title="Model and privacy" onClose={() => setSettingsOpen(false)}>
          <div className="m-scroll">
            <div className="m-chips">{chips(() => setSettingsOpen(false))}</div>
            {chat.prompt.trim() && (
              <button
                type="button"
                className="m-pill"
                onClick={() => {
                  setSettingsOpen(false);
                  improve.show();
                }}
              >
                Improve prompt
              </button>
            )}
          </div>
        </Sheet>
      )}
      {modelsOpen && chat.ready && (
        <Sheet
          title="Model"
          onClose={() => {
            setModelNote('');
            setModelsOpen(false);
          }}
        >
          <div className="m-scroll">
            {modelNote && (
              <p className="m-problem" role="alert">
                {modelNote}
              </p>
            )}
            {chatId && (
              <button
                type="button"
                className="m-row"
                onClick={() => {
                  setModelsOpen(false);
                  setCompactFor(chatId);
                }}
              >
                <span>Long chats: shorten automatically</span>
              </button>
            )}
            <ModelPicker
              sessionId={chatId}
              privacyClass={chat.privacy}
              prompt={chat.prompt}
              current={{ provider: chat.selected.provider, model_id: chat.selected.model_id, hosted: chat.selected.hosted }}
              onChoose={(m) => {
                const refusal = chat.chooseModel(m);
                if (refusal) setModelNote(refusal);
                else setModelsOpen(false);
              }}
              onPinChange={chat.pinChanged}
              automatic={{ ...auto, problem: autoProblem, pinned: Boolean(chat.pinModel), choose: chat.chooseAuto }}
            />
          </div>
        </Sheet>
      )}
      {compactFor !== null && compactFor === chatId && (
        <Sheet title="Long chats" onClose={() => setCompactFor(null)}>
          <div className="m-scroll">
            <AutoCompactPanel
              key={compactFor}
              sid={compactFor}
              chatName={chatName}
              provider={(auto.unknown && !chat.pinModel) || chat.pinUnread ? undefined : autoOn ? picked?.provider : chat.selected.provider}
              modelId={(auto.unknown && !chat.pinModel) || chat.pinUnread ? undefined : autoOn ? picked?.model_id : chat.selected.model_id}
              endpoint={autoOn ? picked?.endpoint : chat.selected.endpoint}
            />
          </div>
        </Sheet>
      )}
      {privacyOpen && (
        <Sheet title="Privacy" onClose={() => setPrivacyOpen(false)}>
          <div className="m-scroll">

            {chat.lockUnknown && <p>The lock can't be read right now. Messages go as Local Only.</p>}
            {offLine && <p>{lockLine(chat.privacy, chat.gatewayLock, true)}</p>}
            {chat.airplane === 'on' && <p>{AIRPLANE_NOTE}</p>}
            {stricter && <p>This chat is {chat.effective.name}, which is stricter than your choice here, so that is what it is sent with.</p>}
            {OFFERED.map((value) => (
              <button
                key={value}
                type="button"
                className="m-row"
                aria-pressed={!chat.lockUnknown && chat.privacy === value}
                disabled={lockState === 'on' || !mayChoose(value, chat.privacy, lockState, chat.airplane)}
                onClick={() => {
                  chat.chooseLevel(value);
                  setPrivacyOpen(false);
                }}
              >
                <span>{choiceName(value, 'API allowed (your own key)')}</span>
              </button>
            ))}
            <p>{ONLY_HERE}</p>
            <p role="status">Local Only lock: {LOCK_WORDS[lockState]}</p>
            <p role="status">Airplane Mode: {AIRPLANE_WORDS[chat.airplane]}</p>
            {lockState === 'on' && <p>{LOCK_RULES}</p>}
            {chat.lockSource === 'env' && <p>Local Only is locked on by that computer and cannot be turned off here.</p>}
            {chat.lockSource !== 'env' && (
              <button type="button" className="m-pill" onClick={() => void chat.setLock(lockState !== 'on')}>
                {LOCK_BUTTON[lockState === 'on' ? 'on' : 'off']}
              </button>
            )}
            {lockState === 'unreadable' && (
              <button type="button" className="m-pill" onClick={() => void chat.readLock()}>
                Read again
              </button>
            )}
            {chat.error && <p role="alert">{chat.error}</p>}
          </div>
        </Sheet>
      )}
    </>
  );
}
