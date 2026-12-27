// Dense or mixture of experts in the model picker: the words, and the picker
// showing them.

import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { describe, it } from 'node:test';
import { mount, words } from '../mobile/shell/testing/screenStand.mjs';
import { makeWords } from './modelMake.ts';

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
    // A mixture without its number of experts says no more than that.
    assert.equal(makeWords(make('mixture', 500, 100)), 'Dense or mixture of experts: not known.');
  });

  it('says nothing where the gateway gives nothing', () => {
    assert.equal(makeWords(null), null);
    assert.equal(makeWords(undefined), null);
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
  const text = words(view.tree);
  assert.equal(text.match(/Mixture of experts:/g)?.length, 1);
  assert.doesNotMatch(text, /Dense/);
});
