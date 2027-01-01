// A hand-off that the gateway runs by itself, on the real bots panel.

import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import test from 'node:test';
import { elements, find, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

// The component also imports React itself, which the stand-in does not give.
const react = 'export default {}; export const { useState, useRef, useEffect } = globalThis.standInReact;';
const trap = 'export const useFocusTrap = () => {};';
registerHooks({
  resolve: (specifier, context, next) => {
    const stand = specifier === 'react' ? react : specifier === '../i18n/a11y' ? trap : null;
    return stand ? { url: `data:text/javascript,${encodeURIComponent(stand)}`, shortCircuit: true } : next(specifier, context);
  },
});

const { AgentHubView } = await import('./AgentHubView.tsx');
const { CLOSING_NOTE, STOP_ASKED, WATCH_LOST, keepReading } = await import('./botHandoff.ts');
const { BOT_STOP_FAILED } = await import('../stops.ts');

const json = (status, body) => new Response(JSON.stringify(body), { status });
const bot = (id, name) => ({ id, name, job: 'Helps', provider: 'ollama', model: 'qwen3', status: 'idle' });
const running = { id: 'a'.repeat(32), from_bot_id: 'superbot', from_name: 'Alpha', to_bot_id: 'b2', to_name: 'Beta' };
const said = (id, content) => ({ id, sender: 'bot', sender_label: 'Beta', content });

/** A gateway with one hand-off, which runs until `gate.end(line)`. */
function gateway(stop = () => json(200, { state: 'stopped' })) {
  const gate = { posts: [], stops: [], reads: 0, running: [], lines: [], broken: false, slow: null };
  gate.end = (line) => {
    gate.running = [];
    gate.lines.push(said('end', line));
  };
  globalThis.fetch = async (url, init) => {
    if (url === '/api/model-picker') return json(200, { entries: [] });
    if (url.startsWith('/api/stops/')) {
      gate.stops.push(url);
      return stop(gate);
    }
    if (init?.method === 'POST') {
      gate.posts.push({ url, body: JSON.parse(init.body), headers: init.headers });
      gate.running = [running];
      return json(202, { id: running.id });
    }
    if (url === '/api/bots') return json(200, { bots: [bot('superbot', 'Alpha'), bot('b2', 'Beta')] });
    if (url.endsWith('/messages')) {
      gate.reads += 1;
      await gate.slow?.promise;
      if (gate.broken) return json(500, {});
      return json(200, { messages: gate.lines, handoffs: gate.running });
    }
    return json(200, {});
  };
  return gate;
}

const shown = (view) => elements(view.tree).filter((e) => e.props.content !== undefined).map((e) => e.props.content);
const stopButton = (view) => find(view.tree, (e) => e.props['aria-label'] === 'Stop the hand-off to Beta');
const working = (view) => words(view.tree).includes('Beta is working on it');

async function handedOff(t, gate) {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const view = mount(AgentHubView);
  await view.settle();
  find(view.tree, (e) => e.type === 'button' && 'disabled' in e.props && words(e).includes('Beta')).props.onClick();
  await view.settle();
  const tick = async () => {
    t.mock.timers.tick(2000);
    await view.settle();
  };
  return { view, tick };
}

test('a hand-off is asked for in the background and shows working until its end is read', async (t) => {
  const gate = gateway();
  const { view, tick } = await handedOff(t, gate);
  assert.equal(gate.posts[0].body.background, true);
  assert.equal(gate.posts[0].headers['x-run-id'], undefined);
  assert.ok(working(view) && words(view.tree).includes(CLOSING_NOTE), words(view.tree));
  await tick();
  assert.ok(working(view));
  gate.end('Beta finished and reported back');
  await tick();
  assert.ok(!working(view), words(view.tree));
  assert.deepEqual(shown(view), ['Beta finished and reported back']);
  const after = gate.reads;
  await tick();
  assert.equal(gate.reads, after, 'nothing is read once it has ended');
  view.unmount();
});

test('a read that fails is said and does not end the hand-off', async (t) => {
  const gate = gateway();
  const { view, tick } = await handedOff(t, gate);
  gate.broken = true;
  await tick();
  assert.ok(working(view) && words(view.tree).includes(WATCH_LOST), words(view.tree));
  gate.broken = false;
  await tick();
  assert.ok(working(view) && !words(view.tree).includes(WATCH_LOST));
  view.unmount();
});

test('reading ends with the panel', async (t) => {
  const gate = gateway();
  const { view, tick } = await handedOff(t, gate);
  view.unmount();
  const after = gate.reads;
  await tick();
  assert.equal(gate.reads, after);
});

for (const [how, stop, then] of [
  ['stopped', (gate) => (gate.end('was stopped'), json(200, { state: 'stopped' })), null],
  ['not yet ended', () => json(200, { state: 'stopping' }), STOP_ASKED],
  ['lost', () => json(500, {}), BOT_STOP_FAILED],
]) {
  test(`Stop on a running hand-off, ${how}`, async (t) => {
    const gate = gateway(stop);
    const { view } = await handedOff(t, gate);
    stopButton(view).props.onClick();
    await view.settle();
    assert.deepEqual(gate.stops, [`/api/stops/${running.id}`]);
    assert.equal(working(view), then !== null, words(view.tree));
    if (then) assert.ok(words(view.tree).includes(then), words(view.tree));
    else assert.deepEqual(shown(view), ['was stopped']);
    view.unmount();
  });
}

for (const [answer, note, stays] of [
  [() => json(200, { state: 'stopping' }), STOP_ASKED, false],
  [() => json(500, {}), BOT_STOP_FAILED, true],
]) {
  test(`once the hand-off has ended, ${stays ? 'a lost Stop answer is still said' : '"could not confirm yet" goes'}`, async (t) => {
    const gate = gateway(answer);
    const { view, tick } = await handedOff(t, gate);
    stopButton(view).props.onClick();
    await view.settle();
    await tick();
    assert.ok(words(view.tree).includes(note), 'still running, still said');
    gate.end('was stopped');
    await tick();
    assert.ok(!working(view));
    assert.equal(words(view.tree).includes(note), stays, words(view.tree));
    view.unmount();
  });
}

test('a slow read is not joined by another', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const slow = held();
  let reads = 0;
  const end = keepReading(async () => {
    reads += 1;
    await slow.promise;
  });
  const passed = async () => {
    t.mock.timers.tick(10000);
    await new Promise((r) => setImmediate(r));
  };
  await passed();
  await passed();
  assert.equal(reads, 1);
  slow.give();
  await new Promise((r) => setImmediate(r));
  await passed();
  assert.equal(reads, 2);
  end();
});
