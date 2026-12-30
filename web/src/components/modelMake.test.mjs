// Dense or mixture of experts in the model picker: the words, and the picker
// showing them.

import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { describe, it } from 'node:test';
import { elements, find, mount, words } from '../mobile/shell/testing/screenStand.mjs';
import { MAKE_FILTER_OPTIONS, makeBadge, makeWords, matchesMakeFilter } from './modelMake.ts';

registerHooks({
  resolve(specifier, context, next) {
    if (specifier !== 'react') return next(specifier, context);
    const code = 'export const createElement = (type, props) => ({ type, props: props ?? {} }); const r = globalThis.standInReact; export default r; export const { useState, useRef, useEffect, useCallback, useMemo, useSyncExternalStore, useId } = r; export const useLayoutEffect = r.useEffect;';
    return { url: `data:text/javascript,${encodeURIComponent(code)}`, shortCircuit: true };
  },
});
Object.assign(globalThis.window, { setInterval: () => 0, clearInterval: () => {} });
const { ModelPicker } = await import('./ModelPicker.tsx');

const make = (kind, total_params = null, active_params = null, experts = null, experts_used = null) => ({ kind, total_params, active_params, experts, experts_used });
const DENSE_MEANS = 'All of it has to fit into memory, and all of it works on each word.';
const MIXTURE_MEANS =
  'All of it has to fit into memory, but only part of it works on each word, so it can answer faster than its size suggests (not always on this computer).';
const ALL_EXPERTS = 'All of it has to fit into memory, and all of its experts work on each word.';
const FITS_ONLY = 'All of it has to fit into memory.';

describe('how a model is built', () => {
  it('gives a mixture its sizes, its experts and what that means', () => {
    assert.equal(
      makeWords(make('mixture', 46_700_000_000, 12_900_000_000, 8, 2)),
      `Mixture of experts: 46.7 billion parameters in total, about 12.9 billion of them work on each word (estimated), 8 experts. ${MIXTURE_MEANS}`,
    );
  });

  it('says which size is not known', () => {
    assert.equal(
      makeWords(make('mixture', 500_000_000, null, 4, 2)),
      `Mixture of experts: 500 million parameters in total, active size not known, 4 experts. ${MIXTURE_MEANS}`,
    );
    assert.equal(
      makeWords(make('mixture', null, null, 4)),
      `Mixture of experts: total size not known, active size not known, 4 experts. ${FITS_ONLY}`,
    );
  });

  it('says only part works where fewer experts are used than there are', () => {
    const said = (used) => makeWords(make('mixture', null, null, 4, used));
    assert.ok(said(3).endsWith(MIXTURE_MEANS));
    assert.ok(said(4).endsWith(`4 experts. ${ALL_EXPERTS}`));
    for (const unknownUse of [null, 0, undefined]) assert.ok(said(unknownUse).endsWith(`4 experts. ${FITS_ONLY}`));
  });

  it('gives a dense model its size', () => {
    assert.equal(makeWords(make('dense', 8_000_000_000, 8_000_000_000)), `Dense: 8 billion parameters. ${DENSE_MEANS}`);
    assert.equal(makeWords(make('dense')), `Dense: total size not known. ${DENSE_MEANS}`);
    assert.equal(makeWords(make('dense', 1400, 1400)), `Dense: 1400 parameters. ${DENSE_MEANS}`);
  });

  it('never calls what is not known dense', () => {
    for (const given of [make('not_known'), make('something_new', 5, 5, 4)]) {
      assert.equal(makeWords(given), 'Dense or mixture of experts: not known.');
    }
    // A mixture without valid integer experts > 1 says no more than not known, matching makeBadge.
    for (const experts of [null, undefined, 0, 1, -2, 1.5, NaN, Infinity, -Infinity]) {
      const invalid = make('mixture', 500, 100, experts, 2);
      assert.equal(makeWords(invalid), 'Dense or mixture of experts: not known.');
      assert.equal(makeBadge(invalid), 'Architecture: unknown');
    }
    // Invalid experts_used values are treated as unknown use in both makeWords and makeBadge.
    for (const used of [null, undefined, 0, -1, 1.5, NaN, Infinity, -Infinity]) {
      const m = make('mixture', null, null, 4, used);
      assert.ok(makeWords(m).endsWith(`4 experts. ${FITS_ONLY}`));
      assert.equal(makeBadge(m), 'MoE · 4 experts');
    }
  });

  it('says nothing where the gateway gives nothing', () => {
    assert.equal(makeWords(null), null);
    assert.equal(makeWords(undefined), null);
  });
});

describe('architecture badges', () => {
  it('returns null when no make is given', () => {
    assert.equal(makeBadge(null), null);
    assert.equal(makeBadge(undefined), null);
  });

  it('labels dense models without inferring from names', () => {
    assert.equal(makeBadge(make('dense', 8_000_000_000, 8_000_000_000)), 'Dense');
    assert.equal(makeBadge(make('dense')), 'Dense');
  });

  it('labels mixtures with active/total experts when experts_used is strictly less than experts', () => {
    assert.equal(makeBadge(make('mixture', 46_700_000_000, 12_900_000_000, 8, 2)), 'MoE · 2/8 experts');
    assert.equal(makeBadge(make('mixture', null, null, 4, 1)), 'MoE · 1/4 experts');
    assert.equal(makeBadge(make('mixture', null, null, 4, 3)), 'MoE · 3/4 experts');
  });

  it('omits experts_used when missing, zero, negative, non-integer, or >= experts', () => {
    for (const used of [null, undefined, 0, -1, 1.5, NaN, Infinity, 4, 5]) {
      assert.equal(makeBadge(make('mixture', null, null, 4, used)), 'MoE · 4 experts');
    }
  });

  it('labels not_known and invalid mixtures as Architecture: unknown', () => {
    assert.equal(makeBadge(make('not_known')), 'Architecture: unknown');
    assert.equal(makeBadge(make('something_new', 5, 5, 4)), 'Architecture: unknown');
    for (const experts of [null, undefined, 0, 1, -2, 2.5, NaN, Infinity, -Infinity]) {
      assert.equal(makeBadge(make('mixture', 500, 100, experts, 2)), 'Architecture: unknown');
    }
  });
});

describe('architecture filter', () => {
  it('exposes the expected filter options', () => {
    assert.deepEqual(MAKE_FILTER_OPTIONS, [
      { value: '', label: 'All architectures' },
      { value: 'dense', label: 'Dense' },
      { value: 'mixture', label: 'Mixture of experts' },
      { value: 'not_known', label: 'Not known' },
    ]);
  });

  it('matches everything for the empty filter', () => {
    for (const m of [null, undefined, make('dense'), make('mixture', null, null, 8, 2), make('mixture', null, null, 1), make('not_known')]) {
      assert.equal(matchesMakeFilter(m, ''), true);
    }
  });

  it('matches only dense models for dense filter', () => {
    assert.equal(matchesMakeFilter(make('dense'), 'dense'), true);
    assert.equal(matchesMakeFilter(make('mixture', null, null, 8, 2), 'dense'), false);
    assert.equal(matchesMakeFilter(make('not_known'), 'dense'), false);
    assert.equal(matchesMakeFilter(null, 'dense'), false);
    assert.equal(matchesMakeFilter(undefined, 'dense'), false);
  });

  it('matches only valid mixtures with integer experts > 1', () => {
    assert.equal(matchesMakeFilter(make('mixture', null, null, 8, 2), 'mixture'), true);
    assert.equal(matchesMakeFilter(make('mixture', null, null, 2), 'mixture'), true);
    for (const experts of [null, undefined, 0, 1, -4, 3.5, NaN, Infinity, -Infinity]) {
      assert.equal(matchesMakeFilter(make('mixture', null, null, experts), 'mixture'), false);
    }
    assert.equal(matchesMakeFilter(make('dense'), 'mixture'), false);
    assert.equal(matchesMakeFilter(make('not_known'), 'mixture'), false);
    assert.equal(matchesMakeFilter(null, 'mixture'), false);
    assert.equal(matchesMakeFilter(undefined, 'mixture'), false);
  });

  it('matches null, undefined, not_known, unknown kinds, and invalid mixtures for not_known filter', () => {
    assert.equal(matchesMakeFilter(null, 'not_known'), true);
    assert.equal(matchesMakeFilter(undefined, 'not_known'), true);
    assert.equal(matchesMakeFilter(make('not_known'), 'not_known'), true);
    assert.equal(matchesMakeFilter(make('something_new', 5, 5, 4), 'not_known'), true);
    assert.equal(matchesMakeFilter(make('something_new', 5, 5, 4), 'dense'), false);
    assert.equal(matchesMakeFilter(make('something_new', 5, 5, 4), 'mixture'), false);
    for (const experts of [null, undefined, 0, 1, -4, 3.5, NaN, Infinity, -Infinity]) {
      assert.equal(matchesMakeFilter(make('mixture', null, null, experts), 'not_known'), true);
    }
    assert.equal(matchesMakeFilter(make('mixture', null, null, 8, 2), 'not_known'), false);
    assert.equal(matchesMakeFilter(make('dense'), 'not_known'), false);
  });
});

const unknown = { value: null, source: 'unknown' };
const entry = (name, more) => ({
  provider: name, model_id: name, name, endpoint: null, aka: [], group: 'device', device: 'Somewhere',
  disk_gb: unknown, quant: unknown, declared_ctx: unknown, loaded_ctx: unknown, loaded: unknown, licence: unknown,
  tok_per_sec: unknown, capabilities: unknown, memory_gb: unknown, fit: { badge: 'unknown', reason: '', sum: null },
  file_check: null, running: true, paid: false, not_for_chat: null, split_unknown: false, price: null, allowed_by_privacy: true,
  refusals_removed: null, suggested_ctx: null, context_short: null, ...more,
});

it('the picker shows it for the models that have it, and for no other', async (t) => {
  const real = globalThis.fetch;
  const list = {
    entries: [entry('Here', { make: make('mixture', 500, null, 4) }), entry('Far', { group: 'api', make: null })],
    notes: [], choice: { status: 'none', pick: null, reasons: [], runners_up: [] }, pin: null, allow_paid: false,
  };
  globalThis.fetch = async (url) => (String(url) === '/api/model-picker' ? new Response(JSON.stringify(list)) : new Response('{}', { status: 404 }));
  const view = mount(ModelPicker, { sessionId: 'a', privacyClass: 'local_only' });
  t.after(() => {
    view.unmount();
    globalThis.fetch = real;
  });
  await view.settle();
  const cards = elements(view.tree).filter((e) => e.type === 'div' && e.props.className === 'card' && e.props.style?.overflowWrap === 'anywhere');
  const cardText = cards.map(words).join('\n');
  assert.equal(cardText.match(/Mixture of experts:/g)?.length, 1);
  assert.equal(cardText.match(/MoE · 4 experts/g)?.length, 1);
  assert.doesNotMatch(cardText, /Dense/);
});

it('the picker filters models by architecture and shows badges', async (t) => {
  const real = globalThis.fetch;
  const list = {
    entries: [
      entry('DenseOne', { make: make('dense', 8_000_000_000, 8_000_000_000) }),
      entry('MoeOne', { make: make('mixture', 46_700_000_000, 12_900_000_000, 8, 2) }),
      entry('UnknownOne', { make: make('not_known') }),
      entry('NoMake', { make: null }),
    ],
    notes: [], choice: { status: 'none', pick: null, reasons: [], runners_up: [] }, pin: null, allow_paid: false,
  };
  globalThis.fetch = async (url) => (String(url) === '/api/model-picker' ? new Response(JSON.stringify(list)) : new Response('{}', { status: 404 }));
  const view = mount(ModelPicker, { sessionId: 'b', privacyClass: 'local_only' });
  t.after(() => {
    view.unmount();
    globalThis.fetch = real;
  });
  await view.settle();

  const cardNames = () =>
    elements(view.tree)
      .filter((e) => e.type === 'div' && e.props.className === 'card' && e.props.style?.overflowWrap === 'anywhere')
      .map((card) => words(find(card, (e) => e.type === 'strong')));

  assert.deepEqual(cardNames(), ['DenseOne', 'MoeOne', 'UnknownOne', 'NoMake']);
  const select = find(view.tree, (e) => e.type === 'select' && e.props['aria-label'] === 'Architecture');
  select.props.onChange({ target: { value: 'dense' } });
  await view.settle();
  assert.deepEqual(cardNames(), ['DenseOne']);

  find(view.tree, (e) => e.type === 'select' && e.props['aria-label'] === 'Architecture').props.onChange({ target: { value: 'mixture' } });
  await view.settle();
  assert.deepEqual(cardNames(), ['MoeOne']);
  assert.match(words(view.tree), /MoE · 2\/8 experts/);

  find(view.tree, (e) => e.type === 'select' && e.props['aria-label'] === 'Architecture').props.onChange({ target: { value: 'not_known' } });
  await view.settle();
  assert.deepEqual(cardNames(), ['UnknownOne', 'NoMake']);
  assert.match(words(view.tree), /Architecture: unknown/);

  find(view.tree, (e) => e.type === 'select' && e.props['aria-label'] === 'Architecture').props.onChange({ target: { value: '' } });
  await view.settle();
  assert.deepEqual(cardNames(), ['DenseOne', 'MoeOne', 'UnknownOne', 'NoMake']);
});
