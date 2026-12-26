// The stored balance beside a paid model: the real model picker against a
// stand-in gateway that counts every request.

import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { describe, it } from 'node:test';
import { find, mount, words } from '../mobile/shell/testing/screenStand.mjs';

registerHooks({
  resolve(specifier, context, next) {
    if (specifier !== 'react') return next(specifier, context);
    const code = 'export const createElement = (type, props) => ({ type, props: props ?? {} }); const r = globalThis.standInReact; export default r; export const { useState, useRef, useEffect, useCallback, useMemo, useSyncExternalStore, useId } = r; export const useLayoutEffect = r.useEffect;';
    return { url: `data:text/javascript,${encodeURIComponent(code)}`, shortCircuit: true };
  },
});
Object.assign(globalThis.window, { setInterval: () => 0, clearInterval: () => {} });
const { ModelPicker } = await import('./ModelPicker.tsx');

const unknown = { value: null, source: 'unknown' };
const entry = (name, more) => ({
  provider: name, model_id: name, name, endpoint: null, aka: [], group: more.paid ? 'api' : 'device', device: 'Somewhere',
  disk_gb: unknown, quant: unknown, declared_ctx: unknown, loaded_ctx: unknown, loaded: unknown, licence: unknown,
  tok_per_sec: unknown, capabilities: unknown, memory_gb: unknown, fit: { badge: 'unknown', reason: '', sum: null },
  file_check: null, running: true, not_for_chat: null, split_unknown: false, price: null, allowed_by_privacy: true,
  refusals_removed: null, suggested_ctx: null, context_short: null, ...more,
});
const amount = (value, label = 'balance', unit = 'USD') => ({ label, kind: 'exact', value, unit });
const answer = (amounts, more) => ({ amounts, measured_at: new Date(Date.now() - 3 * 3600e3).toISOString(), age_seconds: 3 * 3600, old: false, ...more });

/** The words the picker shows for one paid or local entry, and what it asked. */
async function shown(t, more) {
  const real = globalThis.fetch;
  const asked = [];
  const list = { entries: [entry('Model', more)], notes: [], choice: { status: 'none', pick: null, reasons: [], runners_up: [] }, pin: null, allow_paid: false };
  globalThis.fetch = async (url) => {
    asked.push(String(url));
    return String(url) === '/api/model-picker' ? new Response(JSON.stringify(list)) : new Response('{}', { status: 404 });
  };
  const view = mount(ModelPicker, { sessionId: 'a', privacyClass: 'api_ok' });
  t.after(() => {
    view.unmount();
    globalThis.fetch = real;
  });
  await view.settle();
  return { view, asked, text: () => words(view.tree) };
}

describe('the stored balance beside a paid model', () => {
  for (const [what, balance, line] of [
    ['one amount', answer([amount('4.20')]), 'Balance: 4.20 USD. Checked 3 hours ago when read.'],
    ['a zero', answer([amount('0')]), 'Balance: 0 USD. Checked 3 hours ago when read.'],
    [
      'several amounts',
      answer([amount('1.5', 'account credits left'), { label: 'granted', kind: 'unknown', unit: 'USD', reason: 'Not given.' }]),
      'Balance: account credits left: 1.5 USD; granted: unknown (Not given). Checked 3 hours ago when read.',
    ],
    ['nothing stored', null, 'Balance: unknown.'],
    ['a gateway that says nothing', undefined, 'Balance: unknown.'],
    [
      'an amount the owner typed',
      { entered: { amount: 10, currency: 'USD', date: '2026-05-01' } },
      'Balance: $10.00, entered by you on 2026-05-01. Spending since then is not taken off.',
    ],
  ]) {
    it(`says ${what}`, async (t) => {
      const { text } = await shown(t, { paid: true, balance });
      assert.ok(text().includes(line), text());
    });
  }

  it('says that an old answer is old', async (t) => {
    const { text } = await shown(t, { paid: true, balance: answer([amount('4.20')], { old: true }) });
    assert.match(text(), /Balance: 4\.20 USD\. Old answer from .*Checked 3 hours ago when read\./);
  });

  it('says nothing about a local model', async (t) => {
    const { text } = await shown(t, { paid: false });
    assert.doesNotMatch(text(), /Balance/);
  });

  it('asks no provider when the picker opens or refreshes', async (t) => {
    const stand = await shown(t, { paid: true, balance: null });
    find(stand.view.tree, (e) => e.type === 'button' && words(e) === 'Refresh').props.onClick();
    await stand.view.settle();
    assert.ok(stand.asked.filter((u) => u === '/api/model-picker').length >= 2);
    assert.deepEqual(stand.asked.filter((u) => !u.startsWith('/api/model-picker')), []);
  });
});
