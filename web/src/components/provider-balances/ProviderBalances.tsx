import React, { useEffect, useRef, useSyncExternalStore } from 'react';
import { createCard, KEY_PROVIDER } from './card';
import { amountWords, answerWords, cannotAsk, KEY_STORED, NO_KEY, stateWords, clockWords, type Entry } from './logic';
import './provider-balances.css';

// One for the page: a change still on its way stays busy when the card is left.
const card = createCard();

const Provider: React.FC<{ entry: Entry; readAt: Date; busy?: string; said?: string; localOnly: boolean }> = ({
  entry,
  readAt,
  busy,
  said,
  localOnly,
}) => {
  const field = useRef<HTMLInputElement>(null);
  const id = `pb-${entry.provider}`;
  const answer = answerWords(entry, readAt);
  const state = stateWords(entry.state);

  return (
    <li className="pb-provider">
      <h5 className="pb-name">{entry.name}</h5>
      <label className="pb-switch">
        <input
          type="checkbox"
          role="switch"
          checked={entry.enabled}
          aria-disabled={busy ? true : undefined}
          aria-describedby={`${id}-means`}
          onChange={(e) => void card.setEnabled(entry.provider, e.target.checked)}
        />
        <span>Ask {entry.name} for the balance</span>
      </label>
      <p className="pb-quiet" id={`${id}-means`}>
        {entry.what_on_means}
      </p>
      <p>{state}</p>
      {(entry.key_stored || state !== NO_KEY) && <p className="pb-quiet">{entry.key_stored ? KEY_STORED : NO_KEY}</p>}
      {!entry.key_stored && entry.provider !== KEY_PROVIDER && (
        <p className="pb-quiet">Store its key under Providers &amp; BYOK Vault.</p>
      )}
      {entry.amounts.length > 0 ? (
        <dl className="pb-amounts">
          {entry.amounts.map((a, i) => (
            <div key={i}>
              <dt>{a.label}</dt>
              <dd>{amountWords(a)}</dd>
            </div>
          ))}
        </dl>
      ) : (
        <p>Balance: unknown</p>
      )}
      {answer && <p className="pb-quiet">{answer}</p>}
      {entry.note && <p className="pb-quiet">{entry.note}</p>}
      <button
        type="button"
        className="btn sm"
        aria-disabled={busy || cannotAsk(entry, localOnly) ? true : undefined}
        aria-describedby={localOnly ? 'pb-local-only' : undefined}
        onClick={() => void card.ask(entry.provider)}
      >
        Ask now<span className="pb-hidden"> about {entry.name}</span>
      </button>
      {entry.provider === KEY_PROVIDER && (
        <form
          className="pb-key"
          onSubmit={(e) => {
            e.preventDefault();
            if (field.current) void card.saveKey(field.current);
          }}
        >
          <label htmlFor={`${id}-key`}>{entry.name} key</label>
          <input ref={field} id={`${id}-key`} className="text-input" type="password" autoComplete="new-password" spellCheck={false} />
          <button type="submit" className="btn sm" aria-disabled={busy ? true : undefined}>
            Store key
          </button>
        </form>
      )}
      {busy && <p>{busy}</p>}
      {said && <p className="pb-said">{said}</p>}
    </li>
  );
};

export const ProviderBalances: React.FC = () => {
  const view = useSyncExternalStore(card.subscribe, card.get);
  // Leaving the panel closes the card: it starts closed the next time.
  useEffect(() => () => card.close(), []);
  // Times are told as of the last read; nothing here moves them on.
  const readAt = new Date(view.readAt ?? 0);
  const toggle = useRef<HTMLButtonElement>(null);
  // The button goes away when the list is read, so focus is given a place.
  const retry = async (button: HTMLButtonElement) => {
    await card.retry();
    const held = document.activeElement === button || document.activeElement === document.body;
    if (!card.get().problem && held) toggle.current?.focus();
  };

  return (
    <section className="pb-card" aria-labelledby="pb-title">
      <h4 id="pb-title" className="pb-title">
        Provider balances
      </h4>
      <button
        ref={toggle}
        type="button"
        className="btn sm"
        aria-expanded={view.open}
        aria-describedby="pb-opening"
        onClick={() => (view.open ? card.close() : void card.open())}
      >
        {view.open ? 'Hide balances' : 'Show balances'}
      </button>
      <p className="pb-quiet" id="pb-opening">
        Opening this, and each change or question here, asks the providers you switched on. Each is asked at most every 15 minutes,
        unless you press Ask now.
      </p>
      <p className="pb-status" role="status">
        {view.status}
      </p>
      {view.open && (
        <>
          {view.problem && (
            <div className="pb-problem">
              <p>
                {view.status.endsWith(view.problem) ? '' : view.problem}
                {view.providers ? ' What is shown may be out of date.' : ''}
              </p>
              <button type="button" className="btn sm" aria-disabled={view.reading ? true : undefined} onClick={(e) => void retry(e.currentTarget)}>
                Try again
              </button>
            </div>
          )}
          {/* Always there, so the words are announced when they come. */}
          <div role="status">{view.localOnly && <p id="pb-local-only">{view.offWords}</p>}</div>
          {!view.localOnly && view.providers && (
            <p className="pb-quiet">
              This card follows Airplane Mode and Local Only for the whole gateway (Settings), not the Local Only switch at the side.
            </p>
          )}
          {view.providers?.length === 0 && <p>TOOL listed no providers.</p>}
          {view.providers && (
            <ul className="pb-list">
              {view.providers.map((entry) => (
                <Provider
                  key={entry.provider}
                  entry={entry}
                  readAt={readAt}
                  busy={view.busy[entry.provider]}
                  said={view.said[entry.provider]}
                  localOnly={view.localOnly}
                />
              ))}
            </ul>
          )}
          {view.readAt !== null && <p className="pb-quiet">Read at {clockWords(readAt, readAt)}.</p>}
        </>
      )}
    </section>
  );
};
