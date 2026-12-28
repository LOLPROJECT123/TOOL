import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { SendChoices, sendModeOf } from '../../components/ChatQueue';
import { SIDE_NOTE } from '../../components/autoModel';
import { BtwPanel } from '../../components/BtwPanel';
import { unsureNote } from '../../components/privacyLevel';
import { UsageMeterStrip } from '../../components/usage-meter/UsageMeterStrip';
import { useHeight } from '../shell/device';
import { Icon } from '../shell/icons';
import { ICONS } from '../shell/iconPaths';
import type { Chat } from './useChat';

/** Send and Stop share a place: a tap meant for one must not land on the other. */
const STOP_AFTER_MS = 500;

interface Props {
  chat: Chat;
  chatId: string | null;
  /** Opens model and privacy, when there is no height to show them. */
  onSettings: () => void;
}

export function Composer({ chat, chatId, onSettings }: Props) {
  const { prompt, slash, sending, btw } = chat;
  const short = useHeight() === 'short';
  const since = useRef(-STOP_AFTER_MS);
  const was = useRef(sending);
  // Before the new button can be tapped.
  useLayoutEffect(() => {
    if (was.current === sending) return;
    was.current = sending;
    since.current = performance.now();
  }, [sending]);
  /** A press came too soon after the button changed, and did nothing. */
  const [early, setEarly] = useState(false);
  useEffect(() => {
    if (!early) return;
    const timer = window.setTimeout(() => setEarly(false), 1500);
    return () => window.clearTimeout(timer);
  }, [early]);
  const press = (act: () => void) => () => {
    if (performance.now() - since.current < STOP_AFTER_MS) setEarly(true);
    else {
      setEarly(false);
      act();
    }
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
      <p className="m-hidden" role="status">
        {early ? 'That button had just changed, so the press did nothing.' : ''}
      </p>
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
          <button type="button" className="m-text-button" onClick={chat.sendAnyway}>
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
          <SendChoices disabled={!prompt.trim()} onSend={(mode) => void chat.queueDraft(mode)} />
        </div>
      )}
      <UsageMeterStrip
        chatId={chatId}
        selectedModel={chat.autoOn ? chat.picked?.model_id : chat.selected.model_id}
        selectedProvider={chat.autoOn ? chat.picked?.provider : chat.selected.provider}
        sending={sending}
        refreshKey={chat.events.length}
      />
      <div className="m-composer">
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
          aria-label="Message"
          placeholder="Message"
          rows={1}
          value={prompt}
          onChange={(e) => chat.changePrompt(e.target.value)}
          {...slash.inputProps}
          onKeyDown={(e) => {
            if (slash.onKeyDown(e)) return;
            if (e.key === 'Enter' && !e.shiftKey) {
              e.preventDefault();
              if (sending && sendModeOf(e) !== 'queue') void chat.queueDraft(sendModeOf(e));
              else void slash.submit();
            }
          }}
        />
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
            onClick={press(() => void slash.submit())}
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
