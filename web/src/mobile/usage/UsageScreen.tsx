// "Usage and limits" (#48): what the desktop's cards say, read from the same
// routes. It changes nothing. "Ask now" asks a provider for its balance, and
// only when pressed. Nothing here runs on a timer.

import { useCallback, useEffect, useRef, useState, useSyncExternalStore, type ReactNode } from 'react';
import { createCard } from '../../components/provider-balances/card';
import {
  amountWords,
  answerWords,
  bounded,
  cannotAsk,
  clockWords,
  KEY_STORED,
  NO_KEY,
  stateWords,
} from '../../components/provider-balances/logic';
import { buildHistoryDays, providerLabel, unconfirmedText as dayUnconfirmed } from '../../components/usage-meter/format';
import type { UsageHistoryResponse } from '../../components/usage-meter/types';
import {
  actorName,
  actorNotes,
  chatName,
  chatNotes,
  inputText,
  leftOutNotes,
  parseReport,
  reusedText,
  settledText,
  unconfirmedText,
  type UsageReport,
} from '../../components/usage-report/format';
import { normalizeSpendSummary, type SpendSummary } from '../settings/logic';
import { GatewayProblem, getJson, onSignOut, SIGNED_OUT } from '../shell/reach';
import { capAmount, capWords, endWords, historyOf, leftAmount, money, notesOf, type AccountNote } from './read';
import './usage.css';

const UNREADABLE = 'The answer from TOOL could not be read.';
const NOT_HERE = 'This device may not see usage. Open "Usage and limits" in a browser paired as the owner.';

interface Figures {
  caps: SpendSummary;
  notes: AccountNote[];
  report: UsageReport;
  history: UsageHistoryResponse;
}
type Key = keyof Figures;

const READS: { [K in Key]: { url: string; could: string; parse: (raw: unknown) => Figures[K] | null } } = {
  caps: { url: '/api/spend/summary', could: 'Could not read the caps.', parse: normalizeSpendSummary },
  notes: { url: '/api/spend/account-notes', could: 'Could not read your account notes.', parse: notesOf },
  report: { url: '/api/usage-report?days=30', could: 'Could not load the usage report.', parse: parseReport },
  history: { url: '/api/usage-meter/history?days=30', could: 'Could not load usage history.', parse: historyOf },
};
const KEYS = Object.keys(READS) as Key[];

interface Load<T> {
  data: T | null;
  error: string;
}
type Loads = { [K in Key]: Load<Figures[K]> };

const NOTHING: Loads = {
  caps: { data: null, error: '' },
  notes: { data: null, error: '' },
  report: { data: null, error: '' },
  history: { data: null, error: '' },
};

// One for the page: a question still on its way stays busy when the screen is left.
const card = createCard();

const lines = (notes: string[]) =>
  notes.map((n) => (
    <p className="us-quiet" key={n}>
      {n}
    </p>
  ));

/** `key` for a list where two labels can be the same, as with two currencies. */
const pair = (label: string, value: string, key: string | number = label) => (
  <div className="us-pair" key={key}>
    <dt>{label}</dt>
    <dd>{value}</dd>
  </div>
);

export default function UsageScreen() {
  const [loads, setLoads] = useState<Loads>(NOTHING);
  /** Why nothing at all is shown. */
  const [shut, setShut] = useState<'' | 'signed-out' | 'not-here'>('');
  const balances = useSyncExternalStore(card.subscribe, card.get);
  // Raised to drop what is still on its way.
  const asked = useRef<Record<Key, number>>({ caps: 0, notes: 0, report: 0, history: 0 });

  // A "Try again" leaves the page when pressed or when it has worked, so the
  // focus is given a place.
  const headings = useRef<Partial<Record<Key, HTMLHeadingElement | null>>>({});
  const toggle = useRef<HTMLButtonElement>(null);
  const retryBalances = async (button: EventTarget | undefined) => {
    await card.retry();
    const held = document.activeElement === button || document.activeElement === document.body;
    if (!card.get().problem && held) toggle.current?.focus();
  };

  const dropAll = useCallback(() => {
    for (const key of KEYS) asked.current[key] += 1;
  }, []);

  const read = useCallback(
    async <K extends Key>(key: K) => {
      const mine = ++asked.current[key];
      const put = (next: Load<Figures[K]>) => setLoads((all) => ({ ...all, [key]: next }));
      put({ data: null, error: '' });
      const { url, could, parse } = READS[key];
      try {
        const raw = await getJson<unknown>(url, could);
        if (mine !== asked.current[key]) return;
        const data = parse(raw);
        put(data === null ? { data: null, error: `${could} ${UNREADABLE}` } : { data, error: '' });
      } catch (e) {
        if (mine !== asked.current[key]) return;
        const status = e instanceof GatewayProblem ? e.status : null;
        // Every route here is the owner's alone.
        if (status === 403) {
          dropAll();
          card.close();
          setLoads(NOTHING);
          setShut('not-here');
          return;
        }
        const why = status === 200 ? UNREADABLE : e instanceof GatewayProblem ? e.message : '';
        put({ data: null, error: why.startsWith(could) ? why : `${could} ${why}`.trim() });
      }
    },
    [dropAll],
  );

  const readAll = useCallback(() => {
    setShut('');
    for (const key of KEYS) void read(key);
  }, [read]);

  useEffect(() => {
    readAll();
    const forget = onSignOut(() => {
      dropAll();
      setLoads(NOTHING);
      setShut('signed-out');
    });
    return () => {
      forget();
      dropAll();
      card.close();
    };
  }, [readAll, dropAll]);

  if (shut) {
    return (
      <div className="us-root">
        <p role="status">{shut === 'not-here' ? NOT_HERE : `${SIGNED_OUT} Nothing is shown.`}</p>
        <button type="button" className="btn" onClick={readAll}>
          Try again
        </button>
      </div>
    );
  }

  const section = <K extends Key>(key: K, heading: string, body: (data: Figures[K]) => ReactNode) => {
    const { data, error } = loads[key];
    return (
      <section className="us-section" aria-labelledby={`us-${key}`}>
        <h2
          id={`us-${key}`}
          tabIndex={-1}
          ref={(el) => {
            headings.current[key] = el;
          }}
        >
          {heading}
        </h2>
        {error ? (
          <div>
            <p role="alert">{error}</p>
            <button
              type="button"
              className="btn"
              onClick={() => {
                headings.current[key]?.focus();
                void read(key);
              }}
            >
              Try again<span className="us-hidden">: {heading}</span>
            </button>
          </div>
        ) : data === null ? (
          <p role="status">Loading…</p>
        ) : (
          body(data as Figures[K])
        )}
      </section>
    );
  };

  const caps = (spend: SpendSummary) => (
    <>
      {spend.budgets.length === 0 && <p>TOOL listed no caps.</p>}
      <ul className="us-list">
        {spend.budgets.map((b) => (
          <li key={b.provider}>
            <h3>{providerLabel(b.provider)}</h3>
            <dl>
              {pair('Left', leftAmount(b.remainingUsd))}
              {pair('Cap', capAmount(b.capUsd))}
              {pair('Counted', capAmount(b.spentUsd))}
            </dl>
            {capWords(b.state, b.note) && <p className="us-quiet">{capWords(b.state, b.note)}</p>}
          </li>
        ))}
      </ul>
      {spend.runLimitsError && <p>Run limits could not be read: {bounded(spend.runLimitsError)}</p>}
      <p className="us-quiet">Counted means: {spend.spentIncludes ? bounded(spend.spentIncludes) : 'not known'}.</p>
      <p className="us-quiet">Counted since TOOL began recording. It does not start again each month.</p>
    </>
  );

  const notes = (list: AccountNote[]) => (
    <>
      {list.length === 0 && <p>No notes. You can add an end date on the computer, under Metrics &amp; Usage.</p>}
      <ul className="us-list">
        {list.map((n) => (
          <li key={n.provider}>
            <h3>{providerLabel(n.provider)}</h3>
            <p>{endWords(n)}</p>
            <p className="us-quiet">{bounded(n.note) || 'no note'}</p>
          </li>
        ))}
      </ul>
      <p className="us-quiet">Only what you typed. TOOL looks nothing up.</p>
    </>
  );

  const who = (report: UsageReport) => (
    <>
      {report.by_actor.rows.length === 0 && <p>No paid calls in this period.</p>}
      <ul className="us-list">
        {report.by_actor.rows.map((a) => (
          <li key={`${a.kind}:${a.name ?? ''}`}>
            <h3>{actorName(a)}</h3>
            <dl>
              {pair('Calls', a.calls.toLocaleString('en-US'))}
              {pair('Settled', settledText(a))}
              {pair('Not confirmed', unconfirmedText(a))}
            </dl>
            {lines(actorNotes(a))}
          </li>
        ))}
      </ul>
      {lines(leftOutNotes(report.by_actor))}
      <p className="us-quiet">
        Settled is the cost TOOL recorded for finished calls; some are estimates. Not confirmed covers calls that are still
        running or whose cost is not certain.
      </p>

      <h2>How much was reused from the provider's cache</h2>
      {report.by_chat.rows.length === 0 && <p>No calls in this period.</p>}
      <ul className="us-list">
        {report.by_chat.rows.map((c, i) => (
          <li key={i}>
            <h3>{chatName(c)}</h3>
            <dl>
              {pair('Calls', c.calls.toLocaleString('en-US'))}
              {pair('Input tokens', inputText(c))}
              {pair('Reused from cache', reusedText(c))}
            </dl>
            {lines(chatNotes(c))}
          </li>
        ))}
      </ul>
      {lines(leftOutNotes(report.by_chat))}
      <p className="us-quiet">Token figures count only the calls that reported cache use.</p>
    </>
  );

  const history = (h: UsageHistoryResponse) => (
    <>
      <p className="us-quiet">
        {h.from} to {h.to} ({h.currency})
      </p>
      <ul className="us-list">
        {buildHistoryDays(h).map((item) => {
          if (item.kind === 'empty') {
            return (
              <li key={item.date} className="us-day">
                <span>{item.date}</span> <span className="us-quiet">no paid calls</span>
              </li>
            );
          }
          const { row } = item;
          const amount = row.no_cost ? null : dayUnconfirmed(row, h.currency);
          const unconfirmed = amount !== null && row.unconfirmed?.kind === 'estimated' ? `${amount} (estimated)` : amount;
          return (
            <li key={`${row.date}:${row.provider}`}>
              <h3>
                {row.date} · {providerLabel(row.provider)}
              </h3>
              <dl>
                {pair('Settled', row.no_cost ? 'No cost' : money(row.spent, h.currency))}
                {!row.no_cost && row.reserved?.value !== 0 && pair('Reserved', money(row.reserved, h.currency))}
                {unconfirmed !== null && pair('Not confirmed', unconfirmed)}
              </dl>
            </li>
          );
        })}
      </ul>
      <p className="us-quiet">
        Reserved is held for calls that are still running. Not confirmed is for calls whose cost is not certain.
      </p>
    </>
  );

  // Times are told as of the last read; nothing here moves them on.
  const readAt = new Date(balances.readAt ?? 0);

  return (
    <div className="us-root">
      <button type="button" className="btn" onClick={readAll}>
        Refresh<span className="us-hidden"> the figures</span>
      </button>

      {section('caps', 'Left under each cap', caps)}

      <section className="us-section" aria-labelledby="us-balances">
        <h2 id="us-balances">Provider balances</h2>
        <button
          ref={toggle}
          type="button"
          className="btn"
          aria-expanded={balances.open}
          aria-describedby="us-opening"
          onClick={() => (balances.open ? card.close() : void card.open())}
        >
          {balances.open ? 'Hide balances' : 'Show balances'}
        </button>
        <p className="us-quiet" id="us-opening">
          Opening this, and each question here, asks the providers you switched on. Each is asked at most every 15 minutes,
          unless you press Ask now.
        </p>
        <p role="status">{balances.status}</p>
        {balances.open && (
          <>
            {balances.problem && (
              <div>
                <p>
                  {balances.status.endsWith(balances.problem) ? '' : balances.problem}
                  {balances.providers ? ' What is shown may be out of date.' : ''}
                </p>
                <button
                  type="button"
                  className="btn"
                  aria-disabled={balances.reading || undefined}
                  onClick={(e) => void retryBalances(e?.currentTarget)}
                >
                  Try again<span className="us-hidden">: Provider balances</span>
                </button>
              </div>
            )}
            {/* Always there, so the words are announced when they come. */}
            <div role="status">{balances.localOnly && <p id="us-local-only">{balances.offWords}</p>}</div>
            {balances.providers?.length === 0 && <p>TOOL listed no providers.</p>}
            <ul className="us-list">
              {balances.providers?.map((entry) => {
                const busy = balances.busy[entry.provider];
                const answer = answerWords(entry, readAt);
                const refused = cannotAsk(entry, balances.localOnly);
                const why = entry.enabled ? 'It cannot be asked without a stored key.' : 'It cannot be asked while it is off.';
                return (
                  <li key={entry.provider}>
                    <h3>{entry.name}</h3>
                    <p>{stateWords(entry.state)}</p>
                    <p className="us-quiet">{entry.key_stored ? KEY_STORED : NO_KEY}</p>
                    {entry.amounts.length > 0 ? (
                      <dl>{entry.amounts.map((a, i) => pair(a.label, amountWords(a), i))}</dl>
                    ) : (
                      <p>Balance: unknown</p>
                    )}
                    {answer && <p className="us-quiet">{answer}</p>}
                    {entry.note && <p className="us-quiet">{entry.note}</p>}
                    <button
                      type="button"
                      className="btn"
                      aria-disabled={busy || refused ? true : undefined}
                      aria-describedby={balances.localOnly ? 'us-local-only' : `us-asks-${entry.provider}`}
                      onClick={() => void card.ask(entry.provider)}
                    >
                      Ask now<span className="us-hidden"> about {entry.name}</span>
                    </button>
                    {!balances.localOnly && (
                      <p className="us-quiet" id={`us-asks-${entry.provider}`}>
                        {refused ? why : `Ask now sends a request to ${entry.name}.`}
                      </p>
                    )}
                    {busy && <p>{busy}</p>}
                    {balances.said[entry.provider] && <p>{balances.said[entry.provider]}</p>}
                  </li>
                );
              })}
            </ul>
            {balances.readAt !== null && <p className="us-quiet">Read at {clockWords(readAt, readAt)}.</p>}
            <p className="us-quiet">Turn asking on or off, and add keys, on the computer.</p>
          </>
        )}
      </section>

      {section('notes', 'Account end dates', notes)}
      {section('report', 'Who used paid models (last 30 days)', who)}
      {section('history', 'History (30 days)', history)}
    </div>
  );
}
