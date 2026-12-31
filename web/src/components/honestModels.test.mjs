// The model and audit pages say only what the gateway can stand behind.

import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { answer, elements, gateway, mount, words } from '../mobile/shell/testing/screenStand.mjs';

// The components also import React itself, which the stand-in does not give.
const react = 'export default {}; export const { useState, useRef, useEffect, useCallback, useSyncExternalStore } = globalThis.standInReact;';
registerHooks({
  resolve: (specifier, context, next) =>
    specifier === 'react' ? { url: `data:text/javascript,${encodeURIComponent(react)}`, shortCircuit: true } : next(specifier, context),
});

const { PackagesAndAuditView } = await import('./Phases4to9Views.tsx');
const { PricingAndEnginePanel } = await import('./PricingAndEnginePanel.tsx');

const audit = (passed, ...statuses) => ({
  passed,
  checks: statuses.map((status, i) => ({ check: `check ${i}`, status, detail: '' })),
});
const badges = (tree) => elements(tree).filter((e) => /^badge /.test(e.props.className ?? '')).map(words);

async function auditScreen(reply) {
  gateway({ 'GET /api/hardening/audit': () => reply });
  return mount(PackagesAndAuditView).settle();
}

test('all checks passed is said when every row passed and so did the total', async () => {
  const tree = await auditScreen(audit(true, 'passed', 'passed'));
  assert.deepEqual(badges(tree), ['ALL CHECKS PASSED', 'PASS', 'PASS']);
});

test('a total that says passed is not taken over a row that was not checked, or over no rows', async () => {
  const unchecked = await auditScreen(audit(true, 'passed', 'not_checked'));
  assert.deepEqual(badges(unchecked), ['NOT ALL CHECKED', 'PASS', 'Not checked']);
  const empty = await auditScreen(audit(true));
  assert.deepEqual(badges(empty), ['NOT ALL CHECKED']);
});

test('a row shows what the gateway said about it', async () => {
  const tree = await auditScreen({ passed: false, checks: [{ check: 'x', status: 'not_checked', detail: 'This audit does not test it.' }] });
  assert.match(words(tree), /This audit does not test it\./);
});

test('a row that was not checked is not shown as passed, and neither is the total', async () => {
  const tree = await auditScreen(audit(false, 'passed', 'not_checked'));
  assert.deepEqual(badges(tree), ['NOT ALL CHECKED', 'PASS', 'Not checked']);
});

test('a total that says not passed is not overruled by rows that all passed', async () => {
  const tree = await auditScreen(audit(false, 'passed', 'passed'));
  assert.deepEqual(badges(tree), ['NOT ALL CHECKED', 'PASS', 'PASS']);
});

test('a failed row is said to have failed', async () => {
  const tree = await auditScreen(audit(false, 'failed', 'not_checked'));
  assert.deepEqual(badges(tree), ['A CHECK FAILED', 'FAIL', 'Not checked']);
});

test('a row the page does not understand is not shown as passed', async () => {
  const tree = await auditScreen(audit(false, undefined));
  assert.deepEqual(badges(tree), ['NOT ALL CHECKED', 'Not checked']);
});

test('an audit that cannot be loaded is said so', async () => {
  const tree = await auditScreen(answer(500, {}));
  assert.match(words(tree), /The security audit could not be loaded\./);
  assert.deepEqual(badges(tree), ['NOT ALL CHECKED']);
});

// This card, and this sentence, change when model downloads get their page.
test('the pricing page says there is no list of models to download', async () => {
  gateway({
    'GET /api/pricing/catalog?limit=40&q=': () => ({ total_models: 0, models: [] }),
    'GET /api/usage/budgets': () => ({ budgets: [] }),
  });
  const tree = await mount(PricingAndEnginePanel).settle();
  assert.match(
    words(tree),
    /TOOL does not have a list of models to download yet\. Models TOOL found on this computer are in the model picker\./,
  );
});

/** Every file under `folder`, without the tests. */
function sources(folder) {
  return readdirSync(folder, { recursive: true, withFileTypes: true })
    .filter((f) => f.isFile() && /\.(tsx?|jsx?|mjs|html|json)$/.test(f.name) && !f.name.includes('.test.'))
    .map((f) => `${f.parentPath}/${f.name}`);
}

async function priceList(catalog) {
  gateway({
    'GET /api/pricing/catalog?limit=40&q=': () => ({ total_models: 1, models: [], ...catalog }),
    'GET /api/usage/budgets': () => ({ budgets: [] }),
  });
  return words(await mount(PricingAndEnginePanel).settle());
}

test('the price list says where its prices come from', async () => {
  const builtIn = await priceList({ source: 'builtin_official_offline', last_synced_at: null });
  assert.match(builtIn, /Price list \(1 models\)Prices built into TOOL\./);
  const synced = await priceList({ source: 'openrouter_live_catalog', last_synced_at: '2026-12-24T10:00:00Z' });
  assert.match(synced, /Updated from OpenRouter on 2026-12-24\. Entries it does not list are built into TOOL\./);
  assert.match(await priceList({}), /Where these prices come from is not known\./);
});

test('a price list that could not be read has no count', async () => {
  gateway({
    'GET /api/pricing/catalog?limit=40&q=': () => answer(500, {}),
    'GET /api/usage/budgets': () => ({ budgets: [] }),
  });
  const text = words(await mount(PricingAndEnginePanel).settle());
  assert.match(text, /Price listThe price list is not loaded\./);
  assert.doesNotMatch(text, /\d+ models/);
});

test('a price update that failed is said so, and one that worked is not', async () => {
  for (const [reply, failed] of [[() => answer(502, { error: 'x' }), true], [() => ({ status: 'synced' }), false]]) {
    gateway({
      'GET /api/pricing/catalog?limit=40&q=': () => ({ total_models: 1, models: [] }),
      'GET /api/usage/budgets': () => ({ budgets: [] }),
      'POST /api/pricing/sync': reply,
    });
    const screen = mount(PricingAndEnginePanel);
    const before = await screen.settle();
    elements(before).find((e) => e.type === 'button' && words(e) === 'Sync Live Rates').props.onClick();
    assert.equal(/Prices could not be updated\./.test(words(await screen.settle())), failed);
  }
});

test('a price update a privacy setting refused gives the reason in a status line', async () => {
  const why = 'Blocked by Airplane Mode, so prices were not fetched. Turn it off in Settings → Airplane Mode to fetch them.';
  gateway({
    'GET /api/pricing/catalog?limit=40&q=': () => ({ total_models: 1, models: [] }),
    'GET /api/usage/budgets': () => ({ budgets: [] }),
    'POST /api/pricing/sync': () => answer(403, { error: why }),
  });
  const screen = mount(PricingAndEnginePanel);
  elements(await screen.settle()).find((e) => e.type === 'button' && words(e) === 'Sync Live Rates').props.onClick();
  const tree = await screen.settle();
  assert.ok(elements(tree).some((e) => e.props?.role === 'status' && words(e) === why));
});

test('no page or script names a removed route, list or table', () => {
  const at = (path) => fileURLToPath(new URL(path, import.meta.url));
  const files = [...sources(at('../')), ...sources(at('../../public')), at('../../index.html')];
  assert.ok(files.length > 30, `only ${files.length} files were read`);
  const gone = [
    /catalog\/v2/,
    /\/autotune/,
    /api\/packages/,
    /inference\/spec-pairs/,
    /active_optimizations_count/,
    /active (harness )?engine optimizations/i,
    /Platform Parity Matrix/i,
    /platform_matrix/,
    /Recommended Local Models/i,
    /Performance [Pp]rofiles?\b/,
    /Pluggable Agent Runtime/i,
    /Universal local inference routing/i,
    /auto-probed/,
    /Live Global Model Pricing Catalog/i,
    /Packages & Audit/i,
    /zero swap thrash/i,
    /First-Launch Auto-Configuration/i,
  ];
  for (const file of files) {
    const text = readFileSync(file, 'utf8');
    for (const name of gone) assert.ok(!name.test(text), `${file} still has ${name}`);
  }
});
