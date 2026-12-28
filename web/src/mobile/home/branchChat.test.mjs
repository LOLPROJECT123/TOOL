import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { describe, it } from 'node:test';
import { requestBranchChat } from './branchChat.ts';
import { elements, find, mount, words } from '../shell/testing/screenStand.mjs';

Object.assign(globalThis.window, { setInterval: () => 0, clearInterval: () => {} });
// The message box also uses a layout effect, which the stand lacks.
registerHooks({
  resolve(specifier, context, next) {
    if (specifier !== 'react') return next(specifier, context);
    const code = 'export const createElement = (type, props) => ({ type, props: props ?? {} }); const r = globalThis.standInReact; export default r; export const { useState, useRef, useEffect, useCallback, useMemo, useSyncExternalStore, useId } = r; export const useLayoutEffect = r.useEffect;';
    return { url: `data:text/javascript,${encodeURIComponent(code)}`, shortCircuit: true };
  },
});
const { useChat } = await import('./useChat.ts');
const { HomeScreen } = await import('./HomeScreen.tsx');
const { AutoCompactPanel } = await import('../../components/autocompact/AutoCompactPanel.tsx');

const UNREAD = 'The chat may have been copied, but the answer could not be read. Look at your chat list.';

function jsonResponse(body, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

describe('requestBranchChat', () => {
  it('sends a named branch request with trimmed label and returns session and branchId', async () => {
    const calls = [];
    const session = { id: 'branch-1', title: 'Side exploration' };
    const fetchMock = async (url, init) => {
      calls.push({ url, init });
      return jsonResponse({ session, branch_id: 'branch-1' }, 200);
    };

    const result = await requestBranchChat('sess/with spaces', '  Side exploration  ', fetchMock);

    assert.deepEqual(calls, [
      {
        url: '/api/sessions/sess%2Fwith%20spaces/branch',
        init: {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ label: 'Side exploration' }),
        },
      },
    ]);
    assert.deepEqual(result, { ok: true, session, branchId: 'branch-1', notes: [] });
  });

  it('forwards non-empty string notes from the gateway response', async () => {
    const session = { id: 'branch-notes', title: 'With notes' };
    const fetchMock = async () =>
      jsonResponse(
        {
          session,
          branch_id: 'branch-notes',
          notes: ['Skills are off in the copy.', '   ', 42, null, 'A reply in progress was not copied.'],
        },
        200,
      );

    const result = await requestBranchChat('sess-1', 'With notes', fetchMock);
    assert.deepEqual(result, {
      ok: true,
      session,
      branchId: 'branch-notes',
      notes: ['Skills are off in the copy.', 'A reply in progress was not copied.'],
    });
  });

  it('sends an empty JSON body when name is empty or whitespace', async () => {
    const calls = [];
    const session = { id: 'branch-2', title: 'Branch of Chat' };
    const fetchMock = async (url, init) => {
      calls.push({ url, init });
      return jsonResponse({ session, branch_id: 'branch-2' }, 200);
    };

    const result = await requestBranchChat('sess-1', '   ', fetchMock);

    assert.deepEqual(calls, [
      {
        url: '/api/sessions/sess-1/branch',
        init: {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: '{}',
        },
      },
    ]);
    assert.deepEqual(result, { ok: true, session, branchId: 'branch-2', notes: [] });
  });

  it('returns an error without calling fetch when there is no open chat', async () => {
    let called = false;
    const fetchMock = async () => {
      called = true;
      return jsonResponse({});
    };

    for (const id of [null, undefined, '', '   ']) {
      const result = await requestBranchChat(id, 'Copy', fetchMock);
      assert.deepEqual(result, { ok: false, problem: 'Open or start a chat first.' });
    }
    assert.equal(called, false);
  });

  it('surfaces server JSON error messages for non-2xx responses', async () => {
    const fetchMock = async () => jsonResponse({ error: 'Name is too long.' }, 400);
    const result = await requestBranchChat('sess-1', 'x', fetchMock);
    assert.deepEqual(result, { ok: false, problem: 'Name is too long.' });
  });

  it('falls back to status code message for non-JSON error responses', async () => {
    const fetchMock = async () => new Response('Not Found', { status: 404 });
    const result = await requestBranchChat('sess-1', 'Copy', fetchMock);
    assert.deepEqual(result, { ok: false, problem: 'The chat could not be copied (404).' });
  });

  it('says a copy may exist after a server error without the gateway\'s words', async () => {
    for (const [status, body] of [[500, 'Internal Server Error'], [502, ''], [503, '{}']]) {
      const result = await requestBranchChat('sess-1', 'Copy', async () => new Response(body, { status }));
      assert.deepEqual(result, {
        ok: false,
        problem: `The chat may have been copied: the server failed (${status}). Look at your chat list.`,
        mayExist: true,
      });
    }
  });

  it('says a success that cannot be read may have left a copy', async () => {
    for (const answer of [() => new Response('garbled', { status: 200 }), () => jsonResponse({ branch_id: 'b' })]) {
      const result = await requestBranchChat('sess-1', 'x', async () => answer());
      assert.deepEqual(result, { ok: false, problem: UNREAD, mayExist: true });
    }
    const lost = await requestBranchChat('sess-1', 'x', async () => {
      throw new TypeError('lost');
    });
    assert.equal(lost.mayExist, true);
    const refused = await requestBranchChat('sess-1', 'x', async () => jsonResponse({ error: 'Name is too long.' }, 400));
    assert.equal(refused.mayExist, undefined);
  });

  it('rejects malformed 200 payloads missing session or branch_id', async () => {
    const missingSession = await requestBranchChat('sess-1', '', async () =>
      jsonResponse({ branch_id: 'branch-1' }, 200),
    );
    assert.deepEqual(missingSession, { ok: false, problem: UNREAD, mayExist: true });

    const badSessionId = await requestBranchChat('sess-1', '', async () =>
      jsonResponse({ session: { id: 123 }, branch_id: 'branch-1' }, 200),
    );
    assert.deepEqual(badSessionId, { ok: false, problem: UNREAD, mayExist: true });

    const missingBranchId = await requestBranchChat('sess-1', '', async () =>
      jsonResponse({ session: { id: 'branch-1' } }, 200),
    );
    assert.deepEqual(missingBranchId, { ok: false, problem: UNREAD, mayExist: true });

    const emptyBranchId = await requestBranchChat('sess-1', '', async () =>
      jsonResponse({ session: { id: 'branch-1' }, branch_id: '' }, 200),
    );
    assert.deepEqual(emptyBranchId, { ok: false, problem: UNREAD, mayExist: true });

    const whitespaceIds = await requestBranchChat('sess-1', '', async () =>
      jsonResponse({ session: { id: '   ' }, branch_id: '   ' }, 200),
    );
    assert.deepEqual(whitespaceIds, { ok: false, problem: UNREAD, mayExist: true });

    const whitespaceSessionId = await requestBranchChat('sess-1', '', async () =>
      jsonResponse({ session: { id: '   ' }, branch_id: 'branch-1' }, 200),
    );
    assert.deepEqual(whitespaceSessionId, { ok: false, problem: UNREAD, mayExist: true });

    const whitespaceBranchId = await requestBranchChat('sess-1', '', async () =>
      jsonResponse({ session: { id: 'branch-1' }, branch_id: '   ' }, 200),
    );
    assert.deepEqual(whitespaceBranchId, { ok: false, problem: UNREAD, mayExist: true });

    const mismatchedIds = await requestBranchChat('sess-1', '', async () =>
      jsonResponse({ session: { id: 'branch-1' }, branch_id: 'branch-2' }, 200),
    );
    assert.deepEqual(mismatchedIds, { ok: false, problem: UNREAD, mayExist: true });
  });

  it('catches network rejections cleanly', async () => {
    const fetchMock = async () => {
      throw new TypeError('Failed to fetch');
    };
    const result = await requestBranchChat('sess-1', 'Copy', fetchMock);
    assert.equal(result.ok, false);
    assert.match(result.problem, /Could not reach the gateway/);
  });
});

/** The real chat of an open chat "a"; `command` is what the typed text is read as. */
async function chatWith(command, branchAnswer = () => jsonResponse({})) {
  const real = globalThis.fetch;
  globalThis.fetch = async (input) => {
    const path = String(input).split('?')[0];
    if (path === '/api/commands/parse') return jsonResponse({ kind: 'command', available: true, ...command });
    if (path.endsWith('/branch')) return branchAnswer();
    if (path === '/api/settings/local-only') return jsonResponse({ enabled: false, airplane: false });
    if (path === '/api/discovery') return jsonResponse({ local_models: [] });
    if (path.endsWith('/events')) return jsonResponse([]);
    return jsonResponse({ pin: null, error: 'no stand-in' }, path === '/api/model-picker/pin' ? 200 : 404);
  };
  const seen = { listReads: 0, opened: null };
  const view = mount(() =>
    useChat({
      chatId: seen.opened ?? 'a',
      chatPrivacy: null,
      setChatId: (id) => (seen.opened = id),
      reachable: true,
      onListChanged: () => seen.listReads++,
      showList: () => {},
      showModels: () => {},
      notHere: () => {},
    }),
  );
  await view.settle();
  view.tree.changePrompt(`/${command.name}`);
  await view.settle();
  await view.tree.slash.submit();
  await view.settle();
  view.unmount();
  globalThis.fetch = real;
  return { chat: view.tree, seen };
}

describe('the phone chat', () => {
  it('reads the chat list again when a copy may exist', async () => {
    const { seen } = await chatWith({ name: 'branch', args: '' }, () => new Response('garbled'));
    assert.equal(seen.listReads, 1);
    assert.equal(seen.opened, null);
    const refused = await chatWith({ name: 'branch', args: '' }, () => jsonResponse({ error: 'No.' }, 400));
    assert.equal(refused.seen.listReads, 0);
  });

  it('sends /approvals to where they are reviewed', async () => {
    const { chat } = await chatWith({ name: 'approvals' });
    assert.match(chat.error, /Review approvals/);
  });
});

/** The home screen around a stand-in chat. */
const home = (chat, sessions, chatId = 'b') => {
  const nothing = () => {};
  const view = mount(() =>
    HomeScreen({
      chat: {
        ready: true, lockUnknown: false, gatewayLock: 'off', airplane: 'off', effective: { level: 'api_ok', name: 'API allowed' },
        privacy: 'api_ok', lockWarn: false, auto: { mode: 'fixed', effort: 'auto', unknown: false }, autoOn: false, picked: null,
        pinModel: null, pinUnread: false, selected: { provider: 'ollama', model_id: 'small', label: 'Small' }, error: null,
        readLock: nothing, prompt: '', ...chat,
      },
      chatId, sessions, sessionsProblem: null, openChat: nothing, showList: nothing, showRecents: nothing,
      modelsOpen: true, setModelsOpen: nothing, openTask: null, active: true, homeVisit: 0, reachable: true, signedOut: false,
    }),
  );
  return view;
};
const pill = (view) => words(find(view.tree, (e) => e.type === 'button' && e.props.className === 'm-pill'));

describe('the home screen', () => {
  it('does not call an open chat "API allowed" when the list lacks it', async () => {
    const shown = async (chat, sessions, chatId) => {
      const view = home(chat, sessions, chatId);
      await view.settle();
      const badge = pill(view);
      view.unmount();
      return badge;
    };
    const other = { id: 'a', title: 'Other', privacy_class: 'api_ok' };
    for (const sessions of [[], null, [other]]) assert.equal(await shown({}, sessions), 'Level not known');
    assert.equal(await shown({}, [{ id: 'b', title: 'Copy', privacy_class: 'api_ok' }]), 'API allowed');
    // No chat is open: the level is the page's own.
    assert.equal(await shown({}, [], null), 'API allowed');
    // Stricter words are still true of a chat that is not listed.
    for (const chat of [{ effective: { level: 'local_only' } }, { airplane: 'on' }, { gatewayLock: 'on' }, { ready: false }]) {
      assert.notEqual(await shown(chat, []), 'Level not known', JSON.stringify(chat));
    }
  });

  it('gives the long-chat panel no model when the pin or Automatic was not read', async () => {
    for (const [chat, named] of [[{}, 'small'], [{ pinUnread: true }, undefined], [{ auto: { mode: 'fixed', effort: 'auto', unknown: true } }, undefined]]) {
      const view = home(chat, []);
      await view.settle();
      find(view.tree, (e) => e.type === 'button' && words(e) === 'Long chats: shorten automatically').props.onClick();
      await view.settle();
      const panel = elements(view.tree).find((e) => e.type === AutoCompactPanel);
      assert.equal(panel.props.modelId, named);
      assert.equal(panel.props.provider, named && 'ollama');
      view.unmount();
    }
  });
});
