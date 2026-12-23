import { useEffect, useRef } from 'react';
import { SendChoices, sendModeOf } from '../../components/ChatQueue';
import { BtwPanel } from '../../components/BtwPanel';
import { Icon } from '../shell/icons';
import { ICONS } from '../shell/iconPaths';
import type { Chat } from './useChat';

/** A tap meant for Send must not land on the Stop that took its place. */
const STOP_AFTER_MS = 500;

interface Props {
  chat: Chat;
  chatId: string | null;
  /** Opens model and privacy, when there is no height to show them. */
  onSettings: () => void;
}

export function Composer({ chat, chatId, onSettings }: Props) {
  const { prompt, slash, sending, btw } = chat;
  const since = useRef(0);
  useEffect(() => {
    if (sending) since.current = performance.now();
  }, [sending]);
  return (
    <div className="m-dock">
      {chat.error && (
        <div className="m-problem m-error" role="alert">
          {chat.error}
          {sending ? null : (chat.streamingText !== null || chat.unsure) && (
            <button type="button" className="m-text-button" onClick={chat.reconnect}>
              Look again
            </button>
          )}
        </div>
      )}
      {btw && btw.sid === chatId && (
        <div className="m-extra">
          <BtwPanel
            key={btw.n}
            sessionId={btw.sid}
            question={btw.question}
            onAsked={() => chat.setBtw((b) => b && { ...b, question: '' })}
            models={chat.options}
            current={chat.selected}
            checkCurrent={chat.modelForSend}
            privacyClass={chat.privacy}
            onClose={() => chat.setBtw(null)}
            onAddToChat={(t) => chat.changePrompt(prompt ? `${prompt}\n\n${t}` : t)}
          />
        </div>
      )}
      {chat.asking && (
        <div className="m-problem m-ask" role="alert">
          Harness can't tell yet whether this message arrived.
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
          <button type="button" className="m-round" onClick={() => {
              if (performance.now() - since.current >= STOP_AFTER_MS) void chat.stop();
            }} aria-label="Stop the reply">
            <Icon path={ICONS.stop} />
          </button>
        ) : (
          <button type="button" className="m-round" onClick={() => void slash.submit()} disabled={!prompt.trim()} aria-label="Send">
            <Icon path={ICONS.send} />
          </button>
        )}
      </div>
    </div>
  );
}
