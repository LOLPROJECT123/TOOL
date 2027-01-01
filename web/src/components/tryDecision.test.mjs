// "Try a decision" (#28): nothing is sent before the press, the model that
// answers is named, a figure that is missing is "not known", and an answer or a
// mark that comes late or gets lost is never taken for more than it is.

import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { describe, it } from 'node:test';
import { answer, button, find, gateway, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

// The stand-in's JSX drops `key`; the card reads the table again by changing one.
const jsx = 'export const Fragment = "fragment"; export const jsx = (type, props, key) => ({ type, props, key }); export const jsxs = jsx;';
registerHooks({
  resolve: (specifier, context, next) =>
    specifier === 'react/jsx-runtime' ? { url: `data:text/javascript,${encodeURIComponent(jsx)}`, shortCircuit: true } : next(specifier, context),
});

const { TryDecisionCard } = await import('./TryDecisionCard.tsx');
const { choices } = await import('./tryDecision.ts');
const { DecisionCalibration, SlotEditor, SpendSettingsPanel } =await import('./SpendSettingsPanel.tsx');

const SLOT = { slot: 'decide', provider: 'ollama', model_id: 'small-one' };
const lost = () => Promise.reject(new TypeError('lost'));
const decided = (over = {}) => ({
  id: 'dec_1',
  value: 'code',
  p_null: 0.2,
  abstained: false,
  abstain_reason: null,
  latency_ms: 340,
  provider: 'ollama',
  model: 'small-one',
  p_source: 'model-stated',
  ...over,
});

/** The card with a stand-in gateway; `sent` is every request it made. */
function open(routes = {}, ...given) {
  // `undefined` is a value of its own here: the model is not known.
  const current = given.length ? given[0] : SLOT;
  gateway(routes);
  const answerIt = globalThis.fetch;
  const sent = [];
  globalThis.fetch = (input, init) => {
    sent.push({ url: input, method: init?.method ?? 'GET', body: init?.body && JSON.parse(init.body) });
    return answerIt(input, init);
  };
  const props = { current, children: 'THE TABLE' };
  const screen = mount(TryDecisionCard, props);
  const box = (label) => find(screen.tree, (e) => e.props['aria-label'] === label);
  const type = async (text, label = 'Request to try') => {
    box(label).props.onChange({ target: { value: text } });
    return screen.settle();
  };
  const press = async (label) => {
    button(screen.tree, label).props.onClick();
    return screen.settle();
  };
  const text = () => words(screen.tree);
  const table = () => find(screen.tree, (e) => e.props.children === 'THE TABLE').key;
  return { screen, sent, props, box, type, press, text, table };
}

async function tried(routes, request = 'sort this list') {
  const card = open(routes);
  await card.type(request);
  await card.press('Try it');
  return card;
}

const noButton = (card, label) => assert.throws(() => button(card.screen.tree, label), /not on the screen/);

describe('the choices typed', () => {
  it('are split at commas and lines, without blanks', () => {
    assert.deepEqual(choices(' one, two\nthree ,, '), ['one', 'two', 'three']);
    assert.deepEqual(choices('  '), []);
  });
});

describe('in the settings page', () => {
  it('the Decision helper is said to be used by pull request feedback, not to sort chats', async () => {
    gateway({});
    const screen = mount(SlotEditor, { name: 'decide', current: null, onSaved: () => {} });
    const text = words(await screen.settle());
    assert.match(text, /Besides “Try a decision” below, only pull request feedback uses it, to sort review comments\./);
    assert.match(text, /If it is not sure, the comment is set aside as unclear or suspicious\./);
    assert.doesNotMatch(text, /kind of task|built-in rules instead/);
  });

  it('the card gets the Decision helper’s model, and holds the calibration table', async () => {
    for (const [slots, current] of [
      [() => ({ slots: [{ ...SLOT, slot: 'draft' }, SLOT] }), SLOT],
      [() => ({ slots: [] }), null],
      [lost, undefined],
    ]) {
      gateway({ 'GET /api/utility-slots': slots, 'GET /api/spend/prices': () => ({ prices: [] }), 'GET /api/router/pareto?floor=0.8': () => ({ suggestion: null, candidates: [] }) });
      const screen = mount(SpendSettingsPanel);
      const card = find(await screen.settle(), (e) => e.type === TryDecisionCard);
      assert.deepEqual(card.props.current, current);
      assert.equal(card.props.children.type, DecisionCalibration);
      screen.unmount();
    }
  });
});

describe('before the button', () => {
  it('nothing is sent while typing', async () => {
    const card = open();
    await card.type('sort this list');
    await card.type('a, b', 'Choices');
    assert.deepEqual(card.sent, []);
  });

  it('the card names the local model that answers, and what is kept', () => {
    const card = open();
    assert.match(card.text(), /answered by ollama \/ small-one, the local model set as Decision helper/);
    assert.match(card.text(), /The text you type is not stored: only a fingerprint of it/);
    assert.match(card.text(), /your list of choices, the answer.*how sure it said it was, why there was no decision, which model, how long it took, your mark/);
    assert.match(card.text(), /A timing record of the question is kept too, while timing is recorded/);
    assert.match(card.text(), /It changes nothing else/);
  });

  it('a model that is not set, or not known, sends nothing', async () => {
    for (const [current, said] of [
      [null, /No model is set for the decision helper/],
      [undefined, /Which local model would answer is not known, so trying is off/],
    ]) {
      const card = open({}, current);
      await card.type('sort this list');
      assert.equal(button(card.screen.tree, 'Try it').props.disabled, true);
      assert.match(card.text(), said);
      assert.doesNotMatch(card.text(), /answered by/);
      await card.press('Try it');
      assert.deepEqual(card.sent, []);
    }
  });

  it('no text, or fewer than two choices, sends nothing', async () => {
    for (const [request, list] of [['  ', 'a, b'], ['sort this list', 'only']]) {
      const card = open();
      await card.type(request);
      await card.type(list, 'Choices');
      assert.equal(button(card.screen.tree, 'Try it').props.disabled, true);
      await card.press('Try it');
      assert.deepEqual(card.sent, []);
    }
  });
});

describe('a try', () => {
  it('sends the text and the choices, and shows the decision and why', async () => {
    const card = await tried({ 'POST /api/decide': () => decided() });
    assert.deepEqual(card.sent, [
      { url: '/api/decide', method: 'POST', body: { input: 'sort this list', choice: { labels: ['question', 'writing', 'code', 'something else'] } } },
    ]);
    assert.match(card.text(), /It would choose: code/);
    assert.match(card.text(), /says it is 80% sure \(its own guess\)/);
    assert.match(card.text(), /ollama \/ small-one answered in 340 ms/);
    assert.match(card.text(), /gives no other reason/);
  });

  it('says beside the model’s claim what the owner’s own marks say', async () => {
    for (const [record, said] of [
      [{ p_right: 0.6875, n: 12, need: 5, this_sure: true }, /In your marks, answers this sure from this model were right about 69% of the time \(from 12\)\./],
      [{ p_right: null, n: 7, need: 30, this_sure: false }, /Not enough marked answers from this model yet to compare \(have 7, need 30\)\./],
      [{ p_right: null, n: 2, need: 5, this_sure: true }, /Not enough marked answers this sure from this model yet to compare \(have 2, need 5\)\./],
      [null, /What your own marks say about this could not be read\./],
      [{ p_right: '0.9', n: 12, need: 5, this_sure: true }, /could not be read/],
    ]) {
      const card = await tried({ 'POST /api/decide': () => decided({ record }) });
      assert.match(card.text(), said);
      if (record?.p_right === null) assert.doesNotMatch(card.text(), /of the time/);
    }
  });

  it('gives no record where there is no answer the figure is about', async () => {
    const card = await tried({ 'POST /api/decide': () => decided({ value: null, abstain_reason: 'model_said_null', p_null: 0.9, record: null }) });
    assert.doesNotMatch(card.text(), /your (own )?marks/i);
  });

  it('is sent once for two presses', async () => {
    const card = open({ 'POST /api/decide': () => decided() });
    await card.type('sort this list');
    const go = button(card.screen.tree, 'Try it').props.onClick;
    go();
    go();
    await card.screen.settle();
    assert.equal(card.sent.length, 1);
  });

  it('with no decision says why, and offers no mark', async () => {
    for (const [reason, said, p] of [
      ['unsure', /not sure enough to choose/, 0.7],
      ['model_said_null', /none of the choices fits/, 0.9],
      ['not_json', /could not be used/, null],
    ]) {
      const card = await tried({ 'POST /api/decide': () => decided({ value: null, abstained: true, abstain_reason: reason, p_null: p }) });
      assert.match(card.text(), /No decision/);
      assert.match(card.text(), said, reason);
      noButton(card, 'Right');
      noButton(card, 'Wrong');
      // The stated figure is for "none, or wrong": only beside a doubtful choice
      // can it be turned into how sure the model is.
      if (reason === 'unsure') assert.match(card.text(), /says it is 30% sure/);
      else assert.doesNotMatch(card.text(), /\d ?%|How sure|says it is/, reason);
    }
  });

  it('a missing figure is not known, never 0', async () => {
    const card = await tried({ 'POST /api/decide': () => decided({ p_null: null, latency_ms: undefined }) });
    assert.match(card.text(), /How sure it says it is: not known/);
    assert.match(card.text(), /Time taken: not known/);
    assert.doesNotMatch(card.text(), /\b0 ?(%|ms)|100%/);
  });

  it('that is refused says what the gateway said, and keeps the text', async () => {
    const card = await tried({ 'POST /api/decide': () => answer(409, { error: 'That engine is off.', sent: false }) });
    assert.match(card.text(), /That engine is off\. Nothing was sent\./);
    assert.equal(card.box('Request to try').props.value, 'sort this list');
    assert.equal(button(card.screen.tree, 'Try it').props['aria-disabled'], false);
  });

  it('whose answer is lost or unreadable says so, and keeps the text', async () => {
    for (const reply of [lost, () => ({ something: 'else' }), () => answer(500, {})]) {
      const card = await tried({ 'POST /api/decide': reply });
      assert.match(card.text(), /No usable answer came back, so it is not known whether the model was asked/);
      assert.doesNotMatch(card.text(), /It would choose|No decision/);
      assert.equal(card.box('Request to try').props.value, 'sort this list');
      await card.press('Try it');
      assert.equal(card.sent.length, 2);
    }
  });

  it('that answers late does not land on a newer one', async () => {
    const slow = held();
    const card = open({ 'POST /api/decide': (n) => (n === 0 ? slow.promise : decided({ id: 'dec_2', value: 'writing' })) });
    await card.type('first');
    await card.press('Try it');
    assert.match(card.text(), /Asking/);
    await card.type('second');
    await card.press('Try it');
    slow.give(decided());
    await card.screen.settle();
    assert.match(card.text(), /It would choose: writing/);
    assert.doesNotMatch(card.text(), /It would choose: code/);
  });

  it('that answers after the text or the choices changed is not shown', async () => {
    for (const label of ['Request to try', 'Choices']) {
      const slow = held();
      const card = open({ 'POST /api/decide': () => slow.promise });
      await card.type('first');
      await card.press('Try it');
      await card.type('x, y', label);
      slow.give(decided());
      await card.screen.settle();
      assert.doesNotMatch(card.text(), /It would choose|Asking/);
    }
  });
});

describe('marking the answer', () => {
  const routes = (label) => ({ 'POST /api/decide': () => decided(), 'POST /api/decide/dec_1/label': label });
  const marks = (card) => card.sent.filter((r) => r.url.endsWith('/label'));

  it('sends right or wrong once, and reads the table again', async () => {
    for (const [label, correct, said] of [['Right', true, /Marked right\./], ['Wrong', false, /Marked wrong\./]]) {
      const card = await tried(routes(() => ({ id: 'dec_1', label: label.toLowerCase() })));
      const before = card.table();
      const mark = button(card.screen.tree, label).props.onClick;
      mark();
      mark();
      await card.screen.settle();
      assert.deepEqual(marks(card).map((r) => r.body), [{ correct }]);
      assert.match(card.text(), said);
      assert.notEqual(card.table(), before);
      await card.press(label);
      assert.equal(marks(card).length, 1);
      assert.equal(button(card.screen.tree, label).props['aria-disabled'], true);
    }
  });

  it('whose answer is lost says it could not be confirmed, reads the table again, and can be sent again', async () => {
    for (const reply of [lost, () => answer(503, { error: 'busy' }), () => ({ something: 'else' })]) {
      const card = await tried(routes((n) => (n === 0 ? reply() : { id: 'dec_1', label: 'right' })));
      const before = card.table();
      await card.press('Right');
      assert.match(card.text(), /could not be confirmed/);
      assert.doesNotMatch(card.text(), /Marked right/);
      assert.notEqual(card.table(), before);
      await card.press('Right');
      assert.equal(marks(card).length, 2);
      assert.match(card.text(), /Marked right\./);
    }
  });

  it('that is refused says so', async () => {
    const card = await tried(routes(() => answer(404, { error: 'No such answer.' })));
    await card.press('Wrong');
    assert.match(card.text(), /Not marked: No such answer\./);
    assert.doesNotMatch(card.text(), /could not be confirmed|Marked wrong/);
  });

  it('that answers late does not land on a newer try, and the table is still read', async () => {
    const slow = held();
    const card = await tried({
      'POST /api/decide': (n) => decided(n === 0 ? {} : { id: 'dec_2', value: 'writing' }),
      'POST /api/decide/dec_1/label': () => slow.promise,
      'POST /api/decide/dec_2/label': () => ({ id: 'dec_2', label: 'wrong' }),
    });
    await card.press('Right');
    await card.type('second');
    await card.press('Try it');
    const before = card.table();
    slow.give({ id: 'dec_1', label: 'right' });
    await card.screen.settle();
    assert.doesNotMatch(card.text(), /Marked right/);
    assert.notEqual(card.table(), before);
    await card.press('Wrong');
    assert.match(card.text(), /Marked wrong\./);
  });
});
