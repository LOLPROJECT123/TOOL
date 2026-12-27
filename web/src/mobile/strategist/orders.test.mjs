// Every order of up to five of the steps below, against a stand-in gateway.
// A step that the page does not offer at that moment ends the order.
import assert from 'node:assert/strict';
import { it } from 'node:test';
import { elements, find, mount, words } from '../shell/testing/screenStand.mjs';
import { signedOut } from '../shell/reach.ts';

let looks = [];
globalThis.document.addEventListener = (type, run) => type === 'visibilitychange' && looks.push(run);
globalThis.window.setTimeout = () => 0;
globalThis.window.clearTimeout = () => {};
let clock = 0;
performance.now = () => clock;

const { default: StrategistScreen } = await import('./StrategistScreen.tsx');
const { forgetPresses } = await import('./presses.ts');

const MODEL = { provider: 'ollama', model_id: 's', name: 'Small', paid: false, running: true, not_for_chat: null, allowed_by_privacy: true };

/** One page and one gateway. `keeps`: a start whose answer is lost did arrive. */
function world(keeps) {
  const broken = [];
  let out = false;
  let page = null;
  let pending = null;
  let running = null; // the start id of the run the gateway has
  let asked = false; // while "Start another" is pressed
  const open = new Set(); // starts neither answered, refused, nor read by their id
  const json = (status, body) => new Response(JSON.stringify(body), { status });
  const view = (id) => ({
    run: id && { run_id: id, session_id: 's', state: 'running', why: '', result: null },
    steps: [],
    session: null,
    limits: { max_usd: 0.5, max_steps: 8 },
  });
  globalThis.fetch = async (url, init) => {
    const [path, query] = String(url).split('?');
    if (out) return json(401, {});
    if (path === '/api/model-picker') return json(200, { entries: [MODEL], privacy_class: 'local_only', allow_paid: false });
    if (path === '/api/model-picker/use') return json(200, JSON.parse(init.body));
    if (path === '/api/settings/local-only') return json(200, { enabled: false, airplane: false });
    if (init?.method === 'POST') {
      const id = JSON.parse(init.body).start_id;
      if (open.size && !asked) broken.push('a second start without a question');
      open.add(id);
      return new Promise((give, fail) => (pending = { id, give, fail }));
    }
    const named = query?.split('=')[1];
    if (!named) return json(200, view(running));
    if (named !== running) return json(200, view(null));
    open.delete(named);
    return json(200, view(named));
  };

  const settle = async () => {
    if (page) await page.settle();
    else for (let i = 0; i < 6; i += 1) await new Promise((r) => setImmediate(r));
  };
  const button = (label) =>
    page && elements(page.tree).find((e) => e.type === 'button' && words(e).trim() === label && !e.props.disabled);
  const enter = () => {
    looks = [];
    page = mount(StrategistScreen);
  };
  const look = () => {
    clock += 1000;
    looks.forEach((run) => run());
  };
  /** Fills the form, where it can be filled. */
  const fill = async () => {
    await settle();
    const by = (label) => find(page.tree, (e) => e.props['aria-label'] === label);
    by('Goal').props.onChange({ target: { value: 'a goal' } });
    await settle();
    by('Model').props.onChange({ target: { value: 'ollama\ns\n' } });
    await settle();
  };
  const take = () => {
    const given = pending;
    pending = null;
    return given;
  };

  /** Each does its step and says so, or says that it is not there to do. */
  const steps = {
    press: async () => {
      if (!page || out) return false;
      await fill();
      const start = button('Start');
      start?.props.onClick();
      return !!start;
    },
    'start another': async () => {
      const another = button('Start another');
      if (!another) return false;
      asked = true;
      another.props.onClick();
      await settle();
      asked = false;
      return true;
    },
    leave: () => {
      if (!page) return false;
      page.unmount();
      page = null;
      return true;
    },
    'come back': () => !page && (enter(), true),
    answer: () => {
      const p = take();
      if (!p) return false;
      // One run at a time: a second one is refused.
      if (running) {
        open.delete(p.id);
        p.give(json(409, { error: 'A run is already going.' }));
      } else {
        running = p.id;
        open.delete(p.id);
        p.give(json(202, { run_id: p.id, state: 'running' }));
      }
      return true;
    },
    refusal: () => {
      const p = take();
      if (!p) return false;
      open.delete(p.id);
      p.give(json(409, { error: 'Refused.' }));
      return true;
    },
    'lost answer': () => {
      const p = take();
      if (!p) return false;
      if (keeps && !running) running = p.id;
      p.fail(new TypeError('gone'));
      return true;
    },
    'sign out': () => {
      if (out) return false;
      out = true;
      signedOut();
      return true;
    },
    'sign in': () => {
      if (!out) return false;
      out = false;
      if (page) look();
      return true;
    },
  };

  const shown = (after) => {
    if (running && page && !out && !button('Stop')) broken.push(`a run goes and Stop is not shown after ${after}`);
  };

  return {
    steps,
    async run(order) {
      forgetPresses();
      enter();
      await settle();
      let done = 0;
      for (const step of order) {
        if (!(await steps[step]())) break;
        await settle();
        shown(step);
        done += 1;
      }
      // The end of an order: the page is open, signed in and read.
      out = false;
      if (!page) enter();
      await settle();
      look();
      await settle();
      shown('the end');
      take()?.give(json(409, { error: 'Refused.' }));
      await settle();
      page.unmount();
      return { broken, done };
    },
  };
}

for (const keeps of [true, false]) {
  it(`never starts twice without a question, and shows a run that goes (a lost start ${keeps ? 'arrived' : 'did not arrive'})`, async () => {
    const names = Object.keys(world(keeps).steps);
    let ran = 0;
    // Longer orders are built only on those whose every step could be done.
    const walk = async (order) => {
      for (const name of names) {
        const next = [...order, name];
        const { broken, done } = await world(keeps).run(next);
        assert.deepEqual(broken, [], next.join(', '));
        if (done < next.length) continue;
        ran += 1;
        if (next.length < 5) await walk(next);
      }
    };
    await walk([]);
    assert.ok(ran > 300, `only ${ran} orders`);
  });
}
