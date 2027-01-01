import { useEffect, useLayoutEffect, useRef, useState, type ReactNode, type RefObject } from 'react';
import { SendChoices, sendModeOf } from '../../components/ChatQueue';
import { SIDE_NOTE } from '../../components/autoModel';
import { BtwPanel } from '../../components/BtwPanel';
import { unsureNote } from '../../components/privacyLevel';
import { UsageMeterStrip } from '../../components/usage-meter/UsageMeterStrip';
import { useHeight } from '../shell/device';
import { Icon } from '../shell/icons';
import { ICONS } from '../shell/iconPaths';
import type { Chat } from './useChat';
import { useDictation } from './useDictation';

/** Send and Stop share a place: a tap meant for one must not land on the other. */
const STOP_AFTER_MS = 500;

interface Props {
  chat: Chat;
  chatId: string | null;
  /** Opens model and privacy, when there is no height to show them. */
  onSettings: () => void;
  /** Home is the screen shown. */
  active: boolean;
  openVoice: () => void;
  /** Shown above the box: the line of Improve prompt. */
  above?: ReactNode;
  /** The message box, for Home to put the focus back into. */
  boxRef?: RefObject<HTMLTextAreaElement | null>;
}

export function Composer({ chat, chatId, onSettings, active, openVoice, above, boxRef }: Props) {
  const { prompt, slash, sending, btw } = chat;
  const own = useRef<HTMLTextAreaElement>(null);
  const box = boxRef ?? own;
  /** When dictated text last arrived: a press meant for before it sends nothing. */
  const arrived = useRef(-STOP_AFTER_MS);
  const justArrived = () => performance.now() - arrived.current < STOP_AFTER_MS;
  const dictation = useDictation({ chat, active, openVoice, box, onAdded: () => (arrived.current = performance.now()) });
  const short = useHeight() === 'short';
  const since = useRef(-STOP_AFTER_MS);
  const was = useRef(sending);
  // Before the new button can be tapped.
  useLayoutEffect(() => {
    if (was.current === sending) return;
    was.current = sending;
    since.current = performance.now();
  }, [sending]);
  /** Why a press that came too soon did nothing. */
  const [early, setEarly] = useState<'button' | 'text' | null>(null);
  useEffect(() => {
    if (!early) return;
    const timer = window.setTimeout(() => setEarly(null), 1500);
    return () => window.clearTimeout(timer);
  }, [early]);
  const press = (act: () => void) => () => {
    if (performance.now() - since.current < STOP_AFTER_MS) setEarly('button');
    else {
      setEarly(null);
      act();
    }
  };
  /** For what sends the box's words: not right after dictated text arrived. */
  const unlessNew = (act: () => void) => () => {
    if (justArrived()) setEarly('text');
    else act();
  };
  /** Into the queue without the command reader, which has to be told. */
  const queue = (mode: Parameters<Chat['queueDraft']>[0]) => {
    slash.sent();
    void chat.queueDraft(mode);
  };
  // A key held down must not press again once the button has changed.
  const noRepeat = (e: { key: string; repeat: boolean; preventDefault: () => void }) => {
    if (e.repeat && e.key === 'Enter') e.preventDefault();
  };
  return (
    // Its own class: other screens use the dock too, and keep their header.
    <div className="m-dock m-home-dock" data-short={short || undefined}>
      {/* The alert is always there, so a refusal is announced when it arrives. */}
      <div className={chat.error ? 'm-problem m-error' : 'm-hidden'}>
        <span role="alert">{chat.error}{chat.error && chat.errorHint && <><br />{chat.errorHint}</>}</span>
        {chat.error && !sending && (chat.streamingText !== null || chat.unsure) && (
          <button type="button" className="m-text-button" onClick={chat.reconnect}>
            Look again
          </button>
        )}
        {chat.error && (
          <button type="button" className="m-text-button" aria-label="Close error" onClick={chat.closeError}>
            Close
          </button>
        )}
      </div>
      {chat.runNote && (
        <div className="m-problem m-error" data-run-note>
          <span role="alert">{chat.runNote}</span>
          <button type="button" className="m-text-button" onClick={chat.reconnect}>
            Look again
          </button>
          <button type="button" className="m-text-button" aria-label="Close this notice about the reply" onClick={chat.closeRunNote}>
            Close
          </button>
        </div>
      )}
      {chat.linesUnread && (
        <div className="m-problem m-error">
          <span role="alert">This chat&apos;s messages could not be read. {chat.linesUnread}</span>
          <button type="button" className="m-text-button" onClick={chat.readLines}>
            Try again
          </button>
        </div>
      )}
      {chat.kept && !chat.asking && (
        <div className="m-problem m-error">
          <span role="alert">{chat.kept}</span>
          <button type="button" className="m-text-button" aria-label="Close message notice" onClick={chat.closeKept}>
            Close
          </button>
        </div>
      )}
      {chat.lockNote && !chat.asking && (
        <div className="m-problem m-error">
          <span role="alert">{chat.lockNote}</span>
          <button type="button" className="m-text-button" aria-label="Close privacy notice" onClick={chat.closeLockNote}>
            Close
          </button>
        </div>
      )}
      {/* Always there, so it is announced. */}
      <p className="m-note" role="status">
        {chat.ready && unsureNote(chat.chosen, chat.gatewayLock !== 'unknown' ? chat.gatewayLock : chat.lockUnknown ? 'unreadable' : 'loading', chat.airplane)}
      </p>
      {chat.holding && (
        <p className="m-note" role="status">
          Still sending. Your new text is kept in the box.
        </p>
      )}
      {btw && btw.sid === chatId && (
        <div className="m-extra">
          <BtwPanel
            key={btw.n}
            sessionId={btw.sid}
            question={btw.question}
            onAsked={() => chat.setBtw((b) => b && { ...b, question: '' })}
            models={chat.options}
            current={chat.autoOn || (chat.auto.unknown && !chat.pinModel) ? { provider: 'automatic', model_id: '', label: '', residency: '' } : chat.selected}
            checkCurrent={chat.sideModel}
            privacyClass={chat.privacy}
            onClose={() => chat.setBtw(null)}
            onAddToChat={(t) => chat.changePrompt(prompt ? `${prompt}\n\n${t}` : t)}
          />
          {chat.autoOn && <p className="m-note">{SIDE_NOTE}</p>}
        </div>
      )}
      {chat.asking && (
        <div className="m-problem m-ask">
          <span role="alert">Harness can't tell yet whether this message arrived.</span>
          <button type="button" className="m-text-button" onClick={unlessNew(chat.sendAnyway)}>
            Send it again
          </button>
          <button type="button" className="m-text-button" onClick={chat.keepWaiting}>
            Wait
          </button>
        </div>
      )}
      <div className="m-extra">
        {chat.queuePanel}
        {slash.menu}
      </div>
      {sending && (
        <div className="m-choices">
          <SendChoices disabled={!prompt.trim()} onSend={(mode) => unlessNew(() => queue(mode))()} />
        </div>
      )}
      <UsageMeterStrip
        chatId={chatId}
        selectedModel={chat.autoOn ? chat.picked?.model_id : chat.selected.model_id}
        selectedProvider={chat.autoOn ? chat.picked?.provider : chat.selected.provider}
        sending={sending}
        liveTokPerSec={chat.metrics?.tokPerSec}
        refreshKey={chat.events.length}
      />
      {above}
      {dictation.bar}
      <div className="m-composer">
        {/* Always there, so it is announced. It lies over what is above the box and moves nothing. */}
        <p className="m-early" role="status">
          {early === 'button' && 'That button had just changed, so the press did nothing.'}
          {early === 'text' && 'Dictated text had just arrived, so the press did nothing.'}
        </p>
        <button
          type="button"
          className="m-icon m-settings"
          aria-label="Model and privacy"
          // Keeps the keyboard up, so the button does not move under the finger.
          onMouseDown={(e) => e.preventDefault()}
          onClick={onSettings}
        >
          <Icon path={ICONS.sliders} />
        </button>
        <textarea
          ref={box}
          aria-label="Message"
          placeholder="Message"
          rows={1}
          value={prompt}
          onChange={(e) => chat.changePrompt(e.target.value)}
          {...slash.inputProps}
          onKeyDown={(e) => {
            // Pressed as dictated text arrives: meant for what was there before.
            // (A held key is already ignored by the command reader below.)
            if (e.key === 'Enter' && !e.shiftKey && justArrived()) {
              e.preventDefault();
              setEarly('text');
              return;
            }
            if (slash.onKeyDown(e)) return;
            if (e.key === 'Enter' && !e.shiftKey) {
              e.preventDefault();
              if (sending && sendModeOf(e) !== 'queue') queue(sendModeOf(e));
              else void slash.submit();
            }
          }}
        />
        {dictation.button}
        {sending ? (
          <button
            type="button"
            className="m-round"
            style={early ? { opacity: 0.45 } : undefined}
            onClick={press(() => void chat.stop())}
            onKeyDown={noRepeat}
            aria-label="Stop the reply"
          >
            <Icon path={ICONS.stop} />
          </button>
        ) : (
          <button
            type="button"
            className="m-round"
            style={early ? { opacity: 0.45 } : undefined}
            onClick={() => unlessNew(press(() => void slash.submit()))()}
            onKeyDown={noRepeat}
            disabled={!prompt.trim()}
            aria-label="Send"
          >
            <Icon path={ICONS.send} />
          </button>
        )}
      </div>
    </div>
  );
}
