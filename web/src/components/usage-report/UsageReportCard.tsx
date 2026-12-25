import React, { useEffect, useState } from 'react';
import { getJson } from '../../mobile/shell/reach';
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
} from './format';
import './usage-report.css';

const PERIODS = [7, 30, 90];
const COULD_NOT = 'Could not load the usage report.';

const Notes: React.FC<{ notes: string[] }> = ({ notes }) => (
  <>
    {notes.map((n) => (
      <span className="ur-note" key={n}>
        {n}
      </span>
    ))}
  </>
);

export const UsageReportCard: React.FC = () => {
  const [days, setDays] = useState(30);
  const [asked, setAsked] = useState(0);
  const [report, setReport] = useState<UsageReport | null>(null);
  const [error, setError] = useState('');

  useEffect(() => {
    const leave = new AbortController();
    setReport(null);
    setError('');
    getJson<unknown>(`/api/usage-report?days=${days}`, COULD_NOT, { signal: leave.signal })
      .then((raw) => {
        if (leave.signal.aborted) return;
        const parsed = parseReport(raw);
        if (parsed) setReport(parsed);
        else setError(COULD_NOT);
      })
      .catch((e: unknown) => {
        if (!leave.signal.aborted) setError(e instanceof Error ? e.message : COULD_NOT);
      });
    return () => leave.abort();
  }, [days, asked]);

  return (
    <div className="card ur-card">
      <div className="card-header ur-header">
        <h3 className="card-title">Who used paid models</h3>
        <div className="ur-controls">
          <label className="ur-period">
            Period
            <select className="select-pill" value={days} onChange={(e) => setDays(Number(e.target.value))}>
              {PERIODS.map((p) => (
                <option key={p} value={p}>
                  Last {p} days
                </option>
              ))}
            </select>
          </label>
          <button type="button" className="btn sm" onClick={() => setAsked((n) => n + 1)}>
            Refresh
          </button>
        </div>
      </div>

      <p className="ur-text" role="status">
        {error || (report ? '' : 'Loading…')}
      </p>

      {report && (
        <>
          {report.by_actor.rows.length === 0 ? (
            <p className="ur-text">No paid calls in this period.</p>
          ) : (
            <table className="data-table ur-table">
              <thead>
                <tr>
                  <th>Who</th>
                  <th>Calls</th>
                  <th>Settled</th>
                  <th>Not confirmed</th>
                </tr>
              </thead>
              <tbody>
                {report.by_actor.rows.map((a) => (
                  <tr key={`${a.kind}:${a.name ?? ''}`}>
                    <td data-label="Who">
                      <span>
                        {actorName(a)}
                        <Notes notes={actorNotes(a)} />
                      </span>
                    </td>
                    <td data-label="Calls">{a.calls.toLocaleString('en-US')}</td>
                    <td data-label="Settled" className="mono">
                      {settledText(a)}
                    </td>
                    <td data-label="Not confirmed">{unconfirmedText(a)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
          {leftOutNotes(report.by_actor).map((n) => (
            <p className="ur-text" key={n}>
              {n}
            </p>
          ))}
          <p className="ur-text">
            Settled is the cost TOOL recorded for finished calls; some are estimates. Not confirmed covers calls that are
            still running or whose cost is not certain.
          </p>

          <h3 className="card-title ur-second">How much was reused from the provider's cache</h3>
          {report.by_chat.rows.length === 0 ? (
            <p className="ur-text">No calls in this period.</p>
          ) : (
            <table className="data-table ur-table">
              <thead>
                <tr>
                  <th>Chat</th>
                  <th>Calls</th>
                  <th>Input tokens</th>
                  <th>Reused from cache</th>
                </tr>
              </thead>
              <tbody>
                {report.by_chat.rows.map((c, i) => (
                  <tr key={i}>
                    <td data-label="Chat">
                      <span>
                        {chatName(c)}
                        <Notes notes={chatNotes(c)} />
                      </span>
                    </td>
                    <td data-label="Calls">{c.calls.toLocaleString('en-US')}</td>
                    <td data-label="Input tokens">{inputText(c)}</td>
                    <td data-label="Reused from cache">{reusedText(c)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
          {leftOutNotes(report.by_chat).map((n) => (
            <p className="ur-text" key={n}>
              {n}
            </p>
          ))}
          <p className="ur-text">Token figures count only the calls that reported cache use.</p>
        </>
      )}
    </div>
  );
};
