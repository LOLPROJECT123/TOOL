// `/autocompact` against a stand-in for the gateway.
import assert from 'node:assert/strict';
import { afterEach, describe, it } from 'node:test';
import { button, elements, held as later, mount, words } from '../../mobile/shell/testing/screenStand.mjs';

const { autoCompactCommand, nextModel } = await import('./command.ts');
const { store } = await import('./api.ts');
const { useSlashCommands } = await import('../CommandMenu.tsx');

const real = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = real;
});

const PATH = '/api/sessions/s/autocompact';
const json = (body, status = 200) => new Response(JSON.stringify(body), { status });
const row = (enabled = null, limit_tokens = null) => ({ enabled, limit_tokens });
const PICKED = { provider: 'ollama', model_id: 'small' };
/** Windows by model; the chat's stored model is the one a read without a model gets. */
const WINDOWS = { stored: 100000, small: 16000 };

/** A chat's compaction; `put` answers a save and `read` a read in its place. */
function gateway({ own = row(), all = row(), paused = false, window, kind = 'exact', put, read, servers = {} } = {}) {
  const held = { own, paused, sent: [], paths: [], models: [], addresses: [] };
  globalThis.fetch = async (input, init) => {
    const url = new URL(String(input), 'http://gateway');
    held.paths.push(url.pathname);
    if (url.pathname !== PATH) return json({ error: 'no stand-in' }, 404);
    if (init?.method === 'PUT') {
      held.sent.push(JSON.parse(init.body));
      if (put) return put();
      held.own = held.sent.at(-1);
      if (held.own.enabled === true) held.paused = false;
      return new Response(null, { status: 204 });
    }
    const model = url.searchParams.get('model_id') ?? 'stored';
    held.models.push(model);
    const address = url.searchParams.get('endpoint');
    held.addresses.push(address);
    if (read) return read(held);
    const size = window === undefined ? (servers[address] ?? WINDOWS[model]) : window;
    const limits = [held.own.limit_tokens, all.limit_tokens].filter((n) => n !== null);
    return json({
      enabled: held.own.enabled ?? all.enabled ?? true,
      paused: held.paused,
      limit_tokens: limits.length ? Math.min(...limits) : null,
      chat: held.own,
      global: all,
      outlook: {
        state: size === null ? 'unknown_window' : 'ok',
        message: 'm',
        window: size === null ? { kind: 'unknown' } : { kind, value: size },
        threshold: size === null ? null : Math.min((size * 75) / 100, ...limits),
      },
    });
  };
  return held;
}

const run = async (args, model = PICKED) => (await autoCompactCommand('s', args, model)).said;

describe('/autocompact', () => {
  it('says whether it is on, at what percent of which model and whose setting that is', async () => {
    gateway();
    assert.equal(
      await run(''),
      'Automatic compaction is on for this chat (the usual setting); it starts at 75% of the window of small (12,000 tokens).',
    );
    gateway({ all: row(false, 4000) });
    assert.equal(
      await run(''),
      'Automatic compaction is off for this chat (the setting for all chats); when on, it starts at 25% of the window of small (4,000 tokens, by the limit for all chats).',
    );
    gateway({ kind: 'estimated', own: row(null, 100) });
    assert.match(await run(''), /it starts at less than 1% of the window of small/);
    gateway({ kind: 'estimated' });
    assert.match(await run(''), /it starts at about 75% of the window of small/);
    gateway({ own: row(null, 40) });
    assert.match(await run(''), /at less than 1% of the window of small/);
  });

  it('takes the percent of the model picked now, not of the one stored with the chat', async () => {
    const held = gateway();
    assert.match(await run('50'), /Saved as a limit of 8,000 tokens .*at 50% of the window of small/);
    assert.deepEqual([...new Set(held.models.filter((m) => m !== 'stored'))], ['small']);
    assert.deepEqual(held.sent, [row(null, 8000)]);
  });

  it('asks about the model at its address, so two servers show their own windows', async () => {
    // Made-up ports: nothing listens, the stand-in answers.
    const [one, two] = ['http://127.0.0.1:1/v1', 'http://127.0.0.1:2/v1'];
    const at = (endpoint) =>
      nextModel({ autoUnknown: false, pinUnread: false, autoOn: false }, null, { ...PICKED, endpoint });
    const held = gateway({ servers: { [one]: 32000, [two]: 64000 } });
    assert.match(await run('', at(one)), /\(24,000 tokens\)/);
    assert.match(await run('', at(two)), /\(48,000 tokens\)/);
    assert.match(await run('', at(undefined)), /\(12,000 tokens\)/);
    assert.deepEqual(held.addresses, [one, two, null]);
    assert.match(await run('50', at(two)), /limit of 32,000 tokens/);
    assert.deepEqual(held.sent, [row(null, 32000)]);
  });

  it('sets no percent when the model of the next message is not known', async () => {
    for (const [chat, picked, why] of [
      [{ autoUnknown: false, pinUnread: false, autoOn: true }, null, /Automatic has not picked a model/],
      [{ autoUnknown: true, pinUnread: false, autoOn: false }, null, /whether this chat is on Automatic/],
      [{ autoUnknown: false, pinUnread: true, autoOn: false }, null, /pinned model could not be read/],
    ]) {
      const model = nextModel(chat, picked, PICKED);
      const held = gateway();
      const answer = await autoCompactCommand('s', '50', model);
      assert.match(answer.said, why);
      assert.match(answer.said, /Nothing was changed\./);
      assert.equal(answer.failed, true);
      assert.deepEqual(held.paths, []);
      assert.match(await run('', model), why);
      assert.match(await run('off', model), /^Saved\. Automatic compaction is off/);
    }
  });

  it('turns it on and off and keeps the limit, then says what is held', async () => {
    const held = gateway({ own: row(null, 8000) });
    assert.match(await run('off'), /^Saved\. Automatic compaction is off for this chat \(this chat's own setting\)/);
    assert.match(await run('ON'), /^Saved\. Automatic compaction is on/);
    assert.deepEqual(held.sent, [row(false, 8000), row(true, 8000)]);
    assert.deepEqual([...new Set(held.paths)], [PATH]);
  });

  it('says that a paused chat is off once turned off, whosever off it was', async () => {
    for (const [own, all] of [[row(), row()], [row(true), row()], [row(), row(false)], [row(false), row(false)]]) {
      gateway({ own, all, paused: true });
      assert.match(await run('off'), /^Saved\. Automatic compaction is off for this chat .*and paused because you put messages back/);
    }
  });

  it('says when a percent ends the pause', async () => {
    gateway({ own: row(true), paused: true });
    assert.match(await run('50'), /also ends the pause.*is on for this chat/);
    gateway({ own: row(), paused: true });
    const said = await run('50');
    assert.doesNotMatch(said, /ends the pause/);
    assert.match(said, /is paused for this chat/);
  });

  it('says when the percent asked is later than it can start', async () => {
    gateway();
    assert.match(await run('80'), /75% is the latest possible here\./);
    gateway();
    assert.doesNotMatch(await run('75'), /latest possible/);
  });

  it('keeps what another tab changed, and stops when that paused the chat', async () => {
    let reads = 0;
    const other = gateway({
      read: (held) => {
        reads += 1;
        if (reads === 2) held.own = row(null, 3000);
        return json({
          enabled: true,
          paused: false,
          limit_tokens: held.own.limit_tokens,
          chat: held.own,
          global: row(),
          outlook: { state: 'ok', message: 'm', window: { kind: 'exact', value: 16000 }, threshold: 3000 },
        });
      },
    });
    await run('off');
    assert.deepEqual(other.sent, [row(false, 3000)]);
    let first = true;
    const put = gateway({
      read: () => {
        const paused = !first;
        first = false;
        const outlook = { state: 'ok', message: 'm', window: { kind: 'exact', value: 16000 }, threshold: 12000 };
        return json({ enabled: true, paused, limit_tokens: null, chat: row(true), global: row(), outlook });
      },
    });
    assert.match(await run('on'), /^Could not turn on shortening .*put back in the meantime/);
    assert.deepEqual(put.sent, []);
  });

  it('refuses anything else with the range, and asks the gateway nothing', async () => {
    const held = gateway();
    for (const args of ['0', '86', '1000', '-5', '12.5', 'maybe', 'on now']) {
      assert.match(await run(args), /a percent from 1 to 85\. Nothing was changed\./, args);
    }
    assert.deepEqual(held.paths, []);
  });

  it('sets no percent without a window', async () => {
    const held = gateway({ window: null });
    assert.match(await run(''), /is on for this chat .*window size of small is not known/);
    assert.match(await run('50'), /percent cannot be set\. Nothing was changed\./);
    assert.deepEqual(held.sent, []);
  });

  it('never claims a change that was refused or not confirmed', async () => {
    gateway({ put: () => json({ error: 'Session not found' }, 404) });
    assert.match(await run('off'), /^Could not turn off shortening for this chat\./);
    gateway({
      put: () => {
        throw new TypeError('network');
      },
    });
    assert.match(await run('off'), /^Could not confirm that shortening was turned off for this chat\./);
    gateway({ put: () => json({ error: 'broke' }, 500) });
    assert.match(await run('40'), /^Could not confirm that the shortening limit was saved/);
  });

  it('never calls what it cannot read off', async () => {
    for (const read of [() => json({ error: 'no' }, 500), () => json({})]) {
      const held = gateway({ read });
      for (const args of ['', 'on']) {
        const said = await run(args);
        assert.match(said, /Could not read/, said);
        assert.doesNotMatch(said, /is off/);
      }
      assert.deepEqual(held.sent, []);
    }
  });

  it('has an open panel read the chat again', async () => {
    gateway();
    let again = 0;
    const leave = store.view('s', { failed: () => {}, again: () => void (again += 1) });
    await run('');
    assert.equal(again, 0);
    await run('off');
    assert.equal(again, 1);
    leave();
  });
});

/** The message box with the menu: `type` and `send` act as the owner does. */
async function box(options = {}) {
  const compaction = gateway(options);
  const under = globalThis.fetch;
  globalThis.fetch = async (input, init) => {
    if (input !== '/api/commands/parse') return under(input, init);
    const { text } = JSON.parse(init.body);
    return json({ kind: 'command', name: 'autocompact', args: text.replace('/autocompact', '').trim(), available: true });
  };
  const page = { text: '', sid: 's', sent: [], gateway: compaction };
  let slash;
  const view = mount(() => {
    slash = useSlashCommands({
      text: page.text,
      setText: (next) => (page.text = next),
      sessionId: page.sid,
      running: false,
      send: () => page.sent.push(page.text),
      actions: {},
      model: PICKED,
    });
    return slash.menu;
  });
  const settle = async () => {
    await view.settle();
    view.rerender();
    await view.settle();
  };
  page.type = async (text) => {
    page.text = text;
    await settle();
  };
  page.open = async (sid) => {
    page.sid = sid;
    await settle();
  };
  page.send = async () => {
    const sending = slash.submit();
    await settle();
    return { sending };
  };
  page.settle = settle;
  page.queued = async () => {
    slash.sent();
    await settle();
  };
  page.tree = () => view.tree;
  page.shown = () => words(elements(view.tree).filter((e) => e.props.role === 'status'));
  page.leave = () => view.unmount();
  await settle();
  return page;
}

describe('/autocompact under the message box', () => {
  it('stays while the owner types, goes with the next sent text, and sends nothing to a model', async () => {
    const page = await box();
    await page.type('/autocompact off');
    await (await page.send()).sending;
    await page.settle();
    assert.match(page.shown(), /Saved\. Automatic compaction is off/);
    assert.equal(page.text, '');
    assert.deepEqual(page.sent, []);
    await page.type('next');
    assert.match(page.shown(), /Saved\./);
    await (await page.send()).sending;
    await page.type('');
    assert.doesNotMatch(page.shown(), /Saved\./);
    page.leave();
  });

  it('is gone after a chat change, and can be closed', async () => {
    const page = await box();
    await page.type('/autocompact off');
    await (await page.send()).sending;
    await page.open('other');
    assert.doesNotMatch(page.shown(), /Saved\./);
    await page.open('s');
    assert.doesNotMatch(page.shown(), /Saved\./);
    await page.type('/autocompact on');
    await (await page.send()).sending;
    await page.settle();
    button(page.tree(), 'Close').props.onClick();
    await page.settle();
    assert.doesNotMatch(page.shown(), /Saved\./);
    page.leave();
  });

  it('waits in its own chat when it arrives after a chat change, with words typed meanwhile', async () => {
    const answer = later();
    const page = await box({ put: () => answer.promise });
    await page.type('/autocompact off');
    const { sending } = await page.send();
    await page.open('other');
    await page.type('words');
    answer.give(json({ error: 'broke' }, 500));
    await sending;
    await page.settle();
    assert.doesNotMatch(page.shown(), /Could not confirm/);
    assert.equal(page.text, 'words');
    await page.open('s');
    assert.match(page.shown(), /Could not confirm/);
    page.leave();
  });

  it('keeps each chat its own answer, whatever is sent or answered in another', async () => {
    const answer = later();
    const page = await box({ put: () => answer.promise });
    await page.type('/autocompact off');
    const { sending } = await page.send();
    await page.open('other');
    answer.give(json({ error: 'broke' }, 500));
    await sending;
    await page.type('/autocompact');
    await (await page.send()).sending;
    await page.settle();
    assert.match(page.shown(), /Could not read/);
    assert.doesNotMatch(page.shown(), /Could not confirm/);
    await page.type('words');
    await (await page.send()).sending;
    await page.open('s');
    assert.match(page.shown(), /Could not confirm/);
    page.leave();
  });

  it('drops an answer once the panel saves a change for that chat', async () => {
    const page = await box();
    await page.type('/autocompact off');
    await (await page.send()).sending;
    await page.settle();
    const save = (sid) => store.save(sid, { action: 'choice', failed: 'No', lost: 'Lost' }, async () => {});
    await save('other');
    await page.settle();
    assert.match(page.shown(), /Saved\./);
    await save('s');
    await page.settle();
    assert.doesNotMatch(page.shown(), /Saved\./);
    page.leave();
  });

  it('drops an answer when words go straight into the queue', async () => {
    const page = await box();
    await page.type('/autocompact off');
    await (await page.send()).sending;
    await page.settle();
    await page.queued();
    assert.match(page.shown(), /Saved\./, 'nothing was typed, so nothing was sent');
    await page.type('next');
    await page.queued();
    assert.doesNotMatch(page.shown(), /Saved\./);
    page.leave();
  });

  it('puts a failed or misspelled command back, and says when one is still running', async () => {
    const page = await box();
    await page.type('/autocompact of');
    await (await page.send()).sending;
    await page.settle();
    assert.equal(page.text, '/autocompact of');
    assert.match(page.shown(), /Nothing was changed\./);
    page.leave();

    const answer = later();
    const slow = await box({ put: () => answer.promise });
    await slow.type('/autocompact off');
    const first = await slow.send();
    await slow.type('/autocompact on');
    await (await slow.send()).sending;
    await slow.settle();
    assert.match(slow.shown(), /still being carried out/);
    assert.equal(slow.text, '/autocompact on');
    assert.equal(slow.gateway.sent.length, 1);
    answer.give(new Response(null, { status: 204 }));
    await first.sending;
    slow.leave();
  });
});
