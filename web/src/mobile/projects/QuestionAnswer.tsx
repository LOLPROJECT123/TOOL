import { useId, useSyncExternalStore } from 'react';
import { MAY_NOT_ANSWER, answerState, canAnswer, sendAnswer, typeAnswer } from './projects';
import type { InboxCard } from './projects';

/** The box to answer one question card in words. Nothing for other cards. */
export default function QuestionAnswer({ card }: { card: InboxCard }) {
  const now = useSyncExternalStore(answerState.subscribe, answerState.get);
  const id = useId();
  if (!canAnswer(card)) return null;
  if (now.refused) return <div className="m-note">{MAY_NOT_ANSWER}</div>;
  const words = now.words[card.id] ?? '';
  const sending = now.sending[card.id] === true;

  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        void sendAnswer(card);
      }}
    >
      <div className="m-proj-field">
        <label htmlFor={id}>Your answer</label>
        <input
          id={id}
          type="text"
          aria-label={`Your answer to “${card.title}”`}
          value={words}
          onChange={(e) => typeAnswer(card.id, e.target.value)}
          readOnly={sending}
        />
      </div>
      <div className="m-proj-actions">
        <button type="submit" className="m-pill m-strong" disabled={sending || !words.trim()}>
          {sending ? 'Sending…' : 'Send answer'}
        </button>
      </div>
    </form>
  );
}
