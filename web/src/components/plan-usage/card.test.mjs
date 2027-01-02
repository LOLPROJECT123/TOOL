// The real card and the real view against a stand-in gateway.

import assert from 'node:assert/strict';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { afterEach, beforeEach, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { transformSync } from 'rolldown/utils';

// Node's test runner reads no extensionless imports and no JSX.
registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('.') && !/\.[a-z]+$/i.test(specifier) && context.parentURL?.startsWith('file:')) {
      for (const ext of ['ts', 'tsx']) {
        const candidate = new URL(`${specifier}.${ext}`, context.parentURL);
        if (existsSync(fileURLToPath(candidate))) return nextResolve(candidate.href, context);
      }
    }
    return nextResolve(specifier, context);
  },
  load(url, context, nextLoad) {
    if (!url.endsWith('.tsx')) return nextLoad(url, context);
    const file = fileURLToPath(url);
    const { code } = transformSync(file, readFileSync(file, 'utf8'), { jsx: { runtime: 'automatic' } });
    return { format: 'module', source: code, shortCircuit: true };
  },
});

const { createCard, OWNER_ONLY, UNCONFIRMED, NOT_UNDERSTOOD } = await import('./card.ts');
const { PlanUsageView, OFF_WORDS, REMOVE_WORDS, CANNOT_WORDS, COPY_FAILED, MERGE_WORDS, NO_LINE_WORDS, COMPLIMENTARY_NOTE } = await import(
  './PlanUsageView.tsx'
);
const { ageWords, complimentaryExpiryWords, httpsLink, parseComplimentary } = await import('./logic.ts');
const { signedOut } = await import('../../mobile/shell/reach.ts');

const ROUTE = '/api/plan-usage';
const NAMES = { five_hour: '5-hour window', seven_day: '7-day window', spend_limit: 'spend limit' };
const AT = '2026-12-24T13:00:00Z';

const unknownWindow = (window) => ({
  window,
  name: NAMES[window],
  used: { kind: 'unknown', unit: 'percent' },
  resets_at: { kind: 'unknown', unit: 'unix_seconds' },
  stale: false,
  text: `Claude Code plan: ${NAMES[window]} unknown.`,
});
const knownWindow = (window, percent, over = {}) => ({
  ...unknownWindow(window),
  used: { kind: 'estimated', value: percent, measured_at: AT, unit: 'percent' },
  text: `Claude Code plan: ${NAMES[window]} ${percent}% used, resets 14:05. Reported by Claude Code at 13:00.`,
  ...over,
});

const SETUP = {
  settings_file: '~/.claude/settings.json',
  block: '{\n  "statusLine": {\n    "type": "command",\n    "command": "/opt/made-up/harnessd usage-forward"\n  }\n}',
  own_script_line: `printf '%s' "$input" | /opt/made-up/harnessd usage-forward`,
  notes: ['A made-up note.'],
  terms: ['https://code.claude.com/docs/en/statusline', 'https://code.claude.com/docs/en/legal-and-compliance'],
};

const answerFor = (on, over = {}) => ({
  enabled: on,
  available: true,
  source: 'reported by a local program',
  label: 'Reported by Claude Code',
  reported_at: null,
  age_seconds: null,
  stale: false,
  note: on ? 'No report yet.' : 'Off.',
  windows: Object.keys(NAMES).map(unknownWindow),
  setup: SETUP,
  ...over,
});
const fresh = () =>
  answerFor(true, {
    reported_at: AT,
    age_seconds: 60,
    note: 'Reported by Claude Code at 13:00.',
    windows: [knownWindow('five_hour', 42), knownWindow('seven_day', 7), unknownWindow('spend_limit')],
  });

let server;
let calls;
let hold;
let answers;
const originalFetch = globalThis.fetch;
const json = (status, body) => new Response(typeof body === 'string' ? body : JSON.stringify(body), { status });

beforeEach(() => {
  server = answerFor(false);
  calls = [];
  hold = {};
  answers = {};
  globalThis.fetch = async (url, init) => {
    const what = `${init?.method ?? 'GET'} ${url}`;
    calls.push({ what, body: init?.body });
    assert.equal(url, ROUTE);
    // The answer is made when the request arrives, and may be delivered later.
    let give = answers[what];
    if (!give) {
      if (init?.method === 'PUT') server = { ...server, enabled: JSON.parse(init.body).enabled };
      const body = structuredClone(server);
      give = () => json(200, body);
    }
    if (hold[what]) await hold[what].promise;
    return give();
  };
});
afterEach(() => {
  globalThis.fetch = originalFetch;
});

const GET = `GET ${ROUTE}`;
const PUT = `PUT ${ROUTE}`;
const asked = (what) => calls.filter((c) => c.what === what).length;
const held = () => {
  let release;
  const promise = new Promise((r) => (release = r));
  return { promise, release };
};
const settle = () => new Promise((r) => setImmediate(r));

const written = [];
const opened = async (write = async (t) => void written.push(t)) => {
  const card = createCard(write);
  await card.open();
  return card;
};
const draw = (card) => renderToStaticMarkup(createElement(PlanUsageView, { view: card.get(), card }));
/** The text a reader sees, tags taken out. */
const words = (card) =>
  draw(card)
    .replace(/<[^>]*>/g, ' ')
    .replace(/&#x27;/g, "'")
    .replace(/&quot;/g, '"')
    .replace(/&amp;/g, '&')
    .replace(/\s+/g, ' ');

/** Every element of the view, with the view's own parts opened. */
const elements = (card) => {
  const found = [];
  const walk = (node) => {
    if (Array.isArray(node)) return node.forEach(walk);
    if (!node || typeof node !== 'object') return;
    if (typeof node.type === 'function') return walk(node.type(node.props));
    found.push(node);
    walk(node.props.children);
  };
  walk(PlanUsageView({ view: card.get(), card }));
  return found;
};
const textOf = (node) => (Array.isArray(node) ? node.map(textOf).join('') : typeof node === 'string' ? node : node ? textOf(node.props?.children) : '');
const theSwitch = (card) => elements(card).find((e) => e.props.role === 'switch');
const button = (card, name) => elements(card).find((e) => e.type === 'button' && textOf(e).startsWith(name));
const flip = async (card, on) => {
  theSwitch(card).props.onChange({ target: { checked: on } });
  await settle();
  await settle();
};
/** Presses a Copy button; says whether the field was then selected. */
const press = async (card, name) => {
  const done = [];
  const field = { focus: () => done.push('focus'), select: () => done.push('select') };
  button(card, name).props.onClick({ currentTarget: { parentElement: { querySelector: () => field } } });
  await settle();
  return done;
};

test('off: it says what it does, shows the switch and nothing of a report', async () => {
  const card = await opened();
  assert.equal(asked(GET), 1);
  const text = words(card);
  assert.ok(text.includes(OFF_WORDS));
  assert.ok(text.includes('Source: Reported by Claude Code.'));
  assert.ok(text.includes("TOOL isn't made or endorsed by Anthropic."));
  assert.equal(theSwitch(card).props.checked, false);
  assert.ok(!draw(card).includes('<details'));
  assert.ok(!text.includes('window unknown'));
  assert.ok(!text.includes(REMOVE_WORDS));
});

test('opening twice reads once, and a new opening reads again', async () => {
  const card = await opened();
  await card.open();
  assert.equal(asked(GET), 1);
  card.close();
  assert.equal(card.get().data, null);
  await card.open();
  assert.equal(asked(GET), 2);
});

test('on with no report: the note, unknown windows and the setup unfolded', async () => {
  server = answerFor(true);
  const card = await opened();
  const text = words(card);
  assert.ok(text.includes('No report yet.'));
  assert.ok(text.includes('5-hour window unknown.'));
  assert.ok(!text.includes('0%'));
  assert.match(draw(card), /<details class="pu-setup" open="">/);
  assert.equal(card.get().answer, null);
  assert.ok(!draw(card).includes('<textarea'));
});

test('fresh figures are the gateway sentences, and the setup is folded', async () => {
  server = fresh();
  const card = await opened();
  const text = words(card);
  for (const w of server.windows) assert.ok(text.includes(w.text), w.text);
  assert.match(draw(card), /<details class="pu-setup">/);
  assert.ok(!draw(card).includes('pu-old'));
  assert.ok(!text.includes('Old reading'));
});

test('a stale window is greyed and says its age by the gateway clock', async () => {
  server = fresh();
  server.age_seconds = 1200;
  server.windows[0] = knownWindow('five_hour', 42, { stale: true });
  const card = await opened();
  assert.match(draw(card), /<li class="pu-old">[^<]*42% used[^<]*<span class="pu-age">Old reading, 20 minutes old\./);
  assert.equal(draw(card).match(/class="pu-old"/g).length, 1);
});

test('ages are said in minutes, hours and days', () => {
  assert.equal(ageWords(30), 'less than a minute old');
  assert.equal(ageWords(60), '1 minute old');
  assert.equal(ageWords(7199), '119 minutes old');
  assert.equal(ageWords(7200), '2 hours old');
  assert.equal(ageWords(172800), '2 days old');
});

test('a window left out is unknown, never zero', async () => {
  server = fresh();
  server.windows = [knownWindow('seven_day', 7)];
  const card = await opened();
  const text = words(card);
  assert.ok(text.includes('5-hour window: unknown'));
  assert.ok(text.includes('spend limit: unknown'));
  assert.ok(!/\b0%/.test(text));
});

test('wrong types in one place are Unreadable there, and the rest stays', async () => {
  server = fresh();
  server.note = 7;
  server.windows = [{ ...knownWindow('five_hour', 42), text: { a: 1 } }, { ...knownWindow('seven_day', 7), stale: 'yes' }, null];
  server.setup = { ...SETUP, block: 5 };
  const card = await opened();
  const text = words(card);
  assert.ok(text.includes('5-hour window: Unreadable'));
  assert.ok(text.includes('7-day window: Unreadable'));
  assert.ok(text.includes("TOOL's setup text could not be understood."));
  assert.equal(card.get().data.note, 'Unreadable');
});

test('an answer that cannot be understood is said, not a crash', async () => {
  for (const body of [{ enabled: 'yes' }, [], '"text"', 'null', '{"half":', answerFor(true, { windows: {} })]) {
    answers[GET] = () => json(200, body);
    const card = await opened();
    assert.equal(card.get().data, null);
    assert.ok(words(card).includes(NOT_UNDERSTOOD), JSON.stringify(body));
  }
});

test('gateway text is shown as text, cut and without hiding marks', async () => {
  server = fresh();
  server.note = `<img src=x onerror=alert(1)>\u202e${'n'.repeat(900)}`;
  const card = await opened();
  for (const mark of ['\u061c', '\u00ad', '\u180e']) {
    server = answerFor(true, { note: `a${mark}b` });
    const other = await opened();
    assert.equal(other.get().data.note, 'ab', mark.codePointAt(0).toString(16));
  }
  assert.ok(draw(card).includes('&lt;img src=x'));
  assert.ok(!draw(card).includes('<img'));
  assert.ok(!draw(card).includes('\u202e'));
  assert.equal(card.get().data.note.length, 401);
});

test('a line to paste is given whole or not at all', async () => {
  for (const bad of [{ own_script_line: 'a\nrm x' }, { block: 'x'.repeat(5000) }, { own_script_line: 'echo \u202e txt' }, { settings_file: '' }]) {
    server = answerFor(true, { setup: { ...SETUP, ...bad } });
    const card = await opened();
    assert.equal(card.get().data.setup, 'Unreadable', Object.keys(bad)[0]);
    card.choose('yes');
    assert.ok(!draw(card).includes('<textarea'));
  }
});

test('403: only the owner sees it, and nothing is kept', async () => {
  server = fresh();
  const card = await opened();
  answers[GET] = () => json(403, { error: 'no' });
  await card.refresh();
  assert.equal(card.get().data, null);
  assert.ok(words(card).includes(OWNER_ONLY));
  assert.ok(!words(card).includes('42%'));
  assert.equal(theSwitch(card), undefined);
});

test('a failed read keeps the last figures and marks them as from before', async () => {
  server = fresh();
  const card = await opened();
  answers[GET] = () => json(500, { error: 'Could not read the plan report.' });
  await card.refresh();
  const text = words(card);
  assert.ok(text.includes('42% used'));
  assert.ok(text.includes('What is shown below is from before.'));
  assert.ok(text.includes('Could not read the plan report.'));
  assert.match(draw(card), /<ul class="pu-windows pu-old">/);
  delete answers[GET];
  await card.refresh();
  assert.ok(!words(card).includes('from before'));
  assert.equal(card.get().status, 'The plan report was read.');
});

test('Refresh reads once however often it is pressed while reading', async () => {
  const card = await opened();
  const gate = (hold[GET] = held());
  const first = card.refresh();
  assert.equal(button(card, 'Refresh').props['aria-disabled'], true);
  // Not awaited: a second read would wait for the gate.
  void card.refresh();
  button(card, 'Refresh').props.onClick();
  await settle();
  assert.equal(asked(GET), 2);
  gate.release();
  await first;
});

test('the late answer of an older read is dropped', async () => {
  const card = await opened();
  const gate = (hold[GET] = held());
  // This read was answered while the switch was off.
  const slow = card.refresh();
  await flip(card, true);
  assert.equal(card.get().data.enabled, true);
  gate.release();
  await slow;
  assert.equal(card.get().data.enabled, true);
  assert.equal(card.get().status, 'Plan usage reported by Claude Code is on.');
  assert.equal(card.get().reading, false);
});

test('an answer for a card that was left changes nothing', async () => {
  const card = createCard();
  const gate = (hold[GET] = held());
  const opening = card.open();
  card.close();
  gate.release();
  await opening;
  assert.equal(card.get().data, null);
  assert.equal(card.get().status, '');
});

test('turning on sends the switch, and turning off says the line can be removed', async () => {
  const card = await opened();
  await flip(card, true);
  assert.deepEqual(JSON.parse(calls.find((c) => c.what === PUT).body), { enabled: true });
  assert.equal(card.get().status, 'Plan usage reported by Claude Code is on.');
  assert.ok(!words(card).includes(REMOVE_WORDS));
  await flip(card, false);
  assert.ok(words(card).includes(REMOVE_WORDS));
  assert.equal(card.get().status, 'Plan usage reported by Claude Code is off.');
  await flip(card, true);
  await flip(card, false);
  assert.equal(asked(PUT), 4);
});

test('a double press sends once, also after the card was left and opened', async () => {
  const card = await opened();
  const gate = (hold[PUT] = held());
  // The gateway has not switched until it answers.
  answers[PUT] = () => {
    server = answerFor(true);
    return json(200, server);
  };
  theSwitch(card).props.onChange({ target: { checked: true } });
  theSwitch(card).props.onChange({ target: { checked: true } });
  await settle();
  assert.equal(asked(PUT), 1);
  assert.equal(theSwitch(card).props['aria-disabled'], true);
  card.close();
  await card.open();
  assert.equal(card.get().data.enabled, false);
  void card.setOn(true);
  await settle();
  assert.equal(asked(PUT), 1);
  const before = asked(GET);
  gate.release();
  await settle();
  await settle();
  assert.equal(card.get().changing, false);
  assert.equal(asked(GET), before + 1);
  assert.equal(card.get().data.enabled, true);
});

test('a lost answer is not confirmed, and the card reads again', async () => {
  const lost = [
    () => {
      throw new TypeError('gone');
    },
    () => json(500, { error: 'x' }),
    () => json(200, '{"half":'),
    () => json(200, { enabled: 1 }),
  ];
  for (const answer of lost) {
    server = answerFor(false);
    const card = await opened();
    const before = asked(GET);
    answers[PUT] = () => {
      server = answerFor(true);
      return answer();
    };
    await flip(card, true);
    assert.equal(card.get().status, UNCONFIRMED);
    assert.equal(asked(GET), before + 1);
    assert.equal(card.get().data.enabled, true);
    assert.equal(card.get().changing, false);
    delete answers[PUT];
  }
});

test('leaving the card during the read after a lost answer leaves nothing busy', async () => {
  const card = await opened();
  answers[PUT] = () => json(500, {});
  const gate = (hold[GET] = held());
  await flip(card, true);
  assert.equal(card.get().changing, true);
  card.close();
  gate.release();
  delete hold[GET];
  await settle();
  await card.open();
  assert.equal(card.get().changing, false);
  delete answers[PUT];
  await flip(card, true);
  assert.equal(asked(PUT), 2);
  assert.equal(card.get().data.enabled, true);
});

test('a read after a change that ended for a left card says why it failed', async () => {
  const card = await opened();
  const gate = (hold[PUT] = held());
  const done = card.setOn(true);
  card.close();
  await card.open();
  answers[GET] = () => json(500, { error: 'Made-up reason.' });
  gate.release();
  await done;
  assert.equal(card.get().status, 'Made-up reason.');
  assert.equal(card.get().changing, false);
});

test('the figures say when they were read, with the day once that is not today', async () => {
  server = fresh();
  let time = new Date(2026, 11, 24, 13, 22).getTime();
  const card = createCard(undefined, () => time);
  await card.open();
  assert.ok(words(card).includes('Read at 13:22. Press Refresh for newer figures.'));
  assert.ok(words(card).indexOf('Read at') < words(card).indexOf('42% used'));
  time = new Date(2026, 11, 25, 9, 0).getTime();
  answers[GET] = () => json(500, {});
  await card.refresh();
  // The failed read does not move the time of the figures.
  assert.ok(words(card).includes('Read at 24 Dec, 13:22.'));
  delete answers[GET];
  await card.refresh();
  assert.ok(words(card).includes('Read at 09:00.'));
});

test('a lost answer and then no read says both, and shows the switch unchanged', async () => {
  const card = await opened();
  answers[PUT] = () => json(500, {});
  answers[GET] = () => json(500, { error: 'Made-up reason.' });
  await flip(card, true);
  assert.equal(card.get().status, `${UNCONFIRMED} Made-up reason.`);
  assert.equal(theSwitch(card).props.checked, false);
});

test('a refused change says why and leaves the switch', async () => {
  const card = await opened();
  answers[PUT] = () => json(409, { error: 'Made-up refusal.' });
  await flip(card, true);
  assert.equal(card.get().status, 'Could not turn it on. Made-up refusal.');
  assert.equal(theSwitch(card).props.checked, false);
  answers[PUT] = () => json(403, {});
  await flip(card, true);
  assert.ok(words(card).includes(OWNER_ONLY));
});

test('no status line: the block and the file it goes into, with a Copy button', async () => {
  server = answerFor(true);
  const card = await opened();
  assert.ok(words(card).includes('Do you already have a status line in Claude Code?'));
  elements(card).find((e) => e.props.value === 'no').props.onChange();
  const text = words(card);
  assert.ok(text.includes(`Add this to ${SETUP.settings_file}`));
  assert.ok(text.includes(MERGE_WORDS));
  assert.equal(elements(card).find((e) => e.type === 'textarea').props.value, SETUP.block);
  assert.ok(!text.includes('Your script stays'));
  written.length = 0;
  assert.deepEqual(await press(card, 'Copy the block'), []);
  assert.deepEqual(written, [SETUP.block]);
  assert.ok(words(card).includes('Copied.'));
});

test('a status line already: the one line, and the script stays as it is', async () => {
  server = answerFor(true);
  const card = await opened();
  elements(card).find((e) => e.props.value === 'yes').props.onChange();
  const text = words(card);
  assert.ok(text.includes('Your script stays as it is.'));
  assert.equal(elements(card).find((e) => e.type === 'textarea').props.value, SETUP.own_script_line);
  assert.ok(!text.includes(SETUP.settings_file));
  written.length = 0;
  await press(card, 'Copy the line');
  assert.deepEqual(written, [SETUP.own_script_line]);
  assert.ok(text.includes('A made-up note.'));
});

test('a copy that fails is said, and the text is selected', async () => {
  server = answerFor(true);
  // The second is the page's own clipboard, which this runtime does not have.
  for (const make of [() => createCard(async () => Promise.reject(new Error('denied'))), () => createCard()]) {
    const card = make();
    await card.open();
    card.choose('no');
    assert.deepEqual(await press(card, 'Copy the block'), ['focus', 'select']);
    assert.ok(words(card).includes(COPY_FAILED));
    assert.ok(!words(card).includes('Copied.'));
  }
});

test('no setup, or no data folder: it cannot be turned on, and no path is made up', async () => {
  for (const over of [{ setup: null }, { available: false, setup: null }, { available: false }]) {
    server = answerFor(false, over);
    const card = await opened();
    assert.ok(words(card).includes(CANNOT_WORDS));
    assert.ok(!words(card).includes('settings.json'));
    assert.equal(theSwitch(card).props['aria-disabled'], true);
    await flip(card, true);
    assert.equal(asked(PUT), 0);
  }
  // Already on, it can still be turned off.
  server = answerFor(true, { setup: null });
  const card = await opened();
  assert.equal(theSwitch(card).props['aria-disabled'], undefined);
  assert.ok(words(card).includes(NO_LINE_WORDS));
  assert.ok(!words(card).includes(CANNOT_WORDS));
  assert.ok(!draw(card).includes('<details'));
  await flip(card, false);
  assert.equal(asked(PUT), 1);
});

test('only https addresses are links, and they open apart', async () => {
  const bad = ['javascript:alert(1)', 'http://example.invalid/terms', 'data:text/html,x', '//example.invalid', 'https://'];
  server = answerFor(true, { setup: { ...SETUP, terms: [SETUP.terms[0], ...bad] } });
  const card = await opened();
  const links = elements(card).filter((e) => e.type === 'a');
  assert.deepEqual(links.map((a) => a.props.href), [SETUP.terms[0]]);
  assert.equal(links[0].props.rel, 'noreferrer noopener');
  assert.equal(links[0].props.target, '_blank');
  assert.ok(words(card).includes('javascript:alert(1)'));
  assert.equal(httpsLink('HTTPS://example.invalid/a'), 'HTTPS://example.invalid/a');
});

test('the setup stays as the owner left it through later reads', async () => {
  server = answerFor(true);
  const card = await opened();
  card.choose('yes');
  server = fresh();
  await card.refresh();
  assert.equal(card.get().setupOpen, true);
  assert.equal(card.get().answer, 'yes');
  elements(card)
    .find((e) => e.type === 'details')
    .props.onToggle({ currentTarget: { open: false } });
  await card.refresh();
  assert.equal(card.get().setupOpen, false);
});

test('signing out empties the card, and Refresh reads again', async () => {
  server = fresh();
  const card = await opened();
  signedOut();
  assert.equal(card.get().data, null);
  assert.ok(!words(card).includes('42%'));
  await card.refresh();
  assert.ok(words(card).includes('42%'));
});

test('changes are told in a status line that is always there, and no control is disabled outright', async () => {
  const card = createCard();
  assert.match(draw(card), /<p class="pu-status" role="status"><\/p>/);
  const gate = (hold[GET] = held());
  const opening = card.open();
  assert.match(draw(card), /role="status">Reading the plan report…</);
  assert.doesNotMatch(draw(card), / disabled/);
  gate.release();
  await opening;
});

test('nothing reads on a timer or on focus, and the card opens once', () => {
  const folder = new URL('./', import.meta.url);
  const sources = readdirSync(folder).filter((f) => /\.tsx?$/.test(f));
  assert.equal(sources.length, 4);
  for (const file of sources) {
    const text = readFileSync(new URL(file, folder), 'utf8');
    assert.doesNotMatch(text, /setInterval|setTimeout|requestAnimationFrame|requestIdleCallback/, file);
    assert.doesNotMatch(text, /'focus'|visibilitychange|onFocus|'online'/, file);
    assert.doesNotMatch(text, /dangerouslySetInnerHTML|localStorage|sessionStorage|console\./, file);
  }
  const host = readFileSync(new URL('PlanUsageCard.tsx', folder), 'utf8');
  assert.equal(host.match(/useEffect\(/g).length, 1);
  assert.match(host, /void card\.open\(\);\s+return card\.close;\s+\}, \[\]\);/);
});

test('complimentary tier: absent omits disclosure block', async () => {
  server = fresh();
  const card = await opened();
  assert.equal(card.get().data.complimentary, null);
  assert.ok(!draw(card).includes('pu-complimentary'));
  assert.ok(!words(card).includes(COMPLIMENTARY_NOTE));
});

test('complimentary tier: present and future renders honest disclosure', async () => {
  const nowMs = Date.parse('2026-12-24T13:00:00Z');
  const expiresAt = Math.floor(Date.parse('2026-12-29T13:00:00Z') / 1000);
  server = {
    ...fresh(),
    complimentary: {
      program_label: 'Partner Preview',
      personal_non_transferable: true,
      expires_at: expiresAt,
      expires_at_iso: '2026-12-29T13:00:00Z',
      expired: false,
    },
  };
  const card = createCard(undefined, () => nowMs);
  await card.open();
  const text = words(card);
  assert.ok(draw(card).includes('pu-complimentary'));
  assert.ok(text.includes('Partner Preview'));
  assert.ok(text.includes('Personal, non-transferable'));
  assert.ok(text.includes('Expires 2026-12-29 (5 days left)'));
  assert.ok(text.includes(COMPLIMENTARY_NOTE));
  assert.equal(complimentaryExpiryWords(card.get().data.complimentary, nowMs), 'Expires 2026-12-29 (5 days left)');
});

test('complimentary tier: expired renders expired date without non-transferable when false', async () => {
  const nowMs = Date.parse('2026-12-24T13:00:00Z');
  const expiresAt = Math.floor(Date.parse('2026-12-20T00:00:00Z') / 1000);
  server = {
    ...fresh(),
    complimentary: {
      program_label: 'Winter Credit',
      personal_non_transferable: false,
      expires_at: expiresAt,
      expires_at_iso: '2026-12-20T00:00:00Z',
      expired: true,
    },
  };
  const card = createCard(undefined, () => nowMs);
  await card.open();
  const text = words(card);
  assert.ok(text.includes('Winter Credit'));
  assert.ok(!text.includes('Personal, non-transferable'));
  assert.ok(text.includes('Expired 2026-12-20'));
  assert.ok(text.includes(COMPLIMENTARY_NOTE));
});

test('complimentary tier: malformed objects are ignored without breaking the card', async () => {
  const base = {
    program_label: 'Valid',
    personal_non_transferable: true,
    expires_at: Math.floor(Date.parse('2026-12-29T13:00:00Z') / 1000),
    expires_at_iso: '2026-12-29T13:00:00Z',
    expired: false,
  };
  const badCases = [
    null,
    [],
    'promo',
    { ...base, program_label: '' },
    { ...base, program_label: '   ' },
    { ...base, program_label: 'a'.repeat(81) },
    { ...base, program_label: 'bad\u200blabel' },
    { ...base, program_label: 'bad\tlabel' },
    { ...base, program_label: 'bad\nlabel' },
    { ...base, personal_non_transferable: 'yes' },
    { ...base, expires_at: 0 },
    { ...base, expires_at: -10 },
    { ...base, expires_at: 123.5 },
    { ...base, expires_at: 1e15 },
    { ...base, expires_at: 253_402_300_800 },
    { ...base, expires_at_iso: 'not-a-date' },
    { ...base, expired: 'no' },
  ];
  for (const bad of badCases) {
    assert.equal(parseComplimentary(bad), null, JSON.stringify(bad));
    server = { ...fresh(), complimentary: bad };
    const card = await opened();
    assert.equal(card.get().data.complimentary, null);
    assert.ok(words(card).includes('42% used'));
    assert.ok(!draw(card).includes('pu-complimentary'));
  }
  assert.equal(
    complimentaryExpiryWords({ programLabel: 'Bad', personalNonTransferable: false, expiresAt: 1e15, expiresAtIso: null, expired: false }),
    'Expiry date unknown'
  );
  assert.equal(
    complimentaryExpiryWords({ programLabel: 'Bad', personalNonTransferable: false, expiresAt: 253_402_300_800, expiresAtIso: null, expired: true }),
    'Expired (unknown date)'
  );
});

test('complimentary tier: disabled card hides complimentary block even if present', async () => {
  server = answerFor(false, {
    complimentary: {
      program_label: 'Partner Preview',
      personal_non_transferable: true,
      expires_at: Math.floor(Date.parse('2026-12-29T13:00:00Z') / 1000),
      expires_at_iso: '2026-12-29T13:00:00Z',
      expired: false,
    },
  });
  const card = await opened();
  assert.ok(!draw(card).includes('pu-complimentary'));
  assert.ok(!words(card).includes(COMPLIMENTARY_NOTE));
});
