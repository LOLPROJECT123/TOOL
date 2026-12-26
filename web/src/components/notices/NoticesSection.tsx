import React, { useEffect, useRef, useState, useSyncExternalStore } from 'react';
import { createNotices } from './card';
import {
  BALANCE_PROVIDERS,
  detailWords,
  nothingWords,
  noticeWords,
  subjectWords,
  UNREAD_WORDS,
  type Limit,
  type Notice,
} from './logic';
import './notices.css';

// One for the page, like the balances card.
const notices = createNotices();

const LimitForm: React.FC<{ busy: boolean }> = ({ busy }) => {
  const [provider, setProvider] = useState(BALANCE_PROVIDERS[0].id);
  const [currency, setCurrency] = useState('USD');
  const [limit, setLimit] = useState('');
  const save = (e: React.FormEvent) => {
    e.preventDefault();
    if (!busy && limit.trim()) void notices.saveLimit(provider, currency.trim().toUpperCase(), limit.trim());
  };
  return (
    <form className="nt-form" onSubmit={save}>
      <label>
        Provider
        <select className="select-pill" value={provider} onChange={(e) => setProvider(e.target.value)}>
          {BALANCE_PROVIDERS.map((p) => (
            <option key={p.id} value={p.id}>
              {p.name}
            </option>
          ))}
        </select>
      </label>
      <label>
        Currency
        <input className="input nt-currency" value={currency} maxLength={3} onChange={(e) => setCurrency(e.target.value)} />
      </label>
      <label>
        Warn below
        <input className="input nt-amount" inputMode="decimal" value={limit} maxLength={24} onChange={(e) => setLimit(e.target.value)} />
      </label>
      <button type="submit" className="btn sm" aria-disabled={busy || !limit.trim()}>
        Save limit
      </button>
    </form>
  );
};

/** Failed chat replies, a low balance and a reached cap. */
export const NoticesSection: React.FC = () => {
  const view = useSyncExternalStore(notices.subscribe, notices.get);
  const heading = useRef<HTMLHeadingElement>(null);
  const limitsSummary = useRef<HTMLElement>(null);

  useEffect(() => {
    void notices.open();
    return notices.close;
  }, []);

  const putAway = async (n: Notice) => {
    if (view.busy) return;
    await notices.putAway(n);
    // The button went with its notice: the focus would be lost.
    if (document.activeElement === document.body) heading.current?.focus();
  };
  const remove = async (l: Limit) => {
    if (view.busy) return;
    await notices.saveLimit(l.provider, l.currency, '');
    if (document.activeElement === document.body) (limitsSummary.current ?? heading.current)?.focus();
  };
  const { report } = view;
  const nothing = report ? nothingWords(report) : '';

  return (
    <section className="nt-section" aria-labelledby="nt-title">
      <div className="nt-head">
        <h4 id="nt-title" tabIndex={-1} ref={heading}>
          Notices
        </h4>
        <button type="button" className="btn sm" aria-disabled={view.reading} onClick={() => void notices.refresh()}>
          {view.problem ? 'Try again' : 'Check again'}
        </button>
      </div>

      <p className="nt-text" role="status">
        {view.status}
      </p>
      {view.problem && (
        <p className="nt-text nt-problem" role="alert">
          {view.problem}
        </p>
      )}
      {!report && view.reading && <p className="nt-text">Reading the notices…</p>}

      {report && (
        <>
          {[...report.unread.map((u) => UNREAD_WORDS[u]), ...report.chat_gaps].map((line) => (
            <p className="nt-text nt-quiet" key={line}>
              {line}
            </p>
          ))}
          {nothing && <p className="nt-text">{nothing}</p>}
          <ul className="nt-list">
            {report.notices.map((n, i) => {
              const open = view.shown.includes(n.key);
              return (
                <li key={n.key} className="nt-notice">
                  <p id={`nt-words-${i}`}>{noticeWords(n)}</p>
                  <div className="nt-buttons">
                    <button
                      type="button"
                      className="btn sm"
                      aria-expanded={open}
                      aria-label={`${open ? 'Hide' : 'Show'}: ${subjectWords(n)}`}
                      aria-describedby={`nt-words-${i}`}
                      onClick={() => notices.toggle(n.key)}
                    >
                      {open ? 'Hide' : 'Show'}
                    </button>
                    <button
                      type="button"
                      className="btn sm"
                      aria-disabled={view.busy}
                      aria-label={`Put away: ${subjectWords(n)}`}
                      aria-describedby={`nt-words-${i}`}
                      onClick={() => void putAway(n)}
                    >
                      Put away
                    </button>
                  </div>
                  {open && (
                    <ul className="nt-details">
                      {detailWords(n).map((line, at) => (
                        <li key={at}>{line}</li>
                      ))}
                    </ul>
                  )}
                </li>
              );
            })}
          </ul>

          <details className="nt-limits">
            <summary ref={limitsSummary}>Low balance limits</summary>
            <p className="nt-text nt-quiet">
              TOOL warns about a low balance only for a limit you set here. It uses the last balance it got, and sends
              nothing to do so. Turn balances on under Metrics &amp; Usage.
            </p>
            <ul className="nt-list">
              {report.limits.map((l) => (
                <li key={`${l.provider} ${l.currency}`} className="nt-limit">
                  <span>
                    {l.name}: warn below {l.limit} {l.currency}
                    {l.problem && <span className="nt-quiet"> · {l.problem}</span>}
                  </span>
                  <button
                    type="button"
                    className="btn sm"
                    aria-disabled={view.busy}
                    aria-label={`Remove the ${l.name} ${l.currency} limit`}
                    onClick={() => void remove(l)}
                  >
                    Remove
                  </button>
                </li>
              ))}
            </ul>
            <LimitForm busy={view.busy} />
          </details>
        </>
      )}
    </section>
  );
};
