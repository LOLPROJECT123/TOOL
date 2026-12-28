// Improve prompt on the phone, with stand-ins for the gateway and the chat.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { answer, button, elements, find, gateway, held, mount, words } from '../shell/testing/screenStand.mjs';

const { useImprove } = await import('./useImprove.tsx');
const { paired } = await import('../shell/reach.ts');
// The stand's own stand-in for the shell's sheet.
const { Sheet } = await import('../shell/Sheet');

const POST = 'POST /api/prompt/improve';
const better = { changed: true, improved: 'The clearer draft', model: 'tiny', context_used: false };

// A clock that moves only when a test says so.
let clock = 10_000;
performance.now = () => clock;

function standInChat() {
  const chat = {
    prompt: 'A draft',
    events: [{ event_type: 'message' }],
    visit: 0,
    draftMark: () => chat.visit,
    sameDraft: (mark) => mark === chat.visit,
    changePrompt: (value) => (chat.prompt = value),
  };
  return chat;
}

function Probe(props) {
  const [, setRound] = globalThis.standInReact.useState(0);
  props.render = () => setRound((n) => n + 1);
  const { line, sheet } = useImprove(props);
  return { type: 'div', props: { children: [line, sheet] } };
}

async function open(routes = {}) {
  const sent = [];
  gateway(routes);
  const stand = globalThis.fetch;
  globalThis.fetch = (url, init) => {
    sent.push({ url, headers: init?.headers, body: init?.body && JSON.parse(init.body) });
    return stand(url, init);
  };
  const chat = standInChat();
  const focused = [];
  const props = { chat, chatId: 'a', active: true, box: { current: { focus: () => focused.push('box') } } };
  const view = mount(Probe, props);
  const press = async (label) => {
    button(view.tree, label).props.onClick({ detail: 1 });
    return view.settle();
  };
  const change = async (set) => {
    set();
    props.render();
    return view.settle();
  };
  const sheet = () => elements(view.tree).find((e) => e.type === Sheet);
  const suggest = async () => {
    await press('Improve prompt');
    const tree = await press('Suggest a clearer version');
    // Past the half second in which the new buttons do nothing.
    clock += 600;
    return tree;
  };
  const tick = () => find(view.tree, (e) => e.type === 'input');
  await view.settle();
  return { view, chat, props, sent, press, change, sheet, suggest, tick, focused };
}

const has = (tree, label) => elements(tree).some((e) => e.type === 'button' && words(e).trim() === label);
const CHANGED = 'The text changed, so the suggestion was dropped.';

describe('Improve prompt on the phone', () => {
  it('is offered only when there is text, and asks only after the second press', async () => {
    const screen = await open({ [POST]: () => better });
    await screen.change(() => (screen.chat.prompt = '  '));
    assert.ok(!has(screen.view.tree, 'Improve prompt'));
    await screen.change(() => (screen.chat.prompt = 'A draft'));
    await screen.press('Improve prompt');
    assert.equal(screen.sheet().props.title, 'Improve prompt');
    assert.equal(screen.sent.length, 0);
    assert.equal(find(screen.view.tree, (e) => e.type === 'input').props.checked, false);
    await screen.press('Suggest a clearer version');
    assert.deepEqual(screen.sent[0].body, { text: 'A draft', include_context: false, session_id: null });
    screen.view.unmount();
  });

  it('shows the model and the changes, and replaces the words only on Accept', async () => {
    const screen = await open({ [POST]: () => better });
    const tree = await screen.suggest();
    assert.match(words(tree), /Suggestion from tiny, on this computer\./);
    const added = find(tree, (e) => e.type === 'ins');
    const removed = find(tree, (e) => e.type === 'del');
    assert.equal(words(added), ' added: The, end of addition ');
    assert.equal(words(removed), ' removed: A, end of removal ');
    assert.equal(screen.chat.prompt, 'A draft');
    await screen.press('Accept');
    assert.equal(screen.chat.prompt, 'The clearer draft');
    assert.equal(screen.sheet(), undefined);
    screen.view.unmount();
  });

  it('leaves the words alone on Reject', async () => {
    const screen = await open({ [POST]: () => better });
    await screen.suggest();
    const tree = await screen.press('Reject');
    assert.equal(screen.chat.prompt, 'A draft');
    assert.ok(!has(tree, 'Accept'));
    screen.view.unmount();
  });

  it('sends the chat only when "use recent chat" is ticked', async () => {
    const screen = await open({ [POST]: () => ({ ...better, context_used: true }) });
    await screen.press('Improve prompt');
    find(screen.view.tree, (e) => e.type === 'input').props.onChange({ target: { checked: true } });
    await screen.view.settle();
    const tree = await screen.press('Suggest a clearer version');
    assert.deepEqual(screen.sent[0].body, { text: 'A draft', include_context: true, session_id: 'a' });
    assert.match(words(tree), /using recent chat/);
    screen.view.unmount();
  });

  it('drops the suggestion when the text or the chat changed meanwhile, and says which', async () => {
    for (const [change, why] of [
      [(s) => (s.chat.prompt = 'A draft Spoken.'), CHANGED],
      [(s) => (s.chat.visit += 1), 'Another chat is open, so the suggestion was dropped.'],
    ]) {
      const answerIt = held();
      const screen = await open({ [POST]: () => answerIt.promise });
      await screen.suggest();
      await screen.change(() => change(screen));
      answerIt.give(better);
      const tree = await screen.view.settle();
      assert.ok(!has(tree, 'Accept'));
      assert.ok(words(tree).includes(why), words(tree));
      screen.view.unmount();
    }
  });

  it('keeps the suggestion when the same new chat gets its id', async () => {
    const answerIt = held();
    const screen = await open({ [POST]: () => answerIt.promise });
    await screen.change(() => (screen.props.chatId = null));
    await screen.suggest();
    await screen.change(() => (screen.props.chatId = 'made'));
    answerIt.give(better);
    assert.ok(has(await screen.view.settle(), 'Accept'));
    screen.view.unmount();
  });

  it('holds Accept and Reject for half a second, where Stop was', async () => {
    const screen = await open({ [POST]: () => better });
    await screen.press('Improve prompt');
    await screen.press('Suggest a clearer version');
    clock += 400;
    await screen.press('Accept');
    const tree = await screen.press('Reject');
    assert.equal(screen.chat.prompt, 'A draft');
    assert.ok(has(tree, 'Accept'));
    assert.match(words(tree), /That button had just appeared, so the press did nothing\./);
    clock += 200;
    await screen.press('Accept');
    assert.equal(screen.chat.prompt, 'The clearer draft');
    screen.view.unmount();
  });

  it('puts the focus into the box after Accept, and onto the line’s button otherwise', async () => {
    for (const [end, to] of [['Accept', 'box'], ['Reject', 'line'], [null, 'line']]) {
      const screen = await open({ [POST]: () => better });
      await screen.suggest();
      assert.deepEqual(screen.focused, []);
      // The stand attaches no refs: the line's button is given one by hand.
      const onLine = () => find(screen.view.tree, (e) => e.type === 'button' && /^(Show|Improve prompt)$/.test(words(e)));
      onLine().props.ref.current = { focus: () => screen.focused.push('line') };
      if (end) await screen.press(end);
      else {
        screen.sheet().props.onClose();
        await screen.view.settle();
      }
      assert.deepEqual(screen.focused, [to], String(end));
      screen.view.unmount();
    }
  });

  it('holds the buttons again when the sheet opens on a suggestion that waited', async () => {
    const answerIt = held();
    const screen = await open({ [POST]: () => answerIt.promise });
    await screen.suggest();
    screen.sheet().props.onClose();
    answerIt.give(better);
    await screen.view.settle();
    clock += 10_000;
    await screen.press('Show');
    let tree = await screen.press('Accept');
    assert.equal(screen.chat.prompt, 'A draft');
    assert.match(words(tree), /just appeared/);
    screen.sheet().props.onClose();
    await screen.view.settle();
    assert.doesNotMatch(words(await screen.press('Show')), /just appeared/);
    screen.view.unmount();
  });

  it('takes back "just appeared" once the half second is over', async () => {
    const screen = await open({ [POST]: () => better });
    await screen.press('Improve prompt');
    await screen.press('Suggest a clearer version');
    assert.match(words(await screen.press('Accept')), /just appeared/);
    await new Promise((r) => setTimeout(r, 600));
    assert.doesNotMatch(words(await screen.view.settle()), /just appeared/);
    screen.view.unmount();
  });

  it('keeps an error or a dropped suggestion while typing on, and offers again beside it', async () => {
    const screen = await open({ [POST]: () => answer(502, { error: 'No model answered.' }) });
    await screen.suggest();
    screen.sheet().props.onClose();
    await screen.view.settle();
    assert.ok(!has(screen.view.tree, 'Improve prompt'));
    const tree = await screen.change(() => (screen.chat.prompt = 'A draft, edited'));
    assert.match(words(tree), /No model answered\./);
    assert.ok(has(tree, 'Improve prompt'));
    screen.view.unmount();
  });

  it('leaves a notice behind for good in another chat', async () => {
    const screen = await open({ [POST]: () => answer(502, { error: 'No model answered.' }) });
    await screen.suggest();
    screen.sheet().props.onClose();
    await screen.view.settle();
    let tree = await screen.change(() => (screen.chat.visit += 1));
    assert.doesNotMatch(words(tree), /No model answered/);
    tree = await screen.change(() => (screen.chat.visit -= 1));
    assert.doesNotMatch(words(tree), /No model answered/);
    screen.view.unmount();
  });

  it('drops "No changes suggested" at the next edit, for good', async () => {
    const screen = await open({ [POST]: () => ({ changed: false }) });
    await screen.suggest();
    screen.sheet().props.onClose();
    await screen.change(() => (screen.chat.prompt = 'A draft!'));
    const tree = await screen.change(() => (screen.chat.prompt = 'A draft'));
    assert.doesNotMatch(words(tree), /No changes/);
    screen.view.unmount();
  });

  it('starts the next request without the words about a failed stop', async () => {
    const answerIt = held();
    const screen = await open({ [POST]: (n) => (n === 0 ? answerIt.promise : held().promise) });
    await screen.suggest();
    const stand = globalThis.fetch;
    globalThis.fetch = async (url, init) =>
      String(url).startsWith('/api/stops/') ? Promise.reject(new TypeError('lost')) : stand(url, init);
    await screen.press('Stop improving');
    answerIt.give(better);
    await screen.view.settle();
    clock += 600;
    await screen.press('Reject');
    await screen.press('Improve prompt');
    const tree = await screen.press('Suggest a clearer version');
    assert.match(words(tree), /Still improving your text\./);
    assert.doesNotMatch(words(tree), /Could not confirm/);
    screen.view.unmount();
  });

  it('says why recent chat cannot be used while the chat is read, or could not be', async () => {
    for (const [set, why] of [
      [(chat) => (chat.linesReading = true), /\(still reading this chat\)/],
      [(chat) => (chat.linesUnread = 'No answer.'), /\(this chat’s messages could not be read\)/],
    ]) {
      const screen = await open({});
      set(screen.chat);
      screen.chat.events = [];
      const tree = await screen.press('Improve prompt');
      assert.match(words(tree), why);
      assert.equal(screen.tick().props.disabled, true);
      screen.view.unmount();
    }
  });

  it('announces an arriving suggestion in a line that was already in the sheet', async () => {
    const answerIt = held();
    const screen = await open({ [POST]: () => answerIt.promise });
    await screen.suggest();
    const statusOf = () => elements(screen.sheet()).find((e) => e.props.role === 'status');
    assert.equal(words(statusOf()), 'Improving…');
    answerIt.give(better);
    await screen.view.settle();
    assert.equal(words(statusOf()), 'A clearer version is ready.');
    screen.view.unmount();
  });

  it('says at once that a Stop got no answer, and takes it back when the request ends', async () => {
    const answerIt = held();
    const screen = await open({ [POST]: () => answerIt.promise, 'POST /api/stops/x': () => ({}) });
    await screen.suggest();
    const stand = globalThis.fetch;
    globalThis.fetch = async (url, init) =>
      String(url).startsWith('/api/stops/') ? Promise.reject(new TypeError('lost')) : stand(url, init);
    let tree = await screen.press('Stop improving');
    assert.equal(words(tree).split('Could not confirm the stop. It may still be running.').length, 3, 'line and sheet');
    answerIt.give(better);
    tree = await screen.view.settle();
    assert.ok(has(tree, 'Accept'));
    assert.doesNotMatch(words(tree), /Could not confirm/);
    screen.view.unmount();
  });

  it('asks once for two presses at once', async () => {
    const screen = await open({ [POST]: () => held().promise });
    await screen.press('Improve prompt');
    const ask = button(screen.view.tree, 'Suggest a clearer version');
    ask.props.onClick();
    ask.props.onClick();
    await screen.view.settle();
    assert.equal(screen.sent.length, 1);
    screen.view.unmount();
  });

  it('says where the model is chosen only for that refusal', async () => {
    const screen = await open({ [POST]: () => answer(502, { error: 'The local model did not answer.' }) });
    const tree = await screen.suggest();
    assert.match(words(tree), /The local model did not answer\./);
    assert.doesNotMatch(words(tree), /You can choose it/);
    screen.view.unmount();
  });

  it('shows nothing that comes after Home’s screen is gone', async () => {
    const answerIt = held();
    const screen = await open({ [POST]: () => answerIt.promise });
    await screen.suggest();
    screen.view.unmount();
    answerIt.give(better);
    assert.doesNotMatch(words(await screen.view.settle()), /A clearer version is ready/);
  });

  it('locks "use recent chat" while it runs, and clears it at a new pairing', async () => {
    const screen = await open({ [POST]: () => held().promise });
    await screen.press('Improve prompt');
    screen.tick().props.onChange({ target: { checked: true } });
    await screen.view.settle();
    assert.equal(screen.tick().props.disabled, false);
    await screen.press('Suggest a clearer version');
    assert.equal(screen.tick().props.disabled, true);
    paired();
    await screen.view.settle();
    await screen.press('Improve prompt');
    assert.equal(screen.tick().props.checked, false);
    screen.view.unmount();
  });

  it('has no recent chat to use where there are no messages', async () => {
    for (const set of [(s) => (s.chat.events = []), (s) => (s.props.chatId = null)]) {
      const screen = await open({ [POST]: () => better });
      await screen.press('Improve prompt');
      screen.tick().props.onChange({ target: { checked: true } });
      await screen.change(() => set(screen));
      assert.equal(screen.tick().props.disabled, true);
      assert.match(words(screen.view.tree), /no messages to use yet/);
      await screen.press('Suggest a clearer version');
      assert.equal(screen.sent[0].body.include_context, false);
      screen.view.unmount();
    }
  });

  it('says when recent chat was asked for and none was used', async () => {
    const screen = await open({ [POST]: () => better });
    await screen.press('Improve prompt');
    screen.tick().props.onChange({ target: { checked: true } });
    await screen.view.settle();
    assert.match(words(await screen.press('Suggest a clearer version')), /asked for, but none was used/);
    screen.view.unmount();
  });

  it('never offers a blank version, and names no missing model', async () => {
    const blank = await open({ [POST]: () => ({ ...better, improved: ' \n' }) });
    const tree = await blank.suggest();
    assert.match(words(tree), /got an answer it could not read/);
    assert.ok(!has(tree, 'Accept'));
    blank.view.unmount();

    const unnamed = await open({ [POST]: () => ({ ...better, model: undefined }) });
    assert.match(words(await unnamed.suggest()), /Suggestion from a model on this computer\./);
    unnamed.view.unmount();
  });

  it('offers again once the text is edited after a finished request', async () => {
    const screen = await open({ [POST]: () => ({ changed: false }) });
    await screen.suggest();
    screen.sheet().props.onClose();
    let tree = await screen.view.settle();
    assert.match(words(tree), /No changes suggested\./);
    assert.ok(!has(tree, 'Improve prompt'));
    tree = await screen.change(() => (screen.chat.prompt = 'A draft, edited'));
    assert.doesNotMatch(words(tree), /No changes/);
    assert.ok(has(tree, 'Improve prompt'));
    screen.view.unmount();
  });

  it('checks once more when Accept is pressed', async () => {
    const screen = await open({ [POST]: () => better });
    await screen.suggest();
    screen.chat.prompt = 'Typed since.';
    await screen.press('Accept');
    assert.equal(screen.chat.prompt, 'Typed since.');
    assert.match(words(screen.view.tree), new RegExp(CHANGED));
    screen.view.unmount();
  });

  it('keeps running when the sheet is closed, says so, and stops by the run’s name', async () => {
    const answerIt = held();
    let stopped;
    const screen = await open({ [POST]: () => answerIt.promise });
    await screen.suggest();
    const id = screen.sent[0].headers['x-run-id'];
    const stand = globalThis.fetch;
    globalThis.fetch = async (url, init) => {
      if (!String(url).startsWith('/api/stops/')) return stand(url, init);
      stopped = url;
      return new Response(JSON.stringify({ state: 'stopped' }));
    };
    screen.sheet().props.onClose();
    let tree = await screen.view.settle();
    assert.equal(screen.sheet(), undefined);
    assert.match(words(tree), /Still improving your text\./);
    await screen.press('Show');
    tree = await screen.press('Stop improving');
    assert.equal(stopped, `/api/stops/${id}`);
    assert.match(words(tree), /Stopped\./);
    answerIt.give(better);
    assert.ok(!has(await screen.view.settle(), 'Accept'));
    screen.view.unmount();
  });

  it('does not stop on the second tap of a double tap', async () => {
    const screen = await open({ [POST]: () => held().promise });
    await screen.suggest();
    button(screen.view.tree, 'Stop improving').props.onClick({ detail: 2 });
    await screen.view.settle();
    assert.equal(screen.sent.length, 1, 'no stop was asked for');
    screen.view.unmount();
  });

  it('says that a ready suggestion waits behind a closed sheet', async () => {
    const answerIt = held();
    const screen = await open({ [POST]: () => answerIt.promise });
    await screen.suggest();
    screen.sheet().props.onClose();
    answerIt.give(better);
    assert.match(words(await screen.view.settle()), /A clearer version is ready\./);
    assert.ok(has(await screen.press('Show'), 'Accept'));
    screen.view.unmount();
  });

  it('gives the gateway’s own words, and where the model is chosen', async () => {
    const screen = await open({ [POST]: () => answer(409, { error: 'No model is set for Improve prompt.' }) });
    const tree = await screen.suggest();
    assert.match(words(tree), /No model is set for Improve prompt\. You can choose it in the full layout, under Settings\./);
    assert.equal(screen.chat.prompt, 'A draft');
    screen.view.unmount();
  });

  it('says honestly that an answer was lost or unreadable', async () => {
    const lost = await open({ [POST]: () => Promise.reject(new TypeError('lost')) });
    assert.match(words(await lost.suggest()), /The connection was lost\. Improve prompt got no answer\./);
    lost.view.unmount();

    const odd = await open({ [POST]: () => ({ changed: true }) });
    assert.match(words(await odd.suggest()), /got an answer it could not read/);
    odd.view.unmount();

    const same = await open({ [POST]: () => ({ changed: false }) });
    assert.match(words(await same.suggest()), /No changes suggested\./);
    same.view.unmount();
  });

  it('forgets everything at a new pairing, and shows nothing that comes late', async () => {
    const answerIt = held();
    const screen = await open({ [POST]: () => answerIt.promise });
    await screen.suggest();
    paired();
    await screen.view.settle();
    assert.equal(screen.sheet(), undefined);
    answerIt.give(better);
    const tree = await screen.view.settle();
    assert.doesNotMatch(words(tree), /clearer|Still|ready/);
    screen.view.unmount();
  });

  it('shows no sheet while Home is not shown', async () => {
    const screen = await open({});
    await screen.press('Improve prompt');
    await screen.change(() => (screen.props.active = false));
    assert.equal(screen.sheet(), undefined);
    screen.view.unmount();
  });
});
