// Answering a question card from the phone layout, with stand-ins for React and
// the gateway. Child components are not run, so the card's own controls are
// mounted on their own.

import { beforeEach, test } from 'node:test';
import assert from 'node:assert/strict';
import { answer, button, elements, find, gateway, held, mount, words } from '../shell/testing/screenStand.mjs';

const { default: Projects } = await import('./ProjectsScreen.tsx');
const { default: QuestionAnswer } = await import('./QuestionAnswer.tsx');
const { paired, signedOut } = await import('../shell/reach.ts');
const { waiting } = await import('../shell/waiting.ts');
const { ANSWER_MS, MAY_NOT_ANSWER, answerBoard, answerState, sendAnswer, typeAnswer } = await import('./projects.ts');

const question = (id, extra = {}) => ({
  id, session_id: 's1', kind: 'question', title: `Question ${id}`, summary: 'Which one?', status: 'open',
  payload_hash: `hash-${id}`, created_at: '2026-12-24T00:00:00Z', ...extra,
});
const chat = {
  id: 's1', title: 'Plans', workspace_id: 'default', privacy_class: 'local_only', model_id: 'm',
  status: 'idle', created_at: '2026-12-24T00:00:00Z', updated_at: '2026-12-24T00:00:00Z',
};
const POST = (id) => `POST /api/inbox/cards/${id}/answer`;
const saved = (id) => ({ ok: true, card: { id, status: 'resolved' } });

beforeEach(() => signedOut());

const input = (tree) => find(tree, (e) => e.type === 'input');
const form = (tree) => find(tree, (e) => e.type === 'form');
const send = (tree) => form(tree).props.onSubmit({ preventDefault() {} });

async function write(view, text) {
  input(view.tree).props.onChange({ target: { value: text } });
  await view.settle();
}

/** Every request the gateway got, as `[route, body]`. */
function recorded(routes) {
  const sent = [];
  gateway(routes);
  const through = globalThis.fetch;
  globalThis.fetch = (url, init) => {
    sent.push([`${init?.method ?? 'GET'} ${url}`, init?.body && JSON.parse(init.body)]);
    return through(url, init);
  };
  return sent;
}

const failures = () => Object.values(answerBoard.get().failed).join(' ');

test('an answer goes to the card shown, with its hash and the words trimmed', async () => {
  const sent = recorded({ [POST('a')]: () => saved('a') });
  const view = mount(QuestionAnswer, { card: question('a') });
  await write(view, '  The blue one  ');
  send(view.tree);
  await view.settle();
  assert.deepEqual(sent, [[POST('a'), { payload_hash: 'hash-a', answer: 'The blue one' }]]);
  assert.equal(input(view.tree).props.value, '');
  assert.match(answerState.get().saved, /^Answer saved/);
  assert.doesNotMatch(answerState.get().saved, /received|delivered|chat/i);
  assert.equal(failures(), '');
  view.unmount();
});

test('an answered question and a new chat have the number on the More tab read again', async (t) => {
  const again = t.mock.method(waiting, 'askAgain', () => {});
  gateway({
    'GET /api/sessions': () => [chat],
    'GET /api/inbox': () => ({ needs_you: [question('a')] }),
    [POST('a')]: () => saved('a'),
    'POST /api/sessions': () => chat,
  });
  const view = mount(Projects);
  await view.settle();
  assert.equal(again.mock.callCount(), 0, 'not for opening the screen');
  typeAnswer('a', 'Yes');
  await sendAnswer(question('a'));
  await view.settle();
  assert.equal(again.mock.callCount(), 1);
  button(view.tree, 'New chat').props.onClick();
  await view.settle();
  input(view.tree).props.onChange({ target: { value: 'Launch' } });
  await view.settle();
  send(view.tree);
  await view.settle();
  assert.equal(again.mock.callCount(), 2);
  view.unmount();
});

test('one press sends one answer', async () => {
  const wait = held();
  const sent = recorded({ [POST('a')]: () => wait.promise });
  const view = mount(QuestionAnswer, { card: question('a') });
  await write(view, 'Yes');
  send(view.tree);
  send(view.tree);
  await view.settle();
  send(view.tree);
  assert.equal(sent.length, 1);
  assert.equal(button(view.tree, 'Sending…').props.disabled, true);
  assert.equal(input(view.tree).props.readOnly, true);
  wait.give(saved('a'));
  await view.settle();
  assert.equal(sent.length, 1);
  view.unmount();
});

test('nothing is sent without words', async () => {
  const sent = recorded({});
  const view = mount(QuestionAnswer, { card: question('a') });
  await write(view, '   ');
  assert.equal(button(view.tree, 'Send answer').props.disabled, true);
  send(view.tree);
  await view.settle();
  assert.deepEqual(sent, []);
  view.unmount();
});

for (const [name, reply] of [
  ['the gateway failed', () => answer(500, { error: 'boom' })],
  ['the answer cannot be read', () => answer(200, null)],
  ['the answer says nothing', () => ({})],
  ['the answer is about another card', () => saved('b')],
  ['nothing came back', () => Promise.reject(new TypeError('offline'))],
]) {
  test(`not confirmed when ${name}: the words stay and the list is read again`, async () => {
    let inboxReads = 0;
    gateway({
      'GET /api/sessions': () => [chat],
      'GET /api/inbox': () => ({ needs_you: [question('a')], n: inboxReads++ }),
      [POST('a')]: reply,
    });
    const view = mount(Projects);
    await view.settle();
    typeAnswer('a', 'Keep me');
    await sendAnswer(question('a'));
    await view.settle();
    assert.equal(inboxReads, 2);
    assert.match(words(view.tree), /Could not confirm that your answer to “Question a” was saved/);
    assert.equal(answerState.get().words.a, 'Keep me');
    assert.equal(answerState.get().saved, '');
    view.unmount();
  });
}

for (const sentence of ['Question card is no longer open.', 'Inbox card has expired.', 'Question card not found.']) {
  test(`a refusal is shown in the gateway's words: ${sentence}`, async () => {
    let inboxReads = 0;
    gateway({
      'GET /api/sessions': () => [chat],
      'GET /api/inbox': () => ({ needs_you: inboxReads++ ? [] : [question('a')] }),
      [POST('a')]: () => answer(400, { error: sentence }),
    });
    const view = mount(Projects);
    await view.settle();
    typeAnswer('a', 'Late');
    await sendAnswer(question('a'));
    await view.settle();
    assert.equal(inboxReads, 2);
    assert.ok(words(view.tree).includes(`Could not save your answer to “Question a”. ${sentence}`), words(view.tree));
    button(view.tree, 'OK').props.onClick();
    await view.settle();
    assert.ok(!words(view.tree).includes(sentence));
    view.unmount();
  });
}

test('a late answer stays with its own card', async () => {
  const wait = held();
  gateway({ [POST('a')]: () => wait.promise });
  typeAnswer('a', 'For A');
  const going = sendAnswer(question('a'));
  const view = mount(QuestionAnswer, { card: question('b') });
  await write(view, 'For B');
  wait.give(answer(400, { error: 'Inbox card has expired.' }));
  await going;
  await view.settle();
  assert.equal(input(view.tree).props.value, 'For B');
  assert.equal(button(view.tree, 'Send answer').props.disabled, false);
  assert.match(failures(), /Question a/);
  assert.doesNotMatch(failures(), /Question b/);
  assert.equal(answerState.get().words.a, 'For A');
  view.unmount();
});

test('after a sign-out an older answer leaves nothing behind', async () => {
  const wait = held();
  gateway({ [POST('a')]: () => wait.promise });
  typeAnswer('a', 'Mine');
  const going = sendAnswer(question('a'));
  signedOut();
  wait.give(saved('a'));
  await going;
  assert.deepEqual(answerState.get().words, {});
  assert.equal(answerState.get().saved, '');
});

test('key requests and approvals have no field to type in', () => {
  for (const kind of ['secret_request', 'approval']) {
    const view = mount(QuestionAnswer, { card: question('k', { kind }) });
    assert.equal(elements(view.tree).filter((e) => e.type === 'input' || e.type === 'form').length, 0);
    view.unmount();
  }
});

test('a device that may not answer is told so and gets no field', async () => {
  gateway({ [POST('a')]: () => answer(403, { error: 'no' }) });
  const view = mount(QuestionAnswer, { card: question('a') });
  await write(view, 'Yes');
  send(view.tree);
  await view.settle();
  assert.equal(words(view.tree), MAY_NOT_ANSWER);
  assert.equal(elements(view.tree).filter((e) => e.type === 'input').length, 0);
  view.unmount();
});

test('when the list is closed to this device the page says where to answer', async () => {
  const refused = () => answer(403, { error: 'Phone tokens can only see and decide approvals.' });
  gateway({ 'GET /api/sessions': refused, 'GET /api/inbox': refused });
  const view = mount(Projects);
  await view.settle();
  assert.ok(words(view.tree).includes(MAY_NOT_ANSWER));
  assert.doesNotMatch(words(view.tree), /No chats yet/);
  view.unmount();
});

/** The screen with the chat's sheet open. */
async function openChats(cards) {
  const sent = recorded({ 'GET /api/sessions': () => [chat], 'GET /api/inbox': () => ({ needs_you: cards }) });
  const view = mount(Projects);
  await view.settle();
  find(view.tree, (e) => e.type === 'button' && e.props['aria-label'] === 'Open Default workspace').props.onClick();
  await view.settle();
  return { view, sent };
}

const answerCards = (tree) => elements(tree).filter((e) => e.type === QuestionAnswer).map((e) => e.props.card.id);
const sheet = (tree) => elements(tree).find((e) => e.props.title === 'Default workspace');

test('each question gets its own controls, in the chat and among other requests', async () => {
  const cards = [question('a'), question('b'), question('o', { session_id: 'gone' }), question('k', { kind: 'secret_request' })];
  const { view } = await openChats(cards);
  // Every card is handed over as itself; the key request gets nothing to type in (above).
  assert.deepEqual(answerCards(view.tree).sort(), ['a', 'b', 'k', 'o']);
  assert.match(words(view.tree), /Enter API keys in the full layout, under Needs you\./);
  view.unmount();
});

test('a question names the agent that asked, and says nothing when none is known', async () => {
  // One in the listed chat, one among the other requests.
  const named = [question('a', { asked_by_name: 'coder' }), question('o', { session_id: 'gone', asked_by_name: 'lead' })];
  const { view } = await openChats(named);
  assert.match(words(view.tree), /Asked by agent coder/);
  assert.match(words(view.tree), /Asked by agent lead/);
  view.unmount();

  signedOut();
  const { view: unknown } = await openChats([question('a', { asked_by_name: null }), question('o', { session_id: 'gone' })]);
  assert.match(words(unknown.tree), /Question a/);
  assert.match(words(unknown.tree), /Question o/);
  assert.doesNotMatch(words(unknown.tree), /Asked by/);
  unknown.unmount();
});

test('closing with words not sent asks first, and closing never sends', async () => {
  const { view, sent } = await openChats([question('a')]);
  typeAnswer('a', 'Half');
  await view.settle();
  sheet(view.tree).props.onClose();
  await view.settle();
  assert.ok(sheet(view.tree));
  assert.match(words(view.tree), /Your answer has not been sent\./);
  button(view.tree, 'Keep writing').props.onClick();
  await view.settle();
  assert.equal(answerState.get().words.a, 'Half');
  assert.doesNotMatch(words(view.tree), /has not been sent/);
  sheet(view.tree).props.onClose();
  await view.settle();
  button(view.tree, 'Throw away').props.onClick();
  await view.settle();
  assert.equal(sheet(view.tree), undefined);
  assert.equal(answerState.get().words.a, undefined);
  assert.ok(sent.every(([route]) => route.startsWith('GET ')));
  view.unmount();
});

test('closing with nothing typed just closes', async () => {
  const { view } = await openChats([question('a')]);
  sheet(view.tree).props.onClose();
  await view.settle();
  assert.equal(sheet(view.tree), undefined);
  view.unmount();
});

/** The page with its answer boxes run too: the stand-in does not run children. */
function withBoxes(node) {
  if (Array.isArray(node)) return node.map(withBoxes);
  if (!node?.props) return node;
  if (node.type === QuestionAnswer) return withBoxes(QuestionAnswer(node.props));
  return { ...node, props: { ...node.props, children: withBoxes(node.props.children) } };
}

/** The chat's sheet open over one question, with its box live in the page. */
async function openBox(post) {
  const got = { posts: 0, inbox: [question('a')] };
  gateway({
    'GET /api/sessions': () => [chat],
    'GET /api/inbox': () => ({ needs_you: got.inbox }),
    [POST('a')]: (n) => (got.posts++, post(n)),
  });
  got.view = mount(() => withBoxes(Projects({})));
  got.open = async () => {
    find(got.view.tree, (e) => e.type === 'button' && e.props['aria-label'] === 'Open Default workspace').props.onClick();
    await got.view.settle();
  };
  await got.view.settle();
  await got.open();
  return got;
}

test('in the page: a second try after a lost answer does not call the answer unsaved', async () => {
  const page = await openBox((n) => (n === 0 ? answer(500, {}) : answer(400, { error: 'Question card is no longer open.' })));
  await write(page.view, 'Blue');
  send(page.view.tree);
  await page.view.settle();
  assert.match(words(page.view.tree), /Could not confirm that your answer to “Question a” was saved/);
  assert.equal(input(page.view.tree).props.value, 'Blue');

  page.inbox = [];
  send(page.view.tree);
  await page.view.settle();
  const said = words(page.view.tree);
  assert.equal(page.posts, 2);
  assert.match(said, /No new answer was taken for “Question a”\. Question card is no longer open\. Your earlier answer may have been saved\. You wrote: “Blue”/);
  assert.doesNotMatch(said, /Could not save/);
  assert.equal(answerState.get().words.a, 'Blue');
  button(page.view.tree, 'OK').props.onClick();
  await page.view.settle();
  assert.doesNotMatch(words(page.view.tree), /earlier answer|Blue/);
  assert.equal(answerState.get().words.a, undefined);
  page.view.unmount();
});

/** A lost try, then a refused one, with the card still listed or not. */
async function lostThenRefused(listedAfter) {
  const page = await openBox((n) => (n === 0 ? answer(500, {}) : answer(400, { error: 'The answer could not be saved.' })));
  await write(page.view, 'Blue');
  send(page.view.tree);
  await page.view.settle();
  if (!listedAfter) page.inbox = [];
  send(page.view.tree);
  await page.view.settle();
  return page;
}

const putAway = async (page) => {
  button(page.view.tree, 'OK').props.onClick();
  await page.view.settle();
};

test('OK after a refusal keeps words typed since, while the card is still there', async () => {
  const page = await lostThenRefused(true);
  await write(page.view, 'Green instead');
  await putAway(page);
  assert.equal(input(page.view.tree).props.value, 'Green instead');
  assert.doesNotMatch(words(page.view.tree), /earlier answer/);
  page.view.unmount();
});

test('OK after a refusal clears a box that still holds the words sent', async () => {
  const page = await lostThenRefused(true);
  await putAway(page);
  assert.equal(input(page.view.tree).props.value, '');
  page.view.unmount();
});

test('OK after a refusal lets go of the words of a card that is gone', async () => {
  const page = await lostThenRefused(false);
  typeAnswer('a', 'Typed just before it went');
  await putAway(page);
  assert.equal(answerState.get().words.a, undefined);
  page.view.unmount();
});

test('a first reply that comes during the second try changes nothing', async (t) => {
  const first = held();
  const second = held();
  const page = await openBox((n) => (n === 0 ? first.promise : second.promise));
  await write(page.view, 'Blue');
  t.mock.timers.enable({ apis: ['setTimeout'] });
  send(page.view.tree);
  await page.view.settle();
  t.mock.timers.tick(ANSWER_MS);
  await page.view.settle();
  send(page.view.tree);
  await page.view.settle();
  first.give(saved('a'));
  await page.view.settle();
  assert.equal(page.posts, 2);
  button(page.view.tree, 'Sending…');
  assert.equal(input(page.view.tree).props.value, 'Blue');
  assert.equal(answerState.get().saved, '');
  second.give(saved('a'));
  await page.view.settle();
  assert.match(words(page.view.tree), /Answer saved for “Question a”\./);
  page.view.unmount();
});

test('OK on an unconfirmed answer keeps the words in the box', async () => {
  const page = await openBox(() => answer(500, {}));
  await write(page.view, 'Blue');
  send(page.view.tree);
  await page.view.settle();
  button(page.view.tree, 'OK').props.onClick();
  await page.view.settle();
  assert.equal(input(page.view.tree).props.value, 'Blue');
  page.view.unmount();
});

test('in the page: opening again while sending shows it, and sends nothing more', async () => {
  const wait = held();
  const page = await openBox(() => wait.promise);
  await write(page.view, 'Blue');
  send(page.view.tree);
  await page.view.settle();
  sheet(page.view.tree).props.onClose();
  await page.view.settle();
  assert.equal(sheet(page.view.tree), undefined);
  await page.open();
  assert.equal(input(page.view.tree).props.value, 'Blue');
  assert.equal(button(page.view.tree, 'Sending…').props.disabled, true);
  send(page.view.tree);
  await page.view.settle();
  assert.equal(page.posts, 1);
  wait.give(saved('a'));
  await page.view.settle();
  assert.match(words(page.view.tree), /Answer saved for “Question a”\./);
  page.view.unmount();
});

test('throwing away leaves the words of an answer on its way', async () => {
  const wait = held();
  const sent = recorded({
    'GET /api/sessions': () => [chat],
    'GET /api/inbox': () => ({ needs_you: [question('a'), question('b')] }),
    [POST('a')]: () => wait.promise,
  });
  const view = mount(Projects);
  await view.settle();
  find(view.tree, (e) => e.type === 'button' && e.props['aria-label'] === 'Open Default workspace').props.onClick();
  await view.settle();
  typeAnswer('a', 'On its way');
  typeAnswer('b', 'Half');
  const going = sendAnswer(question('a'));
  await view.settle();
  sheet(view.tree).props.onClose();
  await view.settle();
  button(view.tree, 'Throw away').props.onClick();
  await view.settle();
  assert.deepEqual(answerState.get().words, { a: 'On its way' });
  wait.give(answer(500, {}));
  await going;
  assert.equal(answerState.get().words.a, 'On its way');
  assert.equal(sent.filter(([route]) => route.startsWith('POST')).length, 1);
  view.unmount();
});

test('an answer that never comes is stopped after a minute', async (t) => {
  const page = await openBox(() => new Promise(() => {}));
  const through = globalThis.fetch;
  let stop;
  globalThis.fetch = (url, init) => {
    if (init?.method === 'POST') stop = init.signal;
    return through(url, init);
  };
  await write(page.view, 'Blue');
  t.mock.timers.enable({ apis: ['setTimeout'] });
  send(page.view.tree);
  await page.view.settle();
  t.mock.timers.tick(ANSWER_MS - 1);
  await page.view.settle();
  button(page.view.tree, 'Sending…');
  assert.equal(stop.aborted, false);
  t.mock.timers.tick(1);
  await page.view.settle();
  assert.equal(ANSWER_MS, 60000);
  assert.equal(stop.aborted, true);
  assert.match(words(page.view.tree), /Could not confirm that your answer to “Question a” was saved/);
  assert.equal(input(page.view.tree).props.value, 'Blue');
  assert.equal(button(page.view.tree, 'Send answer').props.disabled, false);
  page.view.unmount();
});

test('a lost answer after a new pairing says nothing to the next owner', async () => {
  const wait = held();
  gateway({ [POST('a')]: () => wait.promise });
  typeAnswer('a', 'Mine');
  const going = sendAnswer(question('a'));
  paired();
  wait.give(answer(500, {}));
  await going;
  assert.equal(failures(), '');
  assert.deepEqual(answerState.get().words, {});
  assert.deepEqual(answerState.get().sending, {});
});

test('a lost answer after a sign-out alone is still not called unsaved', async () => {
  const wait = held();
  gateway({ [POST('a')]: () => wait.promise });
  typeAnswer('a', 'Mine');
  const going = sendAnswer(question('a'));
  signedOut();
  wait.give(answer(500, {}));
  await going;
  assert.match(failures(), /Could not confirm/);
  assert.deepEqual(answerState.get().sending, {});
});
