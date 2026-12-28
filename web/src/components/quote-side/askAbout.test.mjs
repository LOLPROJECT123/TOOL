// "Ask about this" on a reply of the full layout, and the panel it opens.

import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { describe, it } from 'node:test';
import { button, elements, find, held, mount, words } from '../../mobile/shell/testing/screenStand.mjs';

// The layout and the panel also import React itself, which the stand lacks.
registerHooks({
  resolve(specifier, context, next) {
    // The bot page's focus trap needs a real page.
    if (specifier === '../i18n/a11y') return { url: 'data:text/javascript,export const useFocusTrap = () => {};', shortCircuit: true };
    if (specifier !== 'react') return next(specifier, context);
    const code = 'export const createElement = (type, props) => ({ type, props: props ?? {} }); const r = globalThis.standInReact; export default r; export const { useState, useRef, useEffect, useCallback, useMemo, useSyncExternalStore, useId } = r; export const useLayoutEffect = r.useEffect;';
    return { url: `data:text/javascript,${encodeURIComponent(code)}`, shortCircuit: true };
  },
});
const nothing = () => {};
Object.assign(globalThis.document, { documentElement: { setAttribute: nothing }, querySelector: () => null, getElementById: () => null });
Object.assign(globalThis.window, { setInterval: () => 0, clearInterval: nothing, innerWidth: 1200, alert: nothing });
const { default: App } = await import('../../App.tsx');
const { BtwPanel } = await import('../BtwPanel.tsx');
const { SideQuestionPanel } = await import('./SideQuestionPanel.tsx');
const { passageFrom } = await import('./passage.ts');
const { buildPromoteText } = await import('./logic.ts');
const { NOTHING_SENT, STOP_FAILED, stopFailed, stoppedNote } = await import('../../stops.ts');

const reply = (status, body) => new Response(typeof body === 'string' ? body : JSON.stringify(body), { status });
const local = { provider: 'ollama', model_id: 'qwen3', label: 'Qwen', residency: 'Local' };
const paidModel = { provider: 'openai', model_id: 'big', label: 'Big', residency: 'Cloud' };
const answered = {
  id: 'x1', question: 'q', answer: 'The <b>answer</b>', backed: true, note: null, unknown_citations: [], snapshot: [],
  provider: 'ollama', model: 'qwen3', residency: 'Local', cost_usd: 0, cost_source: 'local_free',
};

/** A selection from `from` to `to` that reads `text`. */
const marked = (text, from = 'in', to = 'in') => ({ isCollapsed: false, anchorNode: from, focusNode: to, toString: () => text });
/** A button under a reply whose text holds the node "in". */
const bubble = { contains: (node) => node === 'in', childNodes: [] };
const under = { closest: () => ({ querySelector: () => bubble }) };
/** A marking across the edge of the reply "The whole reply", with "before " and " after" around it. */
function across(start, end) {
  const page = 'before The whole reply after';
  const [first, last] = [7, 22];
  const range = (from, to) => ({
    startContainer: from < first ? 'out' : 'in',
    endContainer: to > last ? 'out' : 'in',
    intersectsNode: () => from < last && to > first,
    cloneRange: () => range(from, to),
    setStart() {
      from = first;
      this.startContainer = 'in';
    },
    setEnd() {
      to = last;
      this.endContainer = 'in';
    },
    toString: () => page.slice(from, to),
  });
  // A marking reads as the range it holds.
  let held = range(start, end);
  return {
    ...marked('', start < first ? 'out' : 'in', end > last ? 'out' : 'in'),
    getRangeAt: () => held,
    removeAllRanges: () => (held = null),
    addRange: (next) => (held = next),
    toString: () => held.toString(),
  };
}

/**
 * A marking from the second of these blocks into what follows the reply. As in a
 * page, the marking reads with a break between blocks and a range does not.
 */
function acrossBlocks() {
  const blocks = ['First paragraph.', 'Second paragraph.', 'First item', 'Second item'];
  const range = (to) => ({
    to,
    startContainer: 'in',
    endContainer: to > blocks.length ? 'out' : 'in',
    intersectsNode: () => true,
    cloneRange: () => range(to),
    setEnd() {
      this.to = blocks.length;
      this.endContainer = 'in';
    },
    shown() {
      return [...blocks, 'After the reply'].slice(1, this.to);
    },
    toString() {
      return this.shown().join('');
    },
  });
  const marking = range(blocks.length + 1);
  let held = marking;
  return {
    marking,
    now: () => held,
    isCollapsed: false,
    anchorNode: 'in',
    focusNode: 'out',
    getRangeAt: () => held,
    removeAllRanges: () => (held = null),
    addRange: (next) => (held = next),
    toString: () => held.shown().join('\n'),
  };
}

describe('the passage', () => {
  it('is what is marked inside the reply, and otherwise the whole reply', () => {
    assert.equal(passageFrom(under, 'The whole reply', marked('whole')), 'whole');
    for (const selection of [null, marked(''), across(0, 6), across(23, 28), { ...marked('x'), isCollapsed: true }]) {
      assert.equal(passageFrom(under, 'The whole reply', selection), 'The whole reply');
    }
  });

  it('is cut at the edge of the reply when the marking runs past it', () => {
    assert.equal(passageFrom(under, 'The whole reply', across(11, 25)), 'whole reply');
    assert.equal(passageFrom(under, 'The whole reply', across(2, 16)), 'The whole');
  });

  it('keeps the paragraphs and list items apart, and leaves the marking as it was', () => {
    const selection = acrossBlocks();
    assert.equal(passageFrom(under, 'The whole reply', selection), 'Second paragraph.\nFirst item\nSecond item');
    assert.equal(selection.now(), selection.marking);
  });
});

async function openChat(text) {
  const sent = [];
  const real = globalThis.fetch;
  globalThis.fetch = async (input, init = {}) => {
    const url = new URL(String(input), 'http://gateway');
    const at = `${init.method ?? 'GET'} ${url.pathname}`;
    sent.push(at);
    if (at === 'GET /api/settings/local-only') return reply(200, { enabled: false, airplane: false });
    const chat = { id: 'a', title: 'Chat a', privacy_class: 'local_only', provider: 'local_builtin', model_id: 'm', efficiency_mode: 'Auto' };
    if (at === 'GET /api/sessions') return reply(200, [chat, { ...chat, id: 'b', title: 'Chat b' }]);
    if (at === 'GET /api/model-picker/pin') return reply(200, { pin: null });
    if (at === 'GET /api/model-picker/chat') return reply(200, { mode: 'fixed', effort: 'auto', last_model: null });
    if (url.pathname.endsWith('/events')) return reply(200, [{ id: 'e1', seq: 2, actor_kind: 'assistant', event_type: 'message', payload: { text } }]);
    if (url.pathname.endsWith('/run')) return reply(200, { status: 'idle' });
    if (url.pathname.endsWith('/commands/parse')) return reply(200, { kind: 'command', name: 'btw', args: 'why', available: true });
    if (url.pathname.startsWith('/api/chat-queue/')) return reply(200, { items: [], paused: null, running: false, waiting_for_you: false });
    return reply(404, { error: 'no stand-in' });
  };
  const view = mount(App);
  await view.settle();
  const press = async () => {
    button(view.tree, 'Ask about this').props.onClick({ currentTarget: under });
    await view.settle();
  };
  return {
    view,
    sent,
    press,
    panels: (kind) => elements(view.tree).filter((e) => e.type === kind),
    done: () => {
      view.unmount();
      globalThis.fetch = real;
    },
  };
}

describe('the full layout', () => {
  it('opens the panel with the reply as the passage and nothing sent', async () => {
    const app = await openChat('Basalt is a rock.');
    try {
      assert.equal(app.panels(SideQuestionPanel).length, 0);
      await app.press();
      const [panel] = app.panels(SideQuestionPanel);
      assert.equal(panel.props.sessionId, 'a');
      assert.equal(panel.props.initialQuote.text, 'Basalt is a rock.');
      assert.equal(panel.props.initialQuote.messageLabel, 'Reply #2');
      assert.equal(panel.props.initialQuestion, undefined);
      assert.equal(panel.props.privacyClass, 'local_only');
      assert.equal(typeof panel.props.checkCurrent, 'function');
      assert.deepEqual(app.sent.filter((at) => at.includes('/api/btw')), []);
      panel.props.onPromoteToMain('From the side', null);
      await app.view.settle();
      assert.equal(find(app.view.tree, (e) => e.props.id === 'chat-composer').props.value, 'From the side');
      assert.ok(!app.sent.some((at) => at.includes('/messages')));
      panel.props.onClose();
      await app.view.settle();
      assert.equal(app.panels(SideQuestionPanel).length, 0);
    } finally {
      app.done();
    }
  });

  it('hands the panel the button that was pressed, to give the focus back to', async () => {
    const app = await openChat('Basalt is a rock.');
    try {
      await app.press();
      assert.equal(app.panels(SideQuestionPanel)[0].props.opener, under);
    } finally {
      app.done();
    }
  });

  it('hides the panel when another chat is opened', async () => {
    const app = await openChat('Basalt is a rock.');
    try {
      await app.press();
      find(app.view.tree, (e) => e.props.className?.startsWith('session-item') && words(e).startsWith('Chat b')).props.onClick();
      await app.view.settle();
      assert.equal(app.panels(SideQuestionPanel).length, 0);
    } finally {
      app.done();
    }
  });

  it('cuts a long passage and says so to the panel, and shows one side panel at a time', async () => {
    const app = await openChat('word '.repeat(400));
    try {
      const composer = () => find(app.view.tree, (e) => e.props.id === 'chat-composer');
      composer().props.onChange({ target: { value: '/btw why' } });
      await app.view.settle();
      composer().props.onKeyDown({ key: 'Enter', preventDefault: nothing, nativeEvent: {} });
      await app.view.settle();
      assert.equal(app.panels(BtwPanel).length, 1);
      await app.press();
      const [panel] = app.panels(SideQuestionPanel);
      assert.equal(app.panels(BtwPanel).length, 0);
      assert.equal(panel.props.initialQuote.shortened, true);
      assert.ok(panel.props.initialQuote.text.length <= 1200);
      // Pressing the button leaves the marking where it is.
      let kept = false;
      button(app.view.tree, 'Ask about this').props.onMouseDown({ preventDefault: () => (kept = true) });
      assert.ok(kept);
      // And /btw takes the panel's place in turn.
      composer().props.onChange({ target: { value: '/btw why' } });
      await app.view.settle();
      composer().props.onKeyDown({ key: 'Enter', preventDefault: nothing, nativeEvent: {} });
      await app.view.settle();
      assert.equal(app.panels(BtwPanel).length, 1);
      assert.equal(app.panels(SideQuestionPanel).length, 0);
    } finally {
      app.done();
    }
  });
});

const quote = { id: 'q', messageId: 'e1', messageLabel: 'Reply #2', author: 'assistant', text: 'Basalt is a rock.', createdAt: 0 };

async function openPanel({
  ask = () => reply(200, answered),
  stop = () => reply(200, { state: 'stopped' }),
  check = async () => ({ model: local }),
  initialQuote = quote,
  privacyClass = 'local_only',
  history = () => reply(200, { items: [], shown_limit: 20 }),
  opener,
} = {}) {
  const posts = [];
  const runs = [];
  const stops = [];
  globalThis.fetch = async (url, init) => {
    if (url === '/api/btw/ask') {
      posts.push(JSON.parse(init.body));
      runs.push(init.headers['x-run-id']);
      return ask(posts.length);
    }
    if (url.startsWith('/api/stops/')) {
      stops.push(`${init.method} ${url}`);
      return stop();
    }
    if (url === '/api/btw/quote') return reply(200, { cost_label: 'about $0.01' });
    return history();
  };
  const added = [];
  const closed = [];
  const props = {
    sessionId: 'a', initialQuote, models: [local, paidModel], current: local, opener,
    checkCurrent: check, privacyClass, onClose: () => closed.push(true), onPromoteToMain: (text) => added.push(text),
  };
  const view = mount(SideQuestionPanel, props);
  await view.settle();
  const box = () => find(view.tree, (e) => e.props['aria-label'] === 'Your side question');
  return {
    view,
    props,
    added,
    closed,
    posts,
    runs,
    stops,
    box,
    has: (label) => elements(view.tree).some((e) => e.type === 'button' && words(e) === label),
    press: async (label, detail = 1) => {
      button(view.tree, label).props.onClick({ detail });
      await view.settle();
    },
    text: () => words(view.tree),
    ask: async (question) => {
      box().props.onChange({ target: { value: question } });
      await view.settle();
      button(view.tree, 'Ask').props.onClick();
      await view.settle();
    },
  };
}

describe('the panel', () => {
  it('starts with the passage and an empty question, and sends nothing', async () => {
    const panel = await openPanel();
    assert.match(panel.text(), /Basalt is a rock\./);
    assert.equal(panel.box().props.value, '');
    assert.equal(button(panel.view.tree, 'Ask').props.disabled, true);
    assert.equal(panel.posts.length, 0);
    panel.view.unmount();
  });

  it('sends the passage as part of the question to the local model, and shows the answer as text', async () => {
    const panel = await openPanel();
    await panel.ask('Which rock?');
    assert.deepEqual(Object.keys(panel.posts[0]).sort(), ['allow_paid', 'endpoint', 'model_id', 'privacy_class', 'provider', 'question', 'session_id'].filter((k) => panel.posts[0][k] !== undefined).sort());
    assert.match(panel.posts[0].question, /Source: Reply #2\n> Basalt is a rock\.\n\nQuestion: Which rock\?$/);
    assert.equal(panel.posts[0].model_id, 'qwen3');
    assert.equal(panel.posts[0].allow_paid, false);
    assert.match(panel.text(), /The <b>answer<\/b>/);
    assert.ok(elements(panel.view.tree).every((e) => !e.props.dangerouslySetInnerHTML));
    panel.view.unmount();
  });

  it('offers a paid model only where paid use is allowed', async () => {
    for (const [privacyClass, disabled] of [['local_only', true], ['api_ok', false]]) {
      const panel = await openPanel({ privacyClass });
      const option = find(panel.view.tree, (e) => e.type === 'option' && words(e).includes('Big'));
      assert.equal(option.props.disabled, disabled, privacyClass);
      panel.view.unmount();
    }
  });

  it('says how much of a cut passage is sent', async () => {
    const panel = await openPanel({ initialQuote: { ...quote, text: 'a'.repeat(1200), shortened: true } });
    assert.match(panel.text(), /Only the first 1200 characters are sent\./);
    panel.view.unmount();
    const whole = await openPanel();
    assert.doesNotMatch(whole.text(), /characters are sent/);
    whole.view.unmount();
  });

  it('says while an answer is coming that closing does not stop it', async () => {
    const answer = held();
    const panel = await openPanel({ ask: () => answer.promise });
    assert.doesNotMatch(panel.text(), /does not stop/);
    await panel.ask('Which rock?');
    assert.match(panel.text(), /Closing this panel does not stop it\./);
    answer.give(reply(200, answered));
    await panel.view.settle();
    assert.doesNotMatch(panel.text(), /does not stop/);
    panel.view.unmount();
  });

  it('does not call an answer it cannot read unanswered', async () => {
    const panel = await openPanel({ ask: () => reply(200, 'not json') });
    await panel.ask('Which rock?');
    assert.match(panel.text(), /TOOL could not read the answer\./);
    assert.doesNotMatch(panel.text(), /was not answered/);
    assert.equal(panel.box().props.value, 'Which rock?');
    panel.view.unmount();
  });

  it('does not say what became of a question whose answer was lost', async () => {
    const panel = await openPanel({ ask: () => Promise.reject(new TypeError('gone')) });
    await panel.ask('Which rock?');
    assert.match(panel.text(), /TOOL can't tell whether the question was answered\./);
    assert.equal(panel.box().props.value, 'Which rock?');
    panel.view.unmount();
  });

  it('says less is sent when a long question leaves less room', async () => {
    const panel = await openPanel({ initialQuote: { ...quote, text: 'a'.repeat(1200) } });
    assert.doesNotMatch(panel.text(), /characters are sent/);
    panel.box().props.onChange({ target: { value: 'q'.repeat(1500) } });
    await panel.view.settle();
    const [, said] = panel.text().match(/Only the first (\d+) characters are sent\./);
    await panel.press('Ask');
    const sent = panel.posts[0].question.match(/a+/g).sort((x, y) => y.length - x.length)[0];
    assert.equal(sent.length, Number(said));
    // The answer's card says the same.
    assert.equal(panel.text().split(`Only the first ${said} characters are sent.`).length, 2, panel.text());
    panel.view.unmount();
  });

  it('calls an edited passage edited, to the model too, and drops the note of the cut', async () => {
    const panel = await openPanel({ initialQuote: { ...quote, text: 'a'.repeat(1200), shortened: true } });
    const edit = async (text) => {
      await panel.press('Edit');
      find(panel.view.tree, (e) => e.props['aria-label'] === 'Edit selected excerpt').props.onChange({ target: { value: text } });
      await panel.view.settle();
      await panel.press('Save excerpt');
    };
    await edit('a'.repeat(1200));
    assert.match(panel.text(), /Only the first 1200/);
    await edit('Short');
    assert.doesNotMatch(panel.text(), /characters are sent/);
    await panel.ask('Which rock?');
    assert.match(panel.posts[0].question, /Source: Reply #2 \(edited\)\n> Short\n/);
    panel.view.unmount();
    assert.match(buildPromoteText('quote_and_answer', answered, { ...quote, edited: true }), /Quoted from Reply #2 \(edited\)/);
  });

  it('says when only the start of a long answer is added to the message box', async () => {
    for (const [length, said] of [[1500, false], [1501, true]]) {
      const panel = await openPanel({ ask: () => reply(200, { ...answered, answer: 'z'.repeat(length) }) });
      await panel.ask('Which rock?');
      for (const label of ['Add answer to composer', 'Add quote + answer']) {
        await panel.press(label);
        assert.equal(panel.text().includes('Only the first 1500 characters of the answer were added.'), said, `${label} ${length}`);
        assert.equal(panel.added.at(-1).match(/z+/)[0].length, 1500);
      }
      panel.view.unmount();
    }
  });

  it('says a closed panel means no question while the model is still being checked', async () => {
    const checked = held();
    const panel = await openPanel({ check: () => checked.promise, ask: () => held().promise });
    await panel.ask('Which rock?');
    assert.match(panel.text(), /Closing this panel now means the question is not sent\./);
    assert.doesNotMatch(panel.text(), /does not stop it/);
    checked.give({ model: local });
    await panel.view.settle();
    assert.match(panel.text(), /Closing this panel does not stop it\./);
    assert.doesNotMatch(panel.text(), /not sent/);
    panel.view.unmount();
  });

  it('says only that it is stopping while a stop is under way', async () => {
    const panel = await openPanel({ ask: () => held().promise, stop: () => held().promise });
    await panel.ask('Which rock?');
    await panel.press('Stop');
    assert.match(panel.text(), /Stopping…/);
    assert.doesNotMatch(panel.text(), /does not stop it|Answering/);
    panel.view.unmount();
  });

  it('sends once for two quick presses', async () => {
    const panel = await openPanel({ privacyClass: 'api_ok', ask: () => held().promise });
    find(panel.view.tree, (e) => e.type === 'select').props.onChange({ target: { value: 'openai::big' } });
    panel.box().props.onChange({ target: { value: 'Which rock?' } });
    await panel.view.settle();
    await new Promise((done) => setTimeout(done, 500));
    await panel.view.settle();
    const ask = button(panel.view.tree, 'Ask big for this question');
    ask.props.onClick();
    ask.props.onClick();
    await panel.view.settle();
    assert.equal(panel.posts.length, 1);
    panel.view.unmount();
  });

  it('drops an answer that arrives after the chat was changed', async () => {
    const answer = held();
    const panel = await openPanel({ ask: () => answer.promise });
    await panel.ask('Which rock?');
    panel.props.sessionId = 'b';
    panel.box().props.onChange({ target: { value: '' } });
    await panel.view.settle();
    answer.give(reply(200, answered));
    await panel.view.settle();
    assert.doesNotMatch(panel.text(), /The <b>answer/);
    assert.equal(panel.has('Stop'), false);
    panel.view.unmount();
  });

  it('sends nothing paid once the chat no longer allows it', async () => {
    const panel = await openPanel({ privacyClass: 'api_ok' });
    find(panel.view.tree, (e) => e.type === 'select').props.onChange({ target: { value: 'openai::big' } });
    await panel.view.settle();
    panel.props.privacyClass = 'local_only';
    await panel.ask('Which rock?');
    assert.equal(panel.posts[0].allow_paid, false);
    assert.equal(panel.posts[0].model_id, 'qwen3');
    assert.equal(panel.posts[0].privacy_class, 'local_only');
    panel.view.unmount();
  });

  it('does not take a history it cannot read for none, and can try again', async () => {
    for (const bad of [() => reply(200, 'not json'), () => reply(200, {}), () => reply(500, {}), () => Promise.reject(new TypeError('gone'))]) {
      let answer = bad;
      const panel = await openPanel({ history: () => answer() });
      assert.match(panel.text(), /earlier side questions/);
      answer = () => reply(200, { items: [answered], shown_limit: 20 });
      let focused = 0;
      panel.box().props.ref.current = { focus: () => (focused += 1) };
      await panel.press('Try again');
      // The button goes, so the focus goes to the question.
      assert.equal(focused, 1);
      assert.match(panel.text(), /The <b>answer<\/b>/);
      assert.doesNotMatch(panel.text(), /could not|Could not/);
      assert.equal(panel.has('Try again'), false);
      panel.view.unmount();
    }
  });

  it('counts the earlier entries it cannot read and shows the others', async () => {
    const panel = await openPanel({ history: () => reply(200, { items: [null, answered, { id: 3 }], shown_limit: 20 }) });
    assert.match(panel.text(), /2 earlier side questions could not be read\./);
    assert.match(panel.text(), /The <b>answer<\/b>/);
    assert.equal(panel.has('Try again'), true);
    panel.view.unmount();
  });

  it('gives the focus to the button that opened it', async () => {
    const focused = [];
    globalThis.document.activeElement = { focus: () => focused.push('page') };
    const panel = await openPanel({ opener: { focus: () => focused.push('button') } });
    panel.view.unmount();
    assert.deepEqual(focused, ['button']);
    delete globalThis.document.activeElement;
  });

  it('is not closed by the Escape that ends composing a character', async () => {
    const panel = await openPanel();
    const escape = (nativeEvent, keyCode = 27) =>
      find(panel.view.tree, (e) => e.props.className === 'qs-panel' && e.props.onKeyDown).props.onKeyDown({ key: 'Escape', keyCode, nativeEvent, preventDefault: nothing });
    escape({ isComposing: true });
    escape({}, 229);
    assert.equal(panel.closed.length, 0);
    escape({});
    assert.equal(panel.closed.length, 1);
    panel.view.unmount();
  });

  it('takes the focus and gives it back', async () => {
    const focused = [];
    globalThis.document.activeElement = { focus: () => focused.push('back') };
    const panel = await openPanel();
    panel.view.unmount();
    assert.deepEqual(focused, ['back']);
    delete globalThis.document.activeElement;
  });
});

describe('Stop', () => {
  const late = () => reply(200, { ...answered, answer: 'Too late' });

  it('ends the question under way by its name, and keeps what was typed', async () => {
    const answer = held();
    const panel = await openPanel({ ask: () => answer.promise });
    assert.equal(panel.has('Stop'), false);
    await panel.ask('Which rock?');
    assert.equal(panel.has('Ask'), false);
    await panel.press('Stop');
    assert.match(panel.runs[0], /^[0-9a-f]{32}$/);
    assert.deepEqual(panel.stops, [`POST /api/stops/${panel.runs[0]}`]);
    assert.ok(panel.text().includes(stoppedNote(false)), panel.text());
    assert.equal(panel.box().props.value, 'Which rock?');
    assert.equal(panel.has('Stop'), false);
    answer.give(late());
    await panel.view.settle();
    assert.doesNotMatch(panel.text(), /Too late/);
    panel.view.unmount();
  });

  it('is not pressed by the second click of a double click on Ask', async () => {
    const panel = await openPanel({ ask: () => held().promise });
    await panel.ask('Which rock?');
    await panel.press('Stop', 2);
    assert.deepEqual(panel.stops, []);
    panel.view.unmount();
  });

  it('says when it could not be confirmed, and the answer that still comes is shown', async () => {
    const answer = held();
    const panel = await openPanel({ ask: () => answer.promise, stop: () => Promise.reject(new TypeError('gone')) });
    await panel.ask('Which rock?');
    await panel.press('Stop');
    assert.ok(panel.text().includes(stopFailed(false)), panel.text());
    assert.equal(panel.has('Stop'), true);
    answer.give(reply(200, answered));
    await panel.view.settle();
    assert.ok(!panel.text().includes(STOP_FAILED), panel.text());
    assert.match(panel.text(), /The <b>answer<\/b>/);
    panel.view.unmount();
  });

  it('that comes too late leaves the answer to be shown', async () => {
    const answer = held();
    const panel = await openPanel({ ask: () => answer.promise, stop: () => reply(200, { state: 'finished' }) });
    await panel.ask('Which rock?');
    await panel.press('Stop');
    assert.doesNotMatch(panel.text(), /Stopped|Could not confirm/);
    answer.give(reply(200, answered));
    await panel.view.settle();
    assert.match(panel.text(), /The <b>answer<\/b>/);
    panel.view.unmount();
  });

  it('before anything left the page sends nothing', async () => {
    const checked = held();
    const panel = await openPanel({ check: () => checked.promise });
    await panel.ask('Which rock?');
    await panel.press('Stop');
    assert.ok(panel.text().includes(NOTHING_SENT), panel.text());
    checked.give({ model: local });
    await panel.view.settle();
    assert.equal(panel.posts.length, 0);
    assert.deepEqual(panel.stops, []);
    panel.view.unmount();
  });

  it('of the gateway, said in the reply itself, reads as stopped', async () => {
    const panel = await openPanel({ ask: () => reply(409, { error: 'Stopped by you.', stopped: true }) });
    await panel.ask('Which rock?');
    assert.ok(panel.text().includes(stoppedNote(false)), panel.text());
    assert.doesNotMatch(panel.text(), /Stopped by you/);
    panel.view.unmount();
  });

  it('leaves a question asked afterwards alone', async () => {
    const first = held();
    const second = held();
    const panel = await openPanel({ ask: (n) => (n === 1 ? first.promise : second.promise) });
    await panel.ask('Which rock?');
    await panel.press('Stop');
    await panel.press('Ask');
    assert.ok(!panel.text().includes(stoppedNote(false)), panel.text());
    first.give(late());
    await panel.view.settle();
    assert.equal(panel.has('Stop'), true);
    second.give(reply(200, answered));
    await panel.view.settle();
    assert.match(panel.text(), /The <b>answer<\/b>/);
    assert.doesNotMatch(panel.text(), /Too late/);
    panel.view.unmount();
  });

  it('of a paid question names the bill, and the model has to be picked again', async () => {
    const panel = await openPanel({ privacyClass: 'api_ok', ask: () => held().promise });
    const select = () => find(panel.view.tree, (e) => e.type === 'select');
    select().props.onChange({ target: { value: 'openai::big' } });
    panel.box().props.onChange({ target: { value: 'Which rock?' } });
    await panel.view.settle();
    await new Promise((done) => setTimeout(done, 500));
    await panel.view.settle();
    await panel.press('Ask big for this question');
    await panel.press('Stop');
    assert.ok(panel.text().includes(stoppedNote(true)), panel.text());
    assert.equal(select().props.value, '');
    panel.view.unmount();
  });

  it('is not what closing the panel does', async () => {
    const panel = await openPanel({ ask: () => held().promise });
    await panel.ask('Which rock?');
    panel.view.unmount();
    assert.deepEqual(panel.stops, []);
  });
});