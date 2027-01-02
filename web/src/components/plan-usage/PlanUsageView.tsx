// The card as drawn from what it holds. No state of its own, so that it can be
// drawn without a browser.

import { clockWords } from '../provider-balances/logic';
import type { Card, Copied, View } from './card';
import { ageWords, complimentaryExpiryWords, UNREADABLE, type Setup } from './logic';

export const OFF_WORDS =
  'Claude Code hands its status line data to TOOL on this computer when you add one line to its settings. ' +
  'TOOL keeps only the percentages, the reset times and when they were reported, and drops the rest. ' +
  "TOOL contacts nobody and doesn't open or change that settings file.";
export const MERGE_WORDS =
  'If the file already has settings, add only the "statusLine" part inside its outer braces, with a comma between entries.';
export const NO_LINE_WORDS = 'TOOL could not work out the line to add here.';
export const REMOVE_WORDS = "You can now remove the line from Claude Code's settings.";
export const CANNOT_WORDS = "This can't be turned on here.";
export const COPY_FAILED = 'Could not copy. Select the text and copy it yourself.';
export const COMPLIMENTARY_NOTE = 'Eligibility is discretionary and capped; TOOL does not promise a free tier.';

interface CopyProps {
  which: Copied['which'];
  label: string;
  text: string;
  button: string;
  card: Card;
  copied: View['copied'];
}

function Copy({ which, label, text, button, card, copied }: CopyProps) {
  const id = `pu-${which}`;
  const said = copied?.which === which ? (copied.ok ? 'Copied.' : COPY_FAILED) : '';
  return (
    <div className="pu-copy">
      <label htmlFor={id}>{label}</label>
      <textarea id={id} readOnly spellCheck={false} rows={Math.min(Math.max(text.split('\n').length, 3), 10)} value={text} />
      <button
        type="button"
        className="btn sm"
        onClick={(e) => {
          const field = e.currentTarget.parentElement?.querySelector('textarea');
          void card.copy(which, text, () => {
            field?.focus();
            field?.select();
          });
        }}
      >
        {button}
      </button>
      <p role="status">{said}</p>
    </div>
  );
}

function Steps({ setup, view, card }: { setup: Setup; view: View; card: Card }) {
  return (
    <>
      <fieldset className="pu-question">
        <legend>Do you already have a status line in Claude Code?</legend>
        {(['no', 'yes'] as const).map((a) => (
          <label key={a}>
            <input type="radio" name="pu-status-line" value={a} checked={view.answer === a} onChange={() => card.choose(a)} />
            {a === 'no' ? 'No' : 'Yes'}
          </label>
        ))}
      </fieldset>
      {view.answer === 'no' && (
        <>
          <p>{MERGE_WORDS}</p>
          <Copy
            which="block"
            label={`Add this to ${setup.settingsFile}`}
            text={setup.block}
            button="Copy the block"
            card={card}
            copied={view.copied}
          />
        </>
      )}
      {view.answer === 'yes' && (
        <>
          <p>
            Your script stays as it is. Add this one line to it, where <code>input</code> holds the JSON your script read.
          </p>
          <Copy
            which="line"
            label="The line for your own script"
            text={setup.ownScriptLine}
            button="Copy the line"
            card={card}
            copied={view.copied}
          />
        </>
      )}
      {setup.notes.map((n, i) => (
        <p key={i}>{n}</p>
      ))}
      {setup.terms.length > 0 && (
        <>
          <p>Terms for your plan:</p>
          <ul className="pu-terms">
            {setup.terms.map((t, i) => (
              <li key={i}>
                {t.href ? (
                  <a href={t.href} target="_blank" rel="noreferrer noopener">
                    {t.text}
                  </a>
                ) : (
                  t.text
                )}
              </li>
            ))}
          </ul>
        </>
      )}
    </>
  );
}

export function PlanUsageView({ view, card }: { view: View; card: Card }) {
  const { data, problem, status, changing, reading } = view;
  const cannot = !!data && (!data.available || data.setup === null);
  return (
    <section className="card pu-card" aria-labelledby="pu-title">
      <div className="card-header pu-header">
        <h3 className="card-title" id="pu-title">
          Plan usage reported by Claude Code
        </h3>
        <button type="button" className="btn sm" aria-disabled={reading || changing ? true : undefined} onClick={() => void card.refresh()}>
          Refresh<span className="pu-hidden"> plan usage</span>
        </button>
      </div>
      <p className="pu-status" role="status">
        {status}
      </p>

      {data && (
        <>
          {problem && <p className="pu-problem">What is shown below is from before.</p>}
          <label className="pu-switch">
            <input
              type="checkbox"
              role="switch"
              checked={data.enabled}
              aria-disabled={changing || (cannot && !data.enabled) ? true : undefined}
              aria-describedby={data.enabled ? undefined : 'pu-means'}
              onChange={(e) => void card.setOn(e.target.checked)}
            />
            <span>Show plan usage reported by Claude Code</span>
          </label>
          {!data.enabled && (
            <p id="pu-means" className="pu-quiet">
              {OFF_WORDS}
            </p>
          )}
          {cannot && !data.enabled && <p>{CANNOT_WORDS}</p>}
          {data.enabled && data.setup === null && <p>{NO_LINE_WORDS}</p>}
          {!data.enabled && view.wantedOff && <p>{REMOVE_WORDS}</p>}
        </>
      )}

      {data?.enabled && (
        <>
          <p>{data.note}</p>
          {view.readAt !== null && (
            <p className="pu-quiet">Read at {clockWords(new Date(view.readAt), new Date(card.now()))}. Press Refresh for newer figures.</p>
          )}
          <ul className={problem ? 'pu-windows pu-old' : 'pu-windows'}>
            {data.windows.map((w) => (
              <li key={w.key} className={w.stale ? 'pu-old' : undefined}>
                {w.text}
                {w.stale && <span className="pu-age">Old reading{w.age === null ? '' : `, ${ageWords(w.age)}`}.</span>}
              </li>
            ))}
          </ul>
        </>
      )}

      <p className="pu-quiet">Source: Reported by Claude Code.</p>

      {data?.enabled && data.complimentary && (
        <div className="pu-complimentary">
          <p>
            <strong>{data.complimentary.programLabel}</strong>
            {data.complimentary.personalNonTransferable && ' · Personal, non-transferable'}
          </p>
          <p>{complimentaryExpiryWords(data.complimentary, card.now())}</p>
          <p className="pu-quiet">{COMPLIMENTARY_NOTE}</p>
        </div>
      )}

      {data?.enabled && data.setup !== null && (
        <details className="pu-setup" open={view.setupOpen === true} onToggle={(e) => card.unfold(e.currentTarget.open)}>
          <summary>Setup</summary>
          {data.setup === UNREADABLE ? <p>{UNREADABLE}: TOOL's setup text could not be understood.</p> : <Steps setup={data.setup} view={view} card={card} />}
        </details>
      )}

      <p className="pu-quiet">TOOL isn't made or endorsed by Anthropic.</p>
    </section>
  );
}
