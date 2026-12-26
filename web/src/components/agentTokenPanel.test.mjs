// The agent token form on the real panel, with a stand-in gateway. No real
// token: the values here are made up.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { answer, button, elements, find, gateway, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { AgentWorktreesPanel } = await import('./AgentWorktreesPanel.tsx');
const { needsDelegateDepthNote } = await import('./agentTokenForm.ts');

const TOKEN = 'hpa_stand_in_token';
const ISSUE = 'POST /api/principals/agents';
const NO_ANSWER = 'No answer. The token may have been made; check the list and revoke it.';
const READY = 'Token ready. Copy it now; it is shown once.';

const made = { token: TOKEN, principal: { id: 'p1' } };
const row = { id: 'p1', kind: 'agent', agent_id: 'reviewer', session_id: 'chat-1', active: true, expires_at: 1900000000 };
const chats = [{ id: 'chat-1', title: 'First' }, { id: 'chat-2', title: 'Second' }];
const lost = () => Promise.reject(new TypeError('lost'));
const LIST = 'GET /api/principals?with_counts=true';
/** The list answer around some rows. */
const listed = (rows, ended = 0) => ({ principals: rows, ended_not_shown: ended });

/** A gateway with one made-up agent; `more` replaces routes. */
const stand = (more = {}) =>
  gateway({
    [LIST]: () => listed([row]),
    'GET /api/worktrees/agents': () => ({ worktrees: [], device_claims: [] }),
    'GET /api/sessions': () => chats,
    [ISSUE]: () => answer(201, made),
    'DELETE /api/principals/p1': () => ({}),
    ...more,
  });

const status = (tree) => words(find(tree, (e) => e.props.role === 'status'));
const select = (tree) => find(tree, (e) => e.type === 'select' && words(e).includes('Choose a chat'));
const input = (tree, placeholder) => find(tree, (e) => e.type === 'input' && e.props.placeholder === placeholder);
const submitButton = (tree) => find(tree, (e) => e.type === 'button' && e.props.type === 'submit');
const shown = (tree) => elements(tree).some((e) => e.type === 'code' && words(e) === TOKEN);
const submit = (tree) => find(tree, (e) => e.type === 'form').props.onSubmit({ preventDefault() {} });
const type = (tree, placeholder, value) => input(tree, placeholder).props.onChange({ target: { value } });

async function open(more) {
  stand(more);
  const panel = mount(AgentWorktreesPanel);
  await panel.settle();
  return panel;
}

/** Fills the form (name, then a chat) and sends it. */
async function issue(panel, chat = 'chat-2') {
  type(await panel.settle(), 'e.g. code-reviewer', 'reviewer');
  if (chat) select(await panel.settle()).props.onChange({ target: { value: chat } });
  submit(await panel.settle());
  return panel.settle();
}

function clipboard(writeText) {
  Object.defineProperty(globalThis, 'navigator', { value: writeText ? { clipboard: { writeText } } : {}, configurable: true });
}

describe('a shown token', () => {
  it('blocks a new one until Dismiss, and says why', async () => {
    let posts = 0;
    const panel = await open({ [ISSUE]: () => (posts++, answer(201, made)) });
    let tree = await issue(panel);
    assert.ok(shown(tree));
    assert.equal(submitButton(tree).props.disabled, true);
    assert.match(words(tree), /To issue another token, first copy the one shown below and press Dismiss/);
    // A second press changes nothing, with the emptied name or a new one.
    submit(tree);
    type(await panel.settle(), 'e.g. code-reviewer', 'another');
    submit(await panel.settle());
    tree = await panel.settle();
    assert.ok(shown(tree));
    assert.equal(posts, 1);
    button(tree, 'Dismiss').props.onClick();
    tree = await panel.settle();
    assert.ok(!shown(tree));
    assert.equal(submitButton(tree).props.disabled, false);
    panel.unmount();
  });

  it('is not sent for twice while the first request is open', async () => {
    const reply = held();
    let posts = 0;
    const panel = await open({ [ISSUE]: () => (posts++, reply.promise) });
    const tree = await issue(panel);
    submit(tree);
    await panel.settle();
    assert.equal(posts, 1);
    reply.give(answer(201, made));
    await panel.settle();
    panel.unmount();
  });

  it('stays when only the reload of the list fails', async () => {
    const panel = await open({ [LIST]: (n) => (n === 0 ? listed([row]) : lost()) });
    const tree = await issue(panel);
    assert.ok(shown(tree));
    assert.match(words(tree), /The list of agents could not be reloaded/);
    assert.doesNotMatch(words(tree), /No answer\. The token may/);
    assert.ok(status(tree).startsWith(READY), status(tree));
    assert.match(status(tree), /could not be reloaded/);
    panel.unmount();
  });

  it('goes after a revoke only when the revoke was confirmed', async () => {
    for (const [reply, stays] of [
      [() => answer(500, { error: 'Not revoked.' }), true],
      [lost, true],
      [() => ({}), false],
    ]) {
      const asked = held();
      const panel = await open({ 'DELETE /api/principals/p1': () => asked.promise });
      let tree = await issue(panel);
      button(tree, 'Revoke (and its helpers)').props.onClick();
      tree = await panel.settle();
      assert.ok(shown(tree), 'still shown while the revoke is open');
      asked.give(reply());
      tree = await panel.settle();
      assert.equal(shown(tree), stays);
      panel.unmount();
    }
  });
});

describe('leaving the page', () => {
  /** Keeps what is written to the browser's storage. */
  function storage() {
    const written = [];
    const stores = ['localStorage', 'sessionStorage'];
    const before = stores.map((name) => globalThis[name]);
    for (const name of stores) {
      globalThis[name] = { getItem: () => null, setItem: (...a) => written.push(a), removeItem() {} };
    }
    return { written, restore: () => stores.forEach((name, i) => (globalThis[name] = before[i])) };
  }

  it('clears a shown token', async () => {
    const panel = await open();
    assert.ok(shown(await issue(panel)));
    panel.unmount();
    assert.ok(!shown(await panel.settle()));
  });

  // Left while the request is open, and while its answer is still being read.
  for (const when of ['before the answer', 'while the answer is read']) {
    it(`${when}: a token that arrives after is not shown or kept`, async () => {
      const store = storage();
      const arrives = held();
      let reads = 0;
      const panel = await open({ [LIST]: () => (reads++, listed([row])) });
      const stood = globalThis.fetch;
      globalThis.fetch = async (url, init) => {
        if (url !== '/api/principals/agents' || init?.method !== 'POST') return stood(url, init);
        if (when === 'before the answer') return arrives.promise;
        return { ok: true, status: 201, json: () => arrives.promise };
      };
      await issue(panel);
      const readsBefore = reads;
      panel.unmount();
      arrives.give(when === 'before the answer' ? new Response(JSON.stringify(made), { status: 201 }) : made);
      const tree = await panel.settle();
      assert.ok(!shown(tree));
      assert.equal(status(tree), '');
      assert.equal(reads, readsBefore);
      assert.deepEqual(store.written, []);
      store.restore();
    });
  }
});

describe('a revoke whose answer is lost', () => {
  const SAID = 'No answer. The token may still work; check the list.';

  it('says so in plain words, reads the list again and keeps the shown token', async () => {
    let reads = 0;
    const panel = await open({ 'DELETE /api/principals/p1': lost, [LIST]: () => (reads++, listed([row])) });
    let tree = await issue(panel);
    const before = reads;
    button(tree, 'Revoke (and its helpers)').props.onClick();
    tree = await panel.settle();
    assert.equal(status(tree), SAID);
    assert.ok(words(tree).includes(SAID));
    assert.equal(reads, before + 1);
    assert.ok(shown(tree));
    panel.unmount();
  });

  it('is still said when the list cannot be read either', async () => {
    const panel = await open({ 'DELETE /api/principals/p1': lost, [LIST]: (n) => (n === 0 ? listed([row]) : lost()) });
    button(panel.tree, 'Revoke (and its helpers)').props.onClick();
    const tree = await panel.settle();
    assert.ok(status(tree).startsWith(SAID), status(tree));
    assert.match(status(tree), /could not be reloaded/);
    panel.unmount();
  });
});

describe('an answer to the request that cannot be used', () => {
  for (const [how, reply, said] of [
    ['is lost', lost, NO_ANSWER],
    ['is a refusal', () => answer(403, { error: 'Not allowed.' }), 'Not allowed.'],
    ['has no token', () => answer(201, {}), 'The server did not return the token. It may have been made; check the list and revoke it.'],
  ]) {
    it(`${how}: says so and reads the list again`, async () => {
      let reads = 0;
      const panel = await open({ [ISSUE]: reply, [LIST]: () => (reads++, listed([row])) });
      const tree = await issue(panel);
      assert.equal(status(tree), said);
      assert.ok(words(tree).includes(said));
      assert.equal(reads, 2);
      panel.unmount();
    });
  }

  it('cannot be read: says the token may have been made', async () => {
    const panel = await open();
    const stood = globalThis.fetch;
    globalThis.fetch = async (url, init) =>
      url === '/api/principals/agents' && init?.method === 'POST' ? new Response('<html>', { status: 201 }) : stood(url, init);
    const tree = await issue(panel);
    assert.equal(status(tree), 'The answer could not be read. The token may have been made; check the list and revoke it.');
    panel.unmount();
  });
});

describe('which chat', () => {
  const sent = (bodies) => ({ [ISSUE]: () => answer(201, made) , ...bodies });

  it('is not chosen for you', async () => {
    let posts = 0;
    const panel = await open(sent({ [ISSUE]: () => (posts++, answer(201, made)) }));
    const tree = await issue(panel, null);
    assert.equal(select(tree).props.value, '');
    assert.equal(status(tree), 'Choose a chat.');
    assert.equal(posts, 0);
    panel.unmount();
  });

  it('sent is the one shown', async () => {
    const panel = await open();
    let body;
    const stood = globalThis.fetch;
    globalThis.fetch = async (url, init) => {
      if (init?.method === 'POST') body = JSON.parse(init.body);
      return stood(url, init);
    };
    select(await panel.settle()).props.onChange({ target: { value: 'chat-2' } });
    assert.equal(select(await panel.settle()).props.value, 'chat-2');
    await issue(panel, null);
    assert.equal(body.session_id, 'chat-2');
    panel.unmount();
  });

  it('missing after a reload is shown as missing and not replaced', async () => {
    let posts = 0;
    const panel = await open({
      'GET /api/sessions': (n) => (n === 0 ? chats : [chats[0]]),
      [ISSUE]: () => (posts++, answer(201, made)),
    });
    select(await panel.settle()).props.onChange({ target: { value: 'chat-2' } });
    button(await panel.settle(), 'Refresh').props.onClick();
    let tree = await panel.settle();
    assert.equal(select(tree).props.value, 'chat-2');
    assert.match(words(select(tree)), /Chat chat-2 \(no longer in the list\)/);
    tree = await issue(panel, null);
    assert.equal(status(tree), 'The chosen chat is no longer in the list. Choose a chat again.');
    assert.equal(posts, 0);
    panel.unmount();
  });

  it('typed by hand stays typed when the list of chats arrives', async () => {
    const arrives = held();
    stand({ 'GET /api/sessions': (n) => (n === 0 ? answer(500, {}) : arrives.promise) });
    const panel = mount(AgentWorktreesPanel);
    let tree = await panel.settle();
    type(tree, 'Paste chat session ID', 'typed-1');
    button(await panel.settle(), 'Refresh').props.onClick();
    arrives.give(chats);
    tree = await panel.settle();
    assert.equal(input(tree, 'Paste chat session ID').props.value, 'typed-1');
    assert.equal(select(tree).props.value, '(manual)');
    panel.unmount();
  });
});

describe('ended rows the list leaves out', () => {
  const LEFT_OUT = /Every agent token that still works is shown here\. Older ended tokens, sign-ins and phones that TOOL's list leaves out: /;

  it('are counted in plain words, and working agents are listed in the order given', async () => {
    const newer = { ...row, id: 'p2', agent_id: 'writer' };
    const ended = { ...row, id: 'p3', agent_id: 'gone', active: false };
    const panel = await open({ [LIST]: () => listed([newer, row, ended], 50) });
    const text = words(panel.tree);
    assert.match(text, LEFT_OUT);
    assert.match(text, /leaves out: 50\./);
    assert.ok(text.indexOf('writer') < text.indexOf('reviewer'), text);
    assert.doesNotMatch(text, /gone/);
    panel.unmount();
  });

  it('are no longer spoken for once the list cannot be read', async () => {
    const panel = await open({ [LIST]: (n) => (n === 0 ? listed([row], 5) : lost()) });
    assert.match(words(panel.tree), LEFT_OUT);
    button(panel.tree, 'Refresh').props.onClick();
    const text = words(await panel.settle());
    assert.match(text, /could not be reloaded/);
    assert.doesNotMatch(text, /Every agent token that still works is shown here/);
    panel.unmount();
  });

  it('are said to be uncounted when the answer gives no number', async () => {
    for (const ended of [undefined, null, '5']) {
      const panel = await open({ [LIST]: () => ({ principals: [row], ended_not_shown: ended }) });
      assert.match(words(panel.tree), /TOOL could not tell how many ended ones are not shown\./, String(ended));
      panel.unmount();
    }
  });

  it('are not mentioned when none is left out', async () => {
    const panel = await open();
    assert.doesNotMatch(words(panel.tree), LEFT_OUT);
    panel.unmount();
  });
});

describe('loading, failed and empty', () => {
  const NONE = /No active agent tokens yet/;

  it('are three states of the list of agents', async () => {
    const first = held();
    stand({ [LIST]: (n) => (n === 0 ? first.promise : listed([])) });
    const panel = mount(AgentWorktreesPanel);
    let tree = await panel.settle();
    assert.match(words(tree), /Reading the list of agent tokens/);
    assert.doesNotMatch(words(tree), NONE);
    first.give(answer(500, { error: 'Broken.' }));
    tree = await panel.settle();
    assert.match(words(tree), /it is not known whether any are active/);
    assert.match(words(tree), /could not be reloaded\. Broken\./);
    assert.doesNotMatch(words(tree), NONE);
    button(tree, 'Refresh').props.onClick();
    tree = await panel.settle();
    assert.match(words(tree), NONE);
    assert.doesNotMatch(words(tree), /could not be reloaded/);
    panel.unmount();
  });

  it('are three states of the list of chats', async () => {
    const first = held();
    stand({ 'GET /api/sessions': (n) => (n === 0 ? first.promise : []) });
    const panel = mount(AgentWorktreesPanel);
    let tree = await panel.settle();
    assert.match(words(tree), /Reading the list of chats/);
    first.give(answer(500, {}));
    tree = await panel.settle();
    assert.match(words(tree), /Could not read the list of chats/);
    button(tree, 'Refresh').props.onClick();
    tree = await panel.settle();
    assert.match(words(tree), /There are no chats yet/);
    panel.unmount();
  });
});

describe('what is read out', () => {
  const live = (e) => e.props.role === 'status' || e.props.role === 'alert' || e.props.role === 'log' || e.props['aria-live'];

  it('has one status region, there from the start, and the token is outside it', async () => {
    const panel = await open();
    assert.equal(elements(panel.tree).filter(live).length, 1);
    assert.equal(status(panel.tree), '');
    const tree = await issue(panel);
    const regions = elements(tree).filter(live);
    assert.equal(regions.length, 1);
    assert.equal(words(regions[0]), READY);
    assert.ok(shown(tree));
    panel.unmount();
  });

  it('says Copied only after the copy was made', async () => {
    const writing = held();
    clipboard(() => writing.promise);
    const panel = await open();
    let tree = await issue(panel);
    button(tree, 'Copy').props.onClick();
    tree = await panel.settle();
    assert.equal(status(tree), '');
    assert.ok(button(tree, 'Copy'));
    writing.give();
    tree = await panel.settle();
    assert.equal(status(tree), 'Copied');
    assert.ok(button(tree, 'Copied'));
    panel.unmount();
  });

  for (const [how, writeText] of [['is refused', () => Promise.reject(new Error('no'))], ['is not there', null]]) {
    it(`does not say Copied when the clipboard ${how}`, async () => {
      clipboard(writeText);
      const panel = await open();
      let tree = await issue(panel);
      button(tree, 'Copy').props.onClick();
      tree = await panel.settle();
      assert.match(status(tree), /Clipboard access is unavailable/);
      assert.ok(button(tree, 'Copy'));
      assert.ok(shown(tree));
      panel.unmount();
    });
  }
});

describe('words about the limits', () => {
  it('notes helper tokens ticked with depth 0', async () => {
    assert.equal(needsDelegateDepthNote(['agents.delegate'], '0'), true);
    assert.equal(needsDelegateDepthNote(['agents.delegate'], ''), true);
    assert.equal(needsDelegateDepthNote(['agents.delegate'], '1'), false);
    assert.equal(needsDelegateDepthNote(['tools.call'], '0'), false);
    const panel = await open();
    const box = () =>
      find(panel.tree, (e) => e.type === 'label' && words(e).startsWith('Create helper tokens'));
    elements(box()).find((e) => e.type === 'input').props.onChange();
    assert.match(words(await panel.settle()), /but helper depth is 0, so this agent cannot make helpers/);
    panel.unmount();
  });

  it('says what the call limit counts, the widest limit and an empty lifetime', async () => {
    const panel = await open();
    const text = words(panel.tree);
    assert.match(text, /Counts tool calls, sandboxed commands and outside API calls, its helpers' calls included/);
    assert.match(text, /making helpers are not counted/);
    assert.match(text, /Container \(widest\)/);
    assert.match(text, /Left empty: 60 minutes/);
    assert.match(text, /with at most its own rights/);
    panel.unmount();
  });
});
