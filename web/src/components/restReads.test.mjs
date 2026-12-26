// The outbox, the board, pull request feedback, earlier runs and a voice save:
// a read or answer that was lost is not an empty list or a plain failure.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { answer, button, elements, find, gateway, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

globalThis.window.setInterval = () => 0;
globalThis.window.clearInterval = () => {};

const { BlackboardAndOfflineView } = await import('./Phases4to9Views.tsx');
const { PrFeedbackPanel } = await import('./PrFeedbackPanel.tsx');
const { EvalArenaPanel } = await import('./EvalArenaPanel.tsx');
const { default: VoiceScreen } = await import('../mobile/voice/VoiceScreen.tsx');
const { VoiceSettingsPanel } = await import('./VoiceSettingsPanel.tsx');
const { Messages } = await import('../mobile/home/Messages.tsx');

const lost = () => Promise.reject(new TypeError('lost'));

describe('the phone messages', () => {
  it('say they are being read, and not while a reply is', async () => {
    for (const [chat, said] of [[{ linesReading: true }, true], [{ linesReading: false }, false], [{ linesReading: true, sending: true }, false]]) {
      const screen = mount(Messages, { chat: { events: [], streamingText: null, metrics: null, sending: false, ...chat } });
      assert.equal(/Reading…/.test(words(await screen.settle())), said);
      screen.unmount();
    }
  });
});

describe('the board and the outbox', () => {
  it('that were not read are not empty, and can be read again', async () => {
    gateway({
      'GET /api/blackboard': (n) => (n === 0 ? lost() : [{ content: 'On the board', history: [] }]),
      'GET /api/offline/outbox': (n) => (n === 0 ? answer(500, {}) : { outbox: [] }),
    });
    const screen = mount(BlackboardAndOfflineView);
    let tree = await screen.settle();
    assert.match(words(tree), /What is on the board is not known\./);
    assert.match(words(tree), /What is in the outbox is not known\./);
    assert.doesNotMatch(words(tree), /Outbox empty/);
    for (const e of elements(tree).filter((e) => e.type === 'button' && words(e) === 'Try again')) e.props.onClick();
    tree = await screen.settle();
    assert.match(words(tree), /On the board/);
    assert.match(words(tree), /Outbox empty/);
    screen.unmount();
  });
});

describe('pull request feedback', () => {
  it('that was not read is not counted or called none', async () => {
    for (const first of [lost, () => answer(500, {}), () => ({})]) {
      gateway({ 'GET /api/pr-feedback/items': (n) => (n === 0 ? first() : { items: [] }) });
      const screen = mount(PrFeedbackPanel);
      let tree = await screen.settle();
      assert.match(words(tree), /PR feedback \(not known\)/);
      assert.doesNotMatch(words(tree), /No PR feedback yet/);
      button(tree, 'Try again').props.onClick();
      tree = await screen.settle();
      assert.match(words(tree), /PR feedback \(0\)[\s\S]*No PR feedback yet/);
      screen.unmount();
    }
  });
});

describe('earlier runs', () => {
  it('that were not read are not none', async () => {
    let fail = true;
    const real = globalThis.fetch;
    globalThis.fetch = async (url) => {
      if (url !== '/api/benchmark/runs') return new Response('{}', { status: 404 });
      return fail ? new Response('{}', { status: 500 }) : new Response('[]');
    };
    const screen = mount(EvalArenaPanel);
    let tree = await screen.settle();
    assert.match(words(tree), /Earlier runs could not be read\./);
    assert.doesNotMatch(words(tree), /No runs yet/);
    fail = false;
    button(tree, 'Try again').props.onClick();
    tree = await screen.settle();
    assert.match(words(tree), /No runs yet\./);
    assert.doesNotMatch(words(tree), /could not be read/);
    screen.unmount();
    globalThis.fetch = real;
  });

  it('read as none and then not read are marked, and a good retry clears the error', async () => {
    // The list is read as none, a run is picked up as going, and when it has
    // ended the list cannot be read once.
    const real = globalThis.fetch;
    const interval = globalThis.setInterval;
    let tick;
    globalThis.setInterval = (fn) => ((tick = fn), 0);
    const going = { id: 'r1', status: 'running', done: 0, total: 1 };
    let lists = 0;
    globalThis.fetch = async (url) => {
      const json = (body, status = 200) => new Response(JSON.stringify(body), { status });
      if (url === '/api/benchmark/runs') {
        lists++;
        if (lists === 2) return json([going]);
        return lists === 3 ? json({ error: 'No runs today.' }, 500) : json([]);
      }
      if (url.endsWith('/status')) return json({ ...going, status: 'cancelled' });
      if (url === '/api/benchmark/runs/r1') return json(going);
      return json({});
    };
    const screen = mount(EvalArenaPanel);
    await screen.settle();
    tick();
    let tree = await screen.settle();
    assert.match(words(tree), /Earlier runs could not be read\. What is shown is from the last time it was read\./);
    assert.match(words(tree), /Problem:\s*No runs today\./);
    button(tree, 'Try again').props.onClick();
    tree = await screen.settle();
    assert.doesNotMatch(words(tree), /could not be read|No runs today/);
    screen.unmount();
    globalThis.setInterval = interval;
    globalThis.fetch = real;
  });
});

describe('a voice setting whose save was not answered', () => {
  const settings = { enabled: true, stt_provider_id: 'a', tts_provider_id: 'b', offline_only: true };

  const saveWith = async (put, storedAfter) => {
    let reads = 0;
    let stored = settings;
    gateway({
      'GET /api/voice/providers': () => (reads++, { providers: [], settings: stored }),
      'GET /api/settings/local-only': () => ({ enabled: false, airplane: false }),
      'PUT /api/voice/settings': () => {
        stored = storedAfter;
        return put();
      },
    });
    const screen = mount(VoiceScreen, {});
    find(await screen.settle(), (e) => e.type === 'button' && /settings/i.test(e.props['aria-label'] ?? words(e))).props.onClick();
    const save = button(await screen.settle(), 'Save settings');
    const before = reads;
    save.props.onClick();
    const text = words(await screen.settle());
    assert.equal(reads, before + 1, 'it is read again');
    screen.unmount();
    return text;
  };

  it('is saved when what is stored is what was sent', async () => {
    const text = await saveWith(lost, settings);
    assert.match(text, /saved/i);
    assert.doesNotMatch(text, /Could not confirm|differ/);
  });

  it('says so when what is stored differs', async () => {
    for (const [put, why] of [[lost, "Can't reach Harness."], [() => ({}), 'unreadable voice settings.']]) {
      const text = await saveWith(put, { ...settings, enabled: false });
      assert.ok(text.includes(`${why} The stored settings differ from what you chose`), text);
      assert.ok(text.includes('press Reset changes to keep what is stored.'), text);
    }
  });

  it('is unconfirmed when the settings cannot be read either', async () => {
    let fail = false;
    gateway({
      'GET /api/voice/providers': () => (fail ? lost() : { providers: [], settings }),
      'GET /api/settings/local-only': () => ({ enabled: false, airplane: false }),
      'PUT /api/voice/settings': () => ((fail = true), lost()),
    });
    const screen = mount(VoiceScreen, {});
    find(await screen.settle(), (e) => e.type === 'button' && /settings/i.test(e.props['aria-label'] ?? words(e))).props.onClick();
    button(await screen.settle(), 'Save settings').props.onClick();
    const text = words(await screen.settle());
    assert.match(text, /Can't reach Harness\. Could not confirm that the settings were saved/);
    assert.doesNotMatch(text, /No voice engines reported/);
    screen.unmount();
  });
});

describe('the desktop voice settings', () => {
  const settings = { enabled: false, stt_provider_id: 'a', tts_provider_id: 'b', offline_only: true };
  const box = (tree) => find(tree, (e) => e.props.type === 'checkbox').props;

  it('after a save that was not answered, show what is stored or nothing', async () => {
    for (const readable of [true, false]) {
      let saved = false;
      gateway({
        'GET /api/voice/providers': () => {
          if (!saved) return { providers: [], settings };
          return readable ? { providers: [], settings: { ...settings, enabled: true } } : lost();
        },
        'PUT /api/voice/settings': () => ((saved = true), lost()),
      });
      const screen = mount(VoiceSettingsPanel);
      box(await screen.settle()).onChange({ target: { checked: true } });
      const tree = await screen.settle();
      assert.match(words(tree), /Could not confirm that the settings were saved/);
      assert.doesNotMatch(words(tree), /not saved:/);
      assert.equal(box(tree).checked, readable);
      assert.equal(box(tree).disabled, !readable);
      screen.unmount();
    }
  });

  it('take no second save while the first is being checked', async () => {
    const again = held();
    let saved = false;
    gateway({
      'GET /api/voice/providers': () => (saved ? again.promise : { providers: [], settings }),
      'PUT /api/voice/settings': () => ((saved = true), lost()),
    });
    const screen = mount(VoiceSettingsPanel);
    box(await screen.settle()).onChange({ target: { checked: true } });
    assert.equal(box(await screen.settle()).disabled, true);
    again.give({ providers: [], settings });
    assert.equal(box(await screen.settle()).disabled, false);
    screen.unmount();
  });
});
