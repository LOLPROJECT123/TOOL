// "Measure this model": what the page shows and what it sends.

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { answer, button, elements, gateway, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { EngineMeasurePanel } = await import('./EngineMeasurePanel.tsx');
const { change, rowText, settingsText, NOT_CONFIRMED_START } =await import('./engineMeasure.ts');

const row = (more) => ({
  key: 'long_write', label: 'Long prompt: writing speed', unit: 'tok_per_sec', median: 102, min: 100, max: 104, runs: 3,
  ...more,
});
const figures = (rows) => ({
  rows, long_tokens: 1000, long_tokens_estimated: false, shortened: false, long_skipped: null, disturbed: false,
  could_tell: true,
});
const result = (more = {}) => ({
  id: 'r1', created_at: '2026-01-01T10:00:00Z', state: 'done', note: null, model_id: 'm1', model_name: 'tiny.gguf',
  model_sha256: 'abc', changed: [], verdicts: [],
  sides: [{ side: 'A', settings: { parallel: null }, figures: figures([row()]), current: true, other: null }],
  ...more,
});
const comparison = () =>
  result({
    changed: ['Parallel slots: 1 → 2'],
    verdicts: [{ key: 'long_write', text: 'Long prompt: writing speed: No clear difference.' }],
    sides: [
      { side: 'A', settings: {}, figures: figures([row()]), current: true, other: null },
      { side: 'B', settings: { parallel: 2 }, figures: figures([row()]), current: false, other: 'Measured with other settings.' },
    ],
  });
const view = (more = {}) => ({ running: null, server: { model_name: 'tiny.gguf', sha256: 'abc' }, results: [], ...more });

const screen = async (routes) => {
  gateway(routes);
  const s = mount(EngineMeasurePanel);
  return { s, tree: await s.settle() };
};

test('a figure that is not reported reads unknown, never 0', async () => {
  assert.equal(rowText(row({ median: null, min: null, max: null, runs: 0 })), 'unknown');
  const few = row({ median: null, min: null, max: null, runs: 0, note: 'too few tokens were read to give a speed' });
  assert.equal(rowText(few), 'unknown: too few tokens were read to give a speed');
  assert.equal(rowText(row({ median: 0, min: 0, max: 0, unit: 'tokens' })), '0 tokens (0 to 0, 3 runs)');
  const missing = result({
    sides: [{ side: 'A', settings: {}, figures: figures([row({ median: null, min: null, max: null, runs: 0 })]), current: true, other: null }],
  });
  const { s, tree } = await screen({ 'GET /api/engine-measure': () => view({ results: [missing] }) });
  assert.ok(words(tree).includes('Long prompt: writing speedunknown'), words(tree));
  s.unmount();
});

test('exactly one setting with a usable value can be compared', () => {
  assert.deepEqual(change('parallel', '2'), { parallel: 2 });
  assert.deepEqual(change('gpu_layers', '0'), { gpu_layers: 0 });
  assert.deepEqual(change('flash_attention', 'on'), { flash_attention: 'on' });
  for (const [key, value] of [['parallel', ''], ['parallel', '99'], ['parallel', '1.5'], ['flash_attention', 'x'], ['other', '1']]) {
    assert.equal(change(key, value), null, `${key}=${value}`);
  }
});

test('a comparison is only sent after the restarts are confirmed', async () => {
  const sent = [];
  gateway({ 'GET /api/engine-measure': () => view(), 'POST /api/engine-measure': () => ({}) });
  const real = globalThis.fetch;
  globalThis.fetch = (input, init) => {
    if (init?.method === 'POST') sent.push(JSON.parse(init.body));
    return real(input, init);
  };
  const s = mount(EngineMeasurePanel);
  let tree = await s.settle();
  const input = elements(tree).find((e) => e.props.type === 'number');
  input.props.onChange({ target: { value: '8192' } });
  tree = await s.settle();
  button(tree, 'Compare').props.onClick();
  tree = await s.settle();
  assert.ok(words(tree).includes('The server restarts twice, and replies that are being written end.'));
  assert.equal(sent.length, 0);
  button(tree, 'Restart and compare').props.onClick();
  await s.settle();
  assert.deepEqual(sent, [{ sha256: 'abc', change: { context: 8192 }, confirm_restart: true }]);
  s.unmount();
});

test('a lost answer says it could not be confirmed', async () => {
  const { s, tree } = await screen({
    'GET /api/engine-measure': () => view(),
    'POST /api/engine-measure': () => Promise.reject(new TypeError('network')),
  });
  button(tree, 'Measure').props.onClick();
  assert.ok(words(await s.settle()).includes(NOT_CONFIRMED_START));
  s.unmount();
});

test('a refusal is shown in the gateway’s words', async () => {
  const { s, tree } = await screen({
    'GET /api/engine-measure': () => view(),
    'POST /api/engine-measure': () => answer(409, { error: 'A measurement is already running.' }),
  });
  button(tree, 'Measure').props.onClick();
  assert.ok(words(await s.settle()).includes('A measurement is already running.'));
  s.unmount();
});

test('closing the page does not stop a measurement', async () => {
  const calls = [];
  gateway({ 'GET /api/engine-measure': () => view({ running: { id: 'r1', step: 'round 1 of 3', cancelling: false } }) });
  const real = globalThis.fetch;
  globalThis.fetch = (input, init) => {
    calls.push(`${init?.method ?? 'GET'} ${input}`);
    return real(input, init);
  };
  const s = mount(EngineMeasurePanel);
  const tree = await s.settle();
  assert.ok(button(tree, 'Cancel'));
  s.unmount();
  await new Promise((r) => setTimeout(r, 20));
  assert.deepEqual([...new Set(calls)], ['GET /api/engine-measure']);
});

test('Use B saves B’s settings with the file’s hash, and only when pressed', async () => {
  const saved = [];
  gateway({
    'GET /api/engine-measure': () => view({ results: [comparison()] }),
    'PUT /api/engine-host/settings/m1': () => ({}),
  });
  const real = globalThis.fetch;
  globalThis.fetch = (input, init) => {
    if (init?.method === 'PUT') saved.push(JSON.parse(init.body));
    return real(input, init);
  };
  const s = mount(EngineMeasurePanel);
  let tree = await s.settle();
  assert.ok(words(tree).includes('Measured with other settings.'));
  assert.ok(words(tree).includes('No clear difference.'));
  assert.ok(words(tree).includes('replaces the saved ones'), words(tree));
  assert.ok(words(tree).includes('Parallel slots: 2') && words(tree).includes('GPU layers: not set'), words(tree));
  assert.equal(saved.length, 0);
  button(tree, 'Use B').props.onClick();
  tree = await s.settle();
  assert.deepEqual(saved, [{ sha256: 'abc', settings: { parallel: 2 } }]);
  assert.ok(words(tree).includes('saved for tiny.gguf'));
  s.unmount();
});

test('the settings Use B saves include the sampling ones', () => {
  const words = settingsText({ context: 8192, top_k: 40, top_p: 0.9, min_p: 0, repeat_penalty: 1.1 });
  for (const said of ['Top-k: 40', 'Top-p: 0.9', 'Min-p: 0', 'Repeat penalty: 1.1']) {
    assert.ok(words.includes(said), words);
  }
  assert.ok(settingsText({}).includes('Top-k: not set'));
});

test('the end of a measurement is said in the status line, with how it ended', async () => {
  for (const [state, said] of [['done', 'Done'], ['failed', 'Failed'], ['cancelled', 'Cancelled']]) {
    let now = view({ running: { id: 'r1', step: 'round 1 of 3', cancelling: false } });
    gateway({ 'GET /api/engine-measure': () => now, 'POST /api/engine-measure/cancel': () => ({}) });
    const s = mount(EngineMeasurePanel);
    let tree = await s.settle();
    assert.ok(!words(tree).includes('The measurement ended'));
    now = view({ results: [result({ state })] });
    button(tree, 'Cancel').props.onClick();
    tree = await s.settle();
    const status = elements(tree).filter((e) => e.props.role === 'status').map(words).join(' ');
    assert.ok(status.includes(`The measurement ended: ${said}.`), status);
    s.unmount();
  }
});

test('the confirmation takes the focus, and it returns to a place that stays', async () => {
  const focused = [];
  const at = (name) => ({ focus: () => focused.push(name) });
  const { s, tree: first } = await screen({
    'GET /api/engine-measure': () => view({ results: [result()] }),
    'DELETE /api/engine-measure/r1': () => ({}),
  });
  elements(first).find((e) => e.type === 'h3').props.ref.current = at('heading');
  elements(first).find((e) => e.props.type === 'number').props.onChange({ target: { value: '8192' } });
  let tree = await s.settle();
  button(tree, 'Compare').props.ref.current = at('compare');
  button(tree, 'Compare').props.onClick();
  tree = await s.settle();
  const confirmation = elements(tree).find((e) => e.props['aria-label'] === 'Confirm the restart');
  const describes = elements(tree).find((e) => e.props.id === confirmation.props['aria-describedby']);
  assert.ok(words(describes).includes('replies that are being written end'), words(describes));
  confirmation.props.ref(at('confirmation'));
  button(tree, 'Not now').props.onClick();
  tree = await s.settle();
  button(tree, 'Remove').props.onClick();
  await s.settle();
  assert.deepEqual(focused, ['confirmation', 'compare', 'heading']);
  s.unmount();
});

test('after Measure and Use B the focus is on the heading, not lost with the button', async () => {
  for (const name of ['Measure', 'Use B']) {
    const focused = [];
    const { s, tree } = await screen({
      'GET /api/engine-measure': () => view({ results: [comparison()] }),
      'POST /api/engine-measure': () => ({}),
      'PUT /api/engine-host/settings/m1': () => ({}),
    });
    elements(tree).find((e) => e.type === 'h3').props.ref.current = { focus: () => focused.push(name) };
    button(tree, name).props.onClick();
    await s.settle();
    assert.deepEqual(focused, [name]);
    s.unmount();
  }
});

test('a server left without the old settings reads as an error, with the figure notes', async () => {
  const left = result({
    state: 'not_restored', note: 'TOOL could not go back to your old settings.',
    sides: [{ side: 'A', settings: {}, figures: figures([row({ note: 'Mostly from the cache.' })]), current: null, other: null }],
  });
  const { s, tree } = await screen({ 'GET /api/engine-measure': () => view({ results: [left] }) });
  const errors = elements(tree).filter((e) => e.props.className === 'em-error').map(words).join(' ');
  assert.ok(errors.includes('Old settings not restored') && errors.includes('could not go back'), errors);
  assert.ok(words(tree).includes('Mostly from the cache.'));
  s.unmount();
});

test('several at once is off until ticked, and then asked for', async () => {
  const sent = [];
  gateway({ 'GET /api/engine-measure': () => view(), 'POST /api/engine-measure': () => ({}) });
  const real = globalThis.fetch;
  globalThis.fetch = (input, init) => {
    if (init?.method === 'POST') sent.push(JSON.parse(init.body));
    return real(input, init);
  };
  const s = mount(EngineMeasurePanel);
  let tree = await s.settle();
  const box = () => elements(tree).find((e) => e.props.type === 'checkbox');
  assert.equal(box().props.checked, false);
  button(tree, 'Measure').props.onClick();
  tree = await s.settle();
  box().props.onChange({ target: { checked: true } });
  tree = await s.settle();
  button(tree, 'Measure').props.onClick();
  await s.settle();
  assert.deepEqual(sent, [{ sha256: 'abc' }, { sha256: 'abc', together: true }]);
  s.unmount();
});

test('each level says what a request got, and unknown is never 0', async () => {
  const level = (more) => ({
    level: 2, speed_median: 91, speed_min: 90, speed_max: 92, speeds: 6, time_median: 500, time_max: 700, times: 6,
    too_few: false, overlapped: true, disturbed: false, could_tell: true, failed: null, ...more,
  });
  const noSpeed = { speed_median: null, speed_min: null, speed_max: null, speeds: 0 };
  const shown = async (together) => {
    const with_ = result({
      sides: [{ side: 'A', settings: {}, figures: { ...figures([row()]), together }, current: true, other: null }],
    });
    const { s, tree } = await screen({ 'GET /api/engine-measure': () => view({ results: [with_] }) });
    const text = words(tree);
    s.unmount();
    return text;
  };
  assert.ok((await shown(undefined)).includes('Several requests at once: not measured.'));
  assert.ok((await shown({ not_run: 'Not run: the server has 1 slot.', levels: [] })).includes('Not run: the server has 1 slot.'));
  const text = await shown({ not_run: null, levels: [level()] });
  assert.ok(text.includes('2 at once') && text.includes('91 tokens/s (slowest 90, fastest 92; 6 values)'), text);
  assert.ok(text.includes('500 ms (longest 700; 6 values)'), text);
  assert.ok(!text.includes('Not all') && !text.includes('Something else'), text);
  const few = await shown({ not_run: null, levels: [level({ ...noSpeed, too_few: true })] });
  assert.ok(few.includes('unknown: too few tokens were written to give a speed') && !few.includes('0 tokens/s'), few);
  const odd = await shown({ not_run: null, levels: [level({ overlapped: false, disturbed: true })] });
  assert.ok(odd.includes('requests were seen being answered at the same time') && odd.includes('Something else used'), odd);
  const failed = await shown({ not_run: null, levels: [level({ ...noSpeed, failed: 'The server did not answer.' })] });
  assert.ok(failed.includes('The server did not answer.') && !failed.includes('Writing speed per request'), failed);
});

test('every control is a native one, and the panel wraps at 320 px', async () => {
  const { s, tree } = await screen({ 'GET /api/engine-measure': () => view({ results: [comparison()] }) });
  const pressed = elements(tree).filter((e) => e.props.onClick || e.props.onChange);
  assert.ok(pressed.length > 4);
  for (const e of pressed) assert.ok(['button', 'select', 'input'].includes(e.type), String(e.type));
  const css = readFileSync(fileURLToPath(new URL('./EngineMeasurePanel.css', import.meta.url)), 'utf8');
  assert.ok(css.includes('flex-wrap: wrap') && css.includes('overflow-wrap: anywhere'));
  // No width fixed in pixels.
  assert.ok(!/(^|\s)(min-)?width:\s*\d+px/m.test(css));
  s.unmount();
});
