// Spending caps, prices, recorded costs and the model for a message: none may
// read as empty, as zero or as off when it was not read.

import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { describe, it } from 'node:test';
import { answer, button, elements, find, gateway, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

// The full layout also uses a layout effect and a focus trap, which the stand lacks.
registerHooks({
  resolve(specifier, context, next) {
    if (specifier === '../i18n/a11y') return { url: 'data:text/javascript,export const useFocusTrap = () => {};', shortCircuit: true };
    if (specifier !== 'react') return next(specifier, context);
    const code = 'export const createElement = (type, props) => ({ type, props: props ?? {} }); const r = globalThis.standInReact; export default r; export const { useState, useRef, useEffect, useCallback, useMemo, useSyncExternalStore, useId } = r; export const useLayoutEffect = r.useEffect;';
    return { url: `data:text/javascript,${encodeURIComponent(code)}`, shortCircuit: true };
  },
});
const nothing = () => {};
Object.assign(globalThis.document, { documentElement: { setAttribute: nothing }, querySelector: () => null, getElementById: () => null });
Object.assign(globalThis.window, { setInterval: () => 0, clearInterval: nothing, innerWidth: 1200, alert: nothing });

const { default: App } = await import('../App.tsx');
const { Messages } = await import('../mobile/home/Messages.tsx');
const { PricingAndEnginePanel } = await import('./PricingAndEnginePanel.tsx');
const { BlackboardAndOfflineView } = await import('./Phases4to9Views.tsx');

const caps = { budgets: [{ provider: 'openai', spent_usd: 1, cap_usd: 5, remaining_usd: 4, state: 'ok' }] };
const list = { total_models: 1, models: [] };
const PRICES = 'GET /api/pricing/catalog?limit=40&q=';
const lost = () => Promise.reject(new TypeError('lost'));

describe('the spending caps', () => {
  it('are not an empty card while they are not known', async () => {
    const slow = held();
    for (const [first, said] of [
      [() => slow.promise, /Reading the caps…/],
      [() => answer(500, { error: 'Shut.' }), /Caps and spending are not known\..*could not be read\. Shut\./],
      [lost, /Caps and spending are not known\./],
      [() => ({}), /Caps and spending are not known\./],
    ]) {
      gateway({ 'GET /api/usage/budgets': first, [PRICES]: () => list });
      const screen = mount(PricingAndEnginePanel);
      assert.match(words(await screen.settle()), said);
      screen.unmount();
    }
  });

  it('can be read again', async () => {
    gateway({ 'GET /api/usage/budgets': (n) => (n === 0 ? lost() : caps), [PRICES]: () => list });
    const screen = mount(PricingAndEnginePanel);
    button(await screen.settle(), 'Try again').props.onClick();
    const text = words(await screen.settle());
    assert.match(text, /\$1\.0000 \/ \$5\.00 cap/);
    assert.doesNotMatch(text, /Caps and spending are not known|could not be read\./);
    screen.unmount();
  });
});

describe('the price list', () => {
  const type = async (screen, value) =>
    elements(await screen.settle()).find((e) => e.props.placeholder?.startsWith('Filter')).props.onChange({ target: { value } });

  it('that could not be read again is marked as older', async () => {
    gateway({
      'GET /api/usage/budgets': () => caps,
      [PRICES]: () => list,
      [`${PRICES}a`]: (n) => (n === 0 ? answer(500, {}) : { total_models: 7, models: [] }),
    });
    const screen = mount(PricingAndEnginePanel);
    await type(screen, 'a');
    let tree = await screen.settle();
    assert.match(words(tree), /Price list \(1 models\)/);
    assert.match(words(tree), /The price list could not be read\. What is shown is from the last time it was read\./);
    button(tree, 'Try again').props.onClick();
    tree = await screen.settle();
    assert.match(words(tree), /Price list \(7 models\)/);
    assert.doesNotMatch(words(tree), /could not be read/);
    screen.unmount();
  });

  it('is taken off after a refusal, and a late answer is dropped', async () => {
    const slow = held();
    gateway({
      'GET /api/usage/budgets': () => caps,
      [PRICES]: () => list,
      [`${PRICES}a`]: () => slow.promise,
      [`${PRICES}ab`]: () => answer(401, {}),
    });
    const screen = mount(PricingAndEnginePanel);
    await type(screen, 'a');
    await type(screen, 'ab');
    await screen.settle();
    slow.give(list);
    const text = words(await screen.settle());
    assert.match(text, /The price list is not loaded\./);
    assert.match(text, /not signed in/);
    screen.unmount();
  });
});

/** The desktop on its Metrics tab, against a gateway where `route` answers. */
async function metrics(route) {
  const real = globalThis.fetch;
  globalThis.fetch = async (input, init) => {
    const own = await route(new URL(String(input), 'http://g').pathname, init);
    return own ?? new Response('{}', { status: 404 });
  };
  const view = mount(App);
  await view.settle();
  find(view.tree, (e) => e.type === 'button' && words(e).includes('Metrics & Usage')).props.onClick();
  await view.settle();
  return {
    view,
    nav: () => words(find(view.tree, (e) => e.type === 'button' && words(e).includes('Metrics & Usage'))),
    done: () => {
      view.unmount();
      globalThis.fetch = real;
    },
  };
}

describe('the usage records and recent models', () => {
  const json = (body, status = 200) => new Response(JSON.stringify(body), { status });

  it('that were not read are not none', async () => {
    const app = await metrics(() => json({}, 500));
    try {
      const text = words(app.view.tree);
      assert.match(app.nav(), /\?$/);
      assert.match(text, /runs not known/);
      assert.match(text, /The recorded runs and their costs are not known\./);
      assert.match(text, /The recent chat models are not known\./);
      assert.doesNotMatch(text, /0 recorded run|No reply has recorded|Send a message in Chat to populate/);
    } finally {
      app.done();
    }
  });

  it('that were read as none say so', async () => {
    const app = await metrics((path) => (path === '/api/usage' || path === '/api/warm-pool' ? json([]) : undefined));
    try {
      const text = words(app.view.tree);
      assert.match(text, /0 recorded run\(s\)/);
      assert.match(text, /No reply has recorded a model since TOOL started\./);
      assert.doesNotMatch(text, /(usage records|recent chat models) could not be read/i);
    } finally {
      app.done();
    }
  });
});

describe('what may be missing from a figure', () => {
  it('is said beside the spending, not only on hover', async () => {
    const note = 'No certain price for 1 call.';
    for (const [count, shown] of [[1, true], [0, false]]) {
      gateway({
        'GET /api/usage/budgets': () => ({ budgets: [{ ...caps.budgets[0], note, price_uncertain_calls: count }] }),
        [PRICES]: () => list,
      });
      const screen = mount(PricingAndEnginePanel);
      assert.equal(words(await screen.settle()).includes(note), shown);
      screen.unmount();
    }
  });

  it('after a failed filter the rows are called those of the filter before', async () => {
    gateway({
      'GET /api/usage/budgets': () => caps,
      [PRICES]: () => list,
      [`${PRICES}a`]: () => list,
      [`${PRICES}ab`]: () => answer(500, {}),
    });
    const screen = mount(PricingAndEnginePanel);
    const type = async (value) =>
      elements(await screen.settle()).find((e) => e.props.placeholder?.startsWith('Filter')).props.onChange({ target: { value } });
    await type('a');
    assert.doesNotMatch(words(await screen.settle()), /filter before/);
    await type('ab');
    assert.match(words(await screen.settle()), /The rows shown are from the filter before: "a"\./);
    screen.unmount();
  });

  it('the usage list says when it holds only the latest', async () => {
    const rows = Array.from({ length: 200 }, (_, i) => ({ id: String(i), provider: 'p', model_id: 'm', residency: 'Local', est_cost_usd: 0 }));
    const app = await metrics((path) => (path === '/api/usage' ? new Response(JSON.stringify(rows)) : undefined));
    try {
      assert.match(app.nav(), /latest 200$/);
      assert.match(words(app.view.tree), /latest 200 runs/);
    } finally {
      app.done();
    }
  });

  it('the phone says a cost is not known', async () => {
    const reply = { id: '1', actor_kind: 'assistant', event_type: 'message', payload: { text: 'x', metrics: { est_cost_usd: 0.5, cost_source: 'reserved_upper_bound_usage_not_reported' } } };
    const list = mount(Messages, { chat: { events: [reply], streamingText: null, metrics: null, sending: false } });
    const message = elements(await list.settle()).find((e) => e.type?.name === 'Message');
    list.unmount();
    const one = mount(message.type, message.props);
    const text = words(await one.settle());
    assert.match(text, /Cost: Unknown/);
    assert.doesNotMatch(text, /\$0\.5/);
    one.unmount();
  });
});

describe('a recorded edit', () => {
  it('has no made-up cost or model', async () => {
    const history = [
      { version: 1, actor_name: 'A', actor_kind: 'agent', model_id: null, est_cost_usd: null },
      { version: 2, actor_name: 'B', actor_kind: 'agent', model_id: 'm', est_cost_usd: 0.5 },
      { version: 3, actor_name: 'C', actor_kind: 'human', est_cost_usd: 0 },
    ];
    gateway({ 'GET /api/blackboard': () => [{ content: 'x', history }], 'GET /api/offline/outbox': () => ({ outbox: [] }) });
    const screen = mount(BlackboardAndOfflineView);
    const text = words(await screen.settle());
    assert.match(text, /model not known · cost not known/);
    assert.match(text, /m · \$0\.5000/);
    assert.match(text, /human · \$0\.0000/);
    screen.unmount();
  });

  it('is not there on a new board, which says that it is empty', async () => {
    gateway({ 'GET /api/blackboard': () => [{ content: '', version: 0, presence: [], history: [] }], 'GET /api/offline/outbox': () => ({ outbox: [] }) });
    const screen = mount(BlackboardAndOfflineView);
    const text = words(await screen.settle());
    assert.match(text, /The board is empty\./);
    assert.doesNotMatch(text, /Version History/);
    screen.unmount();
  });

  it('made with the page’s button is the person’s, with no model or cost', async () => {
    gateway({ 'GET /api/blackboard': () => [{ content: 'x', history: [] }], 'GET /api/offline/outbox': () => ({ outbox: [] }) });
    const standIn = globalThis.fetch;
    let body;
    globalThis.fetch = (url, init) => {
      if (url !== '/api/blackboard/board_main/edit') return standIn(url, init);
      body = JSON.parse(init.body);
      return Promise.resolve(new Response('{}'));
    };
    const screen = mount(BlackboardAndOfflineView);
    let tree = await screen.settle();
    const box = () => find(tree, (e) => e.props['aria-label'] === 'Text to add to the board');
    assert.equal(box().props.value, '');
    assert.equal(button(tree, 'Add to the board').props.disabled, true);
    box().props.onChange({ target: { value: 'My line' } });
    tree = await screen.settle();
    button(tree, 'Add to the board').props.onClick();
    await screen.settle();
    assert.equal(body.content, 'My line');
    assert.equal(body.actor_kind, 'human');
    assert.equal(body.actor_name, 'Owner');
    assert.equal('model_id' in body, false);
    assert.equal('est_cost_usd' in body, false);
    assert.equal('mode' in body, false);
    screen.unmount();
    globalThis.fetch = standIn;
  });

  /** The page with `line` typed, whose edit is answered by `answered`. */
  const adding = async (answered) => {
    const seen = { posts: 0, reads: 0 };
    gateway({
      'GET /api/blackboard': () => (seen.reads++, [{ content: '', history: [] }]),
      'GET /api/offline/outbox': () => ({ outbox: [] }),
      'POST /api/blackboard/board_main/edit': () => (seen.posts++, answered()),
    });
    const screen = mount(BlackboardAndOfflineView);
    const box = async () => find(await screen.settle(), (e) => e.props['aria-label'] === 'Text to add to the board');
    (await box()).props.onChange({ target: { value: 'My line' } });
    const press = button(await screen.settle(), 'Add to the board').props.onClick;
    const reads = seen.reads;
    press();
    return { screen, seen, box, press, readsSince: () => seen.reads - reads };
  };

  it('leaves the box only once it is added', async () => {
    const at = await adding(() => ({}));
    assert.equal((await at.box()).props.value, '');
    assert.equal(at.readsSince(), 1);
    at.screen.unmount();
  });

  it('keeps the text and says why when it is refused', async () => {
    const at = await adding(() => answer(403, { error: 'You may not write here.' }));
    assert.equal((await at.box()).props.value, 'My line');
    assert.match(words(await at.screen.settle()), /Not added\. You may not write here\./);
    at.screen.unmount();
  });

  it('keeps the text, says it is unconfirmed and reads the board when the answer is lost', async () => {
    const at = await adding(() => Promise.reject(new TypeError('lost')));
    assert.equal((await at.box()).props.value, 'My line');
    assert.match(words(await at.screen.settle()), /Could not confirm that it was added/);
    assert.equal(at.readsSince(), 1);
    at.screen.unmount();
  });

  it('is sent once for two presses', async () => {
    const slow = held();
    const at = await adding(() => slow.promise);
    at.press();
    assert.equal(button(await at.screen.settle(), 'Add to the board').props.disabled, true);
    slow.give({});
    await at.screen.settle();
    assert.equal(at.seen.posts, 1);
    at.screen.unmount();
  });
});
