// The owner's picture folders on the Discover tab, with a stand-in gateway.

import assert from 'node:assert/strict';
import test from 'node:test';
import { answer, button, find, gateway, mount, words } from '../shell/testing/screenStand.mjs';

const { default: Sources } = await import('./Sources.tsx');

const LIST = 'GET /api/images/sources';
const ADD = 'POST /api/images/sources';
const source = (more) => ({
  id: 's1',
  name: 'Holiday',
  folder: 'art',
  licence: 'My own photos',
  pictures: [{ name: 'a/b.png', size: 2048 }],
  more: false,
  problem: null,
  unread_folders: 0,
  ...more,
});
const list = (...sources) => ({ sources, workspace: 'W' });
const lost = () => Promise.reject(new TypeError('lost'));

async function open(routes) {
  gateway(routes);
  const inner = globalThis.fetch;
  const sent = [];
  globalThis.fetch = (url, init) => {
    sent.push({ route: `${init?.method ?? 'GET'} ${url}`, body: init?.body && JSON.parse(init.body) });
    return inner(url, init);
  };
  const view = mount(Sources);
  await view.settle();
  const type = async (label, text) => {
    find(view.tree, (e) => e.props['aria-label'] === label).props.onChange({ target: { value: text } });
    await view.settle();
  };
  const add = async () => {
    await type('Name', 'Holiday');
    await type('Folder inside the workspace', 'art');
    find(view.tree, (e) => e.type === 'form').props.onSubmit({ preventDefault() {} });
    await view.settle();
  };
  return { view, sent, type, add, text: () => words(view.tree) };
}

test('pictures are listed with size and source, and the licence note is marked as typed', async () => {
  const page = await open({ [LIST]: () => list(source()) });
  assert.match(page.text(), /Licence note, as you typed it, not checked: My own photos/);
  assert.match(page.text(), /1 picture from Holiday/);
  assert.match(page.text(), /a\/b\.png · 2\.0 KB/);
  assert.match(page.text(), /Nothing is downloaded or sent\./);
  assert.doesNotMatch(page.text(), /weren’t read|could not be read|No pictures/);
});

test('an unreadable or cut folder is never shown as empty', async () => {
  for (const [more, said] of [
    [{ pictures: [], problem: 'TOOL could not read this folder: it is not there or may not be opened.' }, /could not read this folder/],
    [{ pictures: [], unread_folders: 2 }, /2 folders could not be read in full.*No pictures in what was read\./],
    [{ pictures: [], more: true }, /More weren’t read\..*No pictures in what was read\./],
  ]) {
    const page = await open({ [LIST]: () => list(source(more)) });
    assert.match(page.text(), said);
    assert.doesNotMatch(page.text(), /No pictures found here/);
    page.view.unmount();
  }
  const empty = await open({ [LIST]: () => list(source({ pictures: [] })) });
  assert.match(empty.text(), /No pictures found here\./);
});

test('a list that cannot be read says so, not that there are no folders', async () => {
  const page = await open({ [LIST]: () => answer(500, { error: 'Your picture folders could not be read.' }) });
  assert.match(page.text(), /Your picture folders could not be read\./);
  assert.doesNotMatch(page.text(), /No folders added yet/);
});

test('adding sends what was typed, and a refusal keeps it with the reason', async () => {
  const page = await open({ [LIST]: () => list(), [ADD]: () => answer(409, { error: 'TOOL could not read this folder: it is not a folder.' }) });
  await page.add();
  assert.deepEqual(page.sent[1], { route: ADD, body: { name: 'Holiday', folder: 'art', licence: '' } });
  assert.match(page.text(), /it is not a folder\./);
  assert.equal(find(page.view.tree, (e) => e.props['aria-label'] === 'Name').props.value, 'Holiday');
});

test('a lost answer is not confirmed, and the list is read again', async () => {
  const page = await open({ [LIST]: () => list(), [ADD]: lost });
  await page.add();
  assert.match(page.text(), /Could not confirm that the folder was added\./);
  assert.deepEqual(page.sent.map((s) => s.route), [LIST, ADD, LIST]);
});

test('removing takes the one folder off the list', async () => {
  const page = await open({
    [LIST]: (n) => (n === 0 ? list(source()) : list()),
    'DELETE /api/images/sources/s1': () => ({ removed: true }),
  });
  assert.match(page.text(), /Removing a folder from the list deletes no file\./);
  button(page.view.tree, 'Remove from list').props.onClick();
  await page.view.settle();
  assert.match(page.text(), /No folders added yet\./);
  assert.equal(page.sent[1].route, 'DELETE /api/images/sources/s1');
});
