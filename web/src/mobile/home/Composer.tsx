import { useLayoutEffect, useRef } from 'react';
import { SendChoices, sendModeOf } from '../../components/ChatQueue';
import { BtwPanel } from '../../components/BtwPanel';
import { UsageMeterStrip } from '../../components/usage-meter/UsageMeterStrip';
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
  const since = useRef(0);
  const was = useRef(sending);
  // Before the new button can be tapped.
  useLayoutEffect(() => {
    if (was.current === sending) return;
    was.current = sending;
    since.current = performance.now();
  }, [sending]);
  const justSwapped = () => performance.now() - since.current < STOP_AFTER_MS;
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
      {chat.kept && !chat.asking && (
        <div className="m-problem m-error" role="alert">
          {chat.kept}
          <button type="button" className="m-text-button" onClick={chat.closeKept}>
            Close
          </button>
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
      <UsageMeterStrip
        chatId={chatId}
        selectedModel={chat.selected.model_id}
        selectedProvider={chat.selected.provider}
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
          <button type="button" className="m-round" onClick={() => {
              if (!justSwapped()) void chat.stop();
            }} aria-label="Stop the reply">
            <Icon path={ICONS.stop} />
          </button>
        ) : (
          <button type="button" className="m-round" onClick={(e) => {
              // `detail` is 0 for a press from the keyboard, which cannot miss.
              if (e.detail === 0 || !justSwapped()) void slash.submit();
            }} disabled={!prompt.trim()} aria-label="Send">
            <Icon path={ICONS.send} />
          </button>
        )}
      </div>
    </div>
  );
}
