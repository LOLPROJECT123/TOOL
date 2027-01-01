// "Cited search" on the real phone screen, with a stand-in gateway.

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { answer, button, elements, find, gateway, held, mount, words } from '../shell/testing/screenStand.mjs';

const { default: Search } = await import('./SearchScreen.tsx');
const { paired, signedOut } = await import('../shell/reach.ts');
const { readEntries } = await import('../shell/entries.ts');
const { NOT_SEARCHED } = await import('../../components/citedSearch.ts');

const ASK = 'POST /api/search/cited';
const hit = (more) => ({ citation_id: '[1]', source: 'notes/plan.md', line_number: 12, snippet: 'ship on <b>Friday</b>', score: 1, ...more });
const found = (query, hits = [hit()], more) => ({ query, channel_used: 'local_workspace', hits, elapsed_ms: 7, metric_source: 'measured', ...more });
const lost = () => Promise.reject(new TypeError('lost'));

function open(reply = () => found('friday')) {
  gateway({ [ASK]: reply });
  const inner = globalThis.fetch;
  const sent = [];
  globalThis.fetch = (url, init) => {
    sent.push({ route: `${init?.method ?? 'GET'} ${url}`, body: init?.body && JSON.parse(init.body) });
    return inner(url, init);
  };
  const view = mount(Search);
  const box = () => find(view.tree, (e) => e.props['aria-label'] === 'Words to search for');
  const type = async (text) => {
    box().props.onChange({ target: { value: text } });
    await view.settle();
  };
  const submit = async () => {
    find(view.tree, (e) => e.type === 'form').props.onSubmit({ preventDefault() {} });
    await view.settle();
  };
  const search = async (text) => {
    await type(text);
    await submit();
  };
  const text = () => words(view.tree);
  return { view, sent, box, type, submit, search, text };
}

const noMatch = /No matches/;

test('the screen is found as a tile of the phone layout', () => {
  // The stand-in React has no `lazy`, so the module is read, not loaded.
  const source = readFileSync(new URL('entry.tsx', import.meta.url), 'utf8');
  const said = (name) => source.match(new RegExp(`export const ${name} = '([^']*)'`))[1];
  assert.match(source, /export const Component = lazy\(\(\) => import\('\.\/SearchScreen'\)\);/);
  const module = { id: said('id'), title: said('title'), icon: said('icon'), place: said('place'), Component: {} };
  const { entries, problems } = readEntries([{ path: '../search/entry.tsx', module }]);
  assert.deepEqual(problems, []);
  assert.deepEqual([entries[0].id, entries[0].title, entries[0].place], ['cited-search', 'Cited search', 'tile']);
});

test('it says where it searches, offers no other channel, and sends nothing before the press', async () => {
  const page = open();
  await page.type('friday');
  assert.match(page.text(), /Searches the files in the workspace on the computer that runs TOOL\. Nothing goes to the web\./);
  assert.deepEqual(elements(page.view.tree).filter((e) => e.type === 'select' || e.type === 'option'), []);
  assert.deepEqual(page.sent, []);
  page.view.unmount();
});

test('nothing is sent for blank words', async () => {
  const page = open();
  await page.search('   ');
  assert.equal(button(page.view.tree, 'Search').props.disabled, true);
  assert.deepEqual(page.sent, []);
});

test('only the workspace channel is asked, and each result has its source and line', async () => {
  const page = open(() => found('friday', [hit(), hit({ citation_id: '[2]', source: 'a.txt', line_number: 0 })]));
  await page.search(' friday ');
  assert.deepEqual(page.sent, [{ route: ASK, body: { query: 'friday', channel: 'local_workspace' } }]);
  assert.match(page.text(), /2 matches for “friday”/);
  assert.match(page.text(), /\[1\] notes\/plan\.md:12/);
  assert.match(page.text(), /\[2\] a\.txt(?!:)/);
  assert.match(page.text(), /7 ms, measured/);
  assert.doesNotMatch(page.text(), noMatch);
});

const many = (n) => Array.from({ length: n }, (_, i) => hit({ citation_id: `[${i + 1}]`, source: `f${i}.md` }));

test('ten matches are the best ten, since the gateway stops there', async () => {
  const ten = open(() => found('friday', many(10)));
  await ten.search('friday');
  assert.match(ten.text(), /The best 10 matches for .friday.; there may be more\./);
  const nine = open(() => found('friday', many(9)));
  await nine.search('friday');
  assert.match(nine.text(), /9 matches for /);
  assert.doesNotMatch(nine.text(), /best|may be more/);
});

test('a snippet is shown only as text', async () => {
  const page = open();
  await page.search('friday');
  // The markup stays characters in one string: no element comes of it.
  assert.ok(elements(page.view.tree).some((e) => e.props.children === 'ship on <b>Friday</b>'));
  for (const file of ['SearchScreen.tsx', 'entry.tsx']) {
    assert.doesNotMatch(readFileSync(new URL(file, import.meta.url), 'utf8'), /dangerouslySetInnerHTML|innerHTML|Markdown/);
  }
});

test('no matches is said with what is not searched', async () => {
  const page = open(() => found('zebra', []));
  await page.search('zebra');
  assert.ok(page.text().includes(`No matches for “zebra” in the files searched. ${NOT_SEARCHED}`));
});

test('a search that did not cover everything says so, and why, before "no matches"', async () => {
  const page = open(() =>
    found('zebra', [], { files_searched: 500, skipped_files: 2, file_cap_reached: true, unlisted_folders: 1 }),
  );
  await page.search('zebra');
  const text = page.text();
  const said = text.indexOf('No matches');
  for (const first of [
    'File cap reached (500 files max)',
    '1 folder could not be listed in full, so some files may not have been searched',
    '500 files searched · at least 2 skipped',
  ]) {
    assert.ok(text.includes(first) && text.indexOf(first) < said, `${first} comes first in: ${text}`);
  }
  page.view.unmount();
});

test('a search that covered everything only gives the counts', async () => {
  const page = open(() => found('friday', [hit()], { files_searched: 1, skipped_files: 0, file_cap_reached: false, unlisted_folders: 0 }));
  await page.search('friday');
  assert.match(page.text(), /1 file searched · 0 skipped/);
  assert.doesNotMatch(page.text(), /File cap|could not be listed|at least/);
  page.view.unmount();
});

test('a failed read is never "no matches", and the words stay', async () => {
  for (const [reply, said] of [
    [lost, /Can't reach Harness/],
    [() => answer(500, {}), /The search failed \(500\)/],
    [() => answer(403, { error: 'The workspace folder is a link.' }), /The workspace folder is a link\./],
    [() => ({ hits: [] }), /The answer from TOOL could not be read/],
    [() => found('friday', [], { channel_used: 'rust_xng_sidecar' }), /The answer from TOOL could not be read/],
    [() => Promise.reject(new DOMException('slow', 'TimeoutError')), /TOOL did not answer within 30 seconds/],
  ]) {
    const page = open(reply);
    await page.search('friday');
    assert.match(page.text(), said);
    assert.doesNotMatch(page.text(), noMatch);
    assert.doesNotMatch(page.text(), /\d+ match|Searching/);
    assert.equal(page.box().props.value, 'friday');
    // It can be asked again.
    await page.submit();
    assert.equal(page.sent.length, 2);
    page.view.unmount();
  }
});

test('the same words pressed twice are sent once', async () => {
  const slow = held();
  const page = open(() => slow.promise);
  await page.type('friday');
  const form = find(page.view.tree, (e) => e.type === 'form');
  form.props.onSubmit({ preventDefault() {} });
  form.props.onSubmit({ preventDefault() {} });
  await page.view.settle();
  assert.match(page.text(), /Searching/);
  assert.doesNotMatch(page.text(), noMatch);
  await page.submit();
  assert.equal(page.sent.length, 1);
});

test('a late answer never replaces a newer one', async () => {
  const slow = held();
  const page = open((n) => (n === 0 ? slow.promise : found('second', [hit({ source: 'new.md' })])));
  await page.search('first');
  await page.search('second');
  slow.give(found('first', [hit({ source: 'old.md' })]));
  await page.view.settle();
  assert.match(page.text(), /new\.md/);
  assert.doesNotMatch(page.text(), /old\.md|“first”/);
});

test('a new search puts the old results away', async () => {
  const page = open((n) => (n === 0 ? found('friday') : lost()));
  await page.search('friday');
  await page.search('monday');
  assert.doesNotMatch(page.text(), /plan\.md|1 match/);
});

test('sign-out clears what was typed and found, also what is still on its way', async () => {
  const slow = held();
  const page = open((n) => (n === 0 ? found('friday') : slow.promise));
  await page.search('friday');
  signedOut();
  await page.view.settle();
  assert.equal(page.box().props.value, '');
  assert.doesNotMatch(page.text(), /plan\.md|friday/);
  assert.match(page.text(), /Not signed in\./);
  await page.search('monday');
  signedOut();
  slow.give(found('monday', [hit({ source: 'late.md' })]));
  await page.view.settle();
  assert.doesNotMatch(page.text(), /late\.md|monday|Searching/);
  page.view.unmount();
});

test('a new pairing clears too, and is not called a sign-out', async () => {
  const page = open();
  await page.search('friday');
  paired();
  await page.view.settle();
  assert.equal(page.box().props.value, '');
  assert.doesNotMatch(page.text(), /plan\.md|friday|Not signed in/);
  assert.match(page.text(), /This page was paired again, so the search was cleared\./);
  page.view.unmount();
  // Nothing is left listening once the screen is gone.
  const left = open();
  await left.search('friday');
  left.view.unmount();
  paired();
  await left.view.settle();
  assert.doesNotMatch(left.text(), /paired again/);
});

test('after sign-out nothing more is heard once the screen is left', async () => {
  const slow = held();
  const page = open(() => slow.promise);
  await page.search('friday');
  page.view.unmount();
  slow.give(found('friday'));
  await page.view.settle();
  assert.doesNotMatch(page.text(), /plan\.md/);
});

test('a phone token gets a plain sentence', async () => {
  for (const error of ['Phone tokens can only see and decide approvals.', 'This phone does not have permission for this. Issue it a new token with that permission.']) {
    const page = open(() => answer(403, { error }));
    await page.search('friday');
    assert.match(page.text(), /This device may not search files\. In a browser paired as the owner, use .Cited search. under More in the phone layout, or .Cited Search Channels. under .Teams & Channels. in the full layout\./);
    assert.doesNotMatch(page.text(), /token|approvals/);
    assert.doesNotMatch(page.text(), noMatch);
    page.view.unmount();
  }
});

test('a signed-out answer says so', async () => {
  const page = open(() => answer(401, { error: 'x' }));
  await page.search('friday');
  assert.match(page.text(), /Not signed in\./);
  assert.doesNotMatch(page.text(), noMatch);
});
