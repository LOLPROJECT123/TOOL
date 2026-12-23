import { SendChoices, sendModeOf } from '../../components/ChatQueue';
import { BtwPanel } from '../../components/BtwPanel';
import { Icon } from '../shell/icons';
import { ICONS } from '../shell/iconPaths';
import type { Chat } from './useChat';

export function Composer({ chat, chatId }: { chat: Chat; chatId: string | null }) {
  const { prompt, slash, sending, btw } = chat;
  return (
    <div className="m-dock">
      {chat.error && (
        <div className="m-problem" role="alert">
          {chat.error}
          {sending ? null : chat.streamingText !== null && (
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
          <button type="button" className="m-round" onClick={() => void chat.stop()} aria-label="Stop the reply">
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
