// The three levels as the pages name them, the lock's words, and where each page
// sends a level and writes the lock.

import assert from 'node:assert/strict';
import fs from 'node:fs';
import { registerHooks } from 'node:module';
import { describe, it } from 'node:test';
import { answer, elements, gateway, mount, words } from '../mobile/shell/testing/screenStand.mjs';
import {
  AGAIN_HINT, CHOOSE_HINT, LOCK_RULES, LOCK_WORDS, NEW_CHAT_HINT, OFFERED, START_NEW_HINT, badgeWords, chatNote, choiceName, headerBadge, levelName,
  levelOf, lockStateOf, refusalHint, sendAs, shortName, stricter, untickedLevel,
} from './privacyLevel.ts';

// The Codex view imports React's default export and a terminal that is not looked at here.
const stub = (code) => ({ url: `data:text/javascript,${encodeURIComponent(code)}`, shortCircuit: true });
registerHooks({
  resolve(specifier, context, next) {
    if (specifier === 'react') return stub('export default {}; export const { useState, useEffect, useCallback, useRef } = globalThis.standInReact;');
    if (specifier.endsWith('/CodexTerminalDrawer')) return stub('export const CodexTerminalDrawer = () => null;');
    return next(specifier, context);
  },
});
const { CodexWorkspaceView } = await import('./CodexWorkspaceView.tsx');
const { EvalArenaPanel } = await import('./EvalArenaPanel.tsx');

const source = (path) => fs.readFileSync(new URL(path, import.meta.url), 'utf8');

describe('the levels', () => {
  const ORDER = ['local_only', 'fleet', 'self_hosted', 'api_ok'];

  it('are offered strictest first, without linked devices', () => {
    assert.deepEqual(OFFERED, ['local_only', 'self_hosted', 'api_ok']);
    assert.deepEqual(OFFERED.map((level) => choiceName(level)), [
      'Local Only (this computer)',
      'My own computers (this computer and your home network)',
      'API allowed (BYOK)',
    ]);
  });

  it('take the stricter of two', () => {
    ORDER.forEach((a, i) => ORDER.forEach((b, j) => assert.equal(stricter(a, b), ORDER[Math.min(i, j)], `${a} ${b}`)));
  });

  it('count an unknown word as Local Only, and do not name it as a level', () => {
    for (const word of ['Standard', '', undefined, null, 7, 'api-ok']) {
      assert.equal(levelOf(word), 'local_only', String(word));
      assert.equal(levelName(word), 'Privacy unknown');
      assert.equal(shortName(word), 'Privacy unknown');
      assert.equal(stricter(word, 'api_ok'), 'local_only');
    }
    assert.equal(badgeWords('local_only', 'off', 'Standard'), 'Privacy unknown');
    assert.equal(badgeWords('local_only', 'on', 'Standard'), 'Local Only lock on');
    for (const chat of [undefined, null, 'api_ok']) assert.equal(badgeWords('local_only', 'off', chat), 'Local Only');
  });

  it('read a word as the gateway does: spaces and capitals do not matter', () => {
    assert.equal(levelOf(' API_OK '), 'api_ok');
    assert.equal(levelOf('Self_Hosted'), 'self_hosted');
    assert.equal(levelName('Local_Only '), 'Local Only');
  });

  it('untick "Local Only" back to the level before, else to the own computers', () => {
    assert.equal(untickedLevel('api_ok'), 'api_ok');
    assert.equal(untickedLevel('self_hosted'), 'self_hosted');
    assert.equal(untickedLevel(null), 'self_hosted');
  });

  it('say what a stored "fleet" does', () => {
    assert.equal(levelName('fleet'), 'Linked devices: this computer until devices can be linked');
  });
});

describe('the lock', () => {
  it('is on or off only where the gateway says so', () => {
    assert.equal(lockStateOf({ enabled: true }), 'on');
    assert.equal(lockStateOf({ enabled: false }), 'off');
    for (const answer of [null, undefined, {}, { enabled: 'false' }, 'off']) assert.equal(lockStateOf(answer), 'unreadable');
    assert.deepEqual(LOCK_WORDS, { loading: 'Unknown — treating as on', on: 'On', off: 'Off', unreadable: 'Unknown — treating as on' });
  });

  it('holds what is sent to this computer unless it is known to be off, and is named on the badge', () => {
    for (const lock of ['loading', 'off', 'unreadable', 'on']) {
      for (const level of OFFERED) {
        assert.equal(sendAs(level, lock), lock === 'off' ? level : 'local_only', `${lock} ${level}`);
        for (const airplane of ['loading', 'unreadable']) assert.equal(sendAs(level, lock, airplane), 'local_only', `${lock} ${airplane} ${level}`);
        assert.equal(badgeWords(level, lock), lock === 'on' ? 'Local Only lock on' : levelName(level), `${lock} ${level}`);
      }
    }
  });

  it('is said at the control, as is a chat that stays stricter', () => {
    assert.equal(chatNote('api_ok', 'api_ok', 'on'), LOCK_RULES);
    assert.match(chatNote('api_ok', 'local_only', 'off'), /started as Local Only \(this computer\) and stays so/);
    assert.match(chatNote('self_hosted', 'fleet', 'off'), /Linked devices/);
    for (const [chosen, chat] of [['local_only', 'api_ok'], ['api_ok', 'api_ok'], ['api_ok', undefined]]) {
      assert.equal(chatNote(chosen, chat, 'off'), null, `${chosen} ${chat}`);
    }
  });
});

describe('the line under a refusal', () => {
  const refused = (destination, level = 'local_only') => ({ class: level, destination });
  const home = refused('your_network');

  it('is only for an address on the home network', () => {
    for (const destination of ['this_computer', 'internet', undefined]) {
      for (const lock of ['on', 'off']) assert.equal(refusalHint(refused(destination), lock, 'local_only'), null, destination);
    }
    assert.equal(refusalHint(refused('your_network', 'self_hosted'), 'off', 'local_only'), null);
    assert.equal(refusalHint(undefined, 'off', 'local_only'), null);
  });

  it('says how to choose the level where Local Only is chosen', () => {
    assert.equal(NEW_CHAT_HINT, 'Choose My own computers, then start a new chat.');
    for (const chat of ['self_hosted', 'api_ok']) {
      assert.equal(refusalHint(home, 'off', 'local_only', chat), CHOOSE_HINT, chat);
    }
    for (const chat of ['local_only', 'fleet', 'Standard', undefined]) {
      assert.equal(refusalHint(home, 'off', 'local_only', chat), NEW_CHAT_HINT, String(chat));
    }
    assert.equal(refusalHint(refused('your_network', 'fleet'), 'off', 'local_only'), NEW_CHAT_HINT);
  });

  it('does not ask for a level that is already chosen', () => {
    for (const chosen of ['self_hosted', 'api_ok']) {
      for (const chat of ['self_hosted', 'api_ok']) assert.equal(refusalHint(home, 'off', chosen, chat), AGAIN_HINT, chat);
      for (const chat of ['local_only', 'fleet', undefined]) {
        assert.equal(refusalHint(home, 'off', chosen, chat), START_NEW_HINT, String(chat));
      }
    }
    assert.equal(AGAIN_HINT, 'Send it again.');
    assert.equal(START_NEW_HINT, 'Start a new chat.');
  });

  it('adds nothing while the lock is on, whose sentence names it, or cannot be told', () => {
    for (const chosen of OFFERED) {
      for (const lock of ['on', 'unreadable', 'loading']) assert.equal(refusalHint(home, lock, chosen, 'api_ok'), null, `${lock} ${chosen}`);
    }
  });
});

describe('the header badge', () => {
  it('names outside providers only where the lock is known to be off', () => {
    assert.equal(headerBadge('api_ok', 'off'), 'Local + BYOK API');
    for (const lock of ['loading', 'unreadable']) {
      assert.equal(headerBadge('api_ok', lock), 'Unknown — treating as on', lock);
      assert.equal(headerBadge('self_hosted', lock), 'Unknown — treating as on', lock);
      assert.equal(headerBadge('local_only', lock), 'Local Only', lock);
    }
    assert.equal(headerBadge('local_only', 'on'), 'Local Only lock on');
    assert.equal(headerBadge('local_only', 'off', 'weird'), 'Privacy unknown');
  });

  it("is what the full layout's header shows", () => {
    assert.match(source('../App.tsx'), /\{headerBadge\(usedLevel, lockState, chatLevel, airplane\)\}/);
    assert.doesNotMatch(source('../App.tsx'), /'Local \+ BYOK API'/);
  });
});

describe('the note about a chat with an unknown level', () => {
  it('says that it counts as Local Only, whatever is chosen', () => {
    for (const chosen of OFFERED) {
      assert.equal(chatNote(chosen, 'weird', 'off'), "This chat's privacy level is unknown, so it counts as Local Only.", chosen);
    }
    assert.equal(chatNote('api_ok', 'weird', 'on'), LOCK_RULES);
  });
});

describe('the Codex view', () => {
  it("sends the page's level with a cascade run", async () => {
    const real = globalThis.fetch;
    const sent = [];
    globalThis.fetch = async (address, init = {}) => {
      sent.push({ address: String(address), body: init.body && JSON.parse(init.body) });
      return new Response(JSON.stringify({ error: 'No.' }), { status: 500 });
    };
    try {
      for (const level of OFFERED) {
        const view = mount(CodexWorkspaceView, { privacyClass: level });
        const form = elements(view.tree).find(
          (e) => e.type === 'form' && elements(e).some((c) => c.type === 'textarea'),
        );
        await form.props.onSubmit({ preventDefault() {} });
        assert.equal(sent.findLast((r) => r.address === '/api/cascade/solve').body.privacy_class, level);
        view.unmount?.();
      }
    } finally {
      globalThis.fetch = real;
    }
  });
});

describe('the eval arena', () => {
  const OTHER = 'This server is on another of my computers';

  async function arena(lock = () => ({ enabled: false, airplane: false })) {
    const sent = [];
    const real = globalThis.fetch;
    gateway({
      'GET /api/settings/local-only': lock,
      'GET /api/discovery': () => ({ runtimes: [], local_models: [], api_providers: [] }),
      'GET /api/skill-packs': () => ({ skills: [] }),
      'GET /api/lora-adapters': () => ({ adapters: [] }),
      'GET /api/benchmark/runs': () => [],
      'POST /api/benchmark/estimate': () => answer(400, { error: 'The gateway says why.' }),
    });
    const stand = globalThis.fetch;
    globalThis.fetch = (address, init) => {
      if (init?.body) sent.push(JSON.parse(init.body));
      return stand(address, init);
    };
    const view = mount(EvalArenaPanel);
    await view.settle();
    const on = (matches) => elements(view.tree).find(matches);
    const type = async (matches, value) => {
      on(matches).props.onChange({ target: { value, checked: value } });
      await view.settle();
    };
    return {
      view,
      sent,
      choose: () => type((e) => e.type === 'select', 'ollama'),
      address: (value) => type((e) => e.props.placeholder === 'http://127.0.0.1:8080/v1', value),
      box: () => on((e) => e.type === 'label' && words(e).trim() === OTHER),
      tick: () => type((e) => e.type === 'input' && e.props.type === 'checkbox', true),
      async estimate() {
        on((e) => e.type === 'form').props.onSubmit({ preventDefault() {} });
        await view.settle();
        return sent.at(-1).privacy_class;
      },
      done: () => {
        view.unmount();
        globalThis.fetch = real;
      },
    };
  }

  it('stays on this computer, and says so, while a switch is not known', async () => {
    const panel = await arena(() => ({ enabled: false }));
    try {
      await panel.choose();
      await panel.address('http://192.168.1.20:11434');
      await panel.tick();
      assert.equal(await panel.estimate(), 'local_only');
      assert.match(words(panel.view.tree), /TOOL could not tell whether Airplane Mode is on, so this goes to models on this computer only\./);
    } finally {
      panel.done();
    }
  });

  it('sends self_hosted only when the owner says the other computer is theirs', async () => {
    const panel = await arena();
    try {
      await panel.choose();
      for (const own of ['', 'http://127.0.0.1:11434', 'localhost:11434', 'http://[::1]:11434']) {
        await panel.address(own);
        assert.equal(panel.box(), undefined, own);
      }
      await panel.address('http://192.168.1.20:11434');
      assert.ok(panel.box());
      assert.equal(await panel.estimate(), 'local_only');
      // The refusal is shown in the gateway's words.
      assert.match(words(panel.view.tree), /The gateway says why\./);
      await panel.tick();
      assert.equal(await panel.estimate(), 'self_hosted');
      await panel.address('http://192.168.1.21:11434');
      assert.equal(await panel.estimate(), 'local_only', 'another address asks again');
    } finally {
      panel.done();
    }
  });
});

describe('the words elsewhere', () => {
  it('name the three levels in the memory notes and say no more than the level allows', () => {
    const memory = source('./CuratedMemoryPanel.tsx');
    assert.match(memory, /Written in a Linked devices chat/);
    assert.match(memory, /Written in a My own computers chat/);
    assert.doesNotMatch(memory, /Fleet chat|Self-hosted/);
    assert.doesNotMatch(source('./CodexWorkspaceView.tsx'), /Local Only is on/);
    assert.doesNotMatch(memory.slice(0, memory.indexOf('function age(')), /your (local )?network/);
    assert.doesNotMatch(source('./SpendSettingsPanel.tsx'), /or your network/);
    for (const [file, network] of [['en', /network/i], ['es', /\bred\b/], ['fr', /r\u00e9seau/], ['ar', /\u0634\u0628\u0643/]]) {
      const text = source(`../i18n/locales/${file}.ts`).match(/'privacy\.localOnlyDescription':\s*(['"])(.*)\1,/)[2];
      assert.doesNotMatch(text, network, file);
    }
  });

  it('say beside the temporary chat switch that the lock is for the whole gateway', () => {
    assert.match(source('../mobile/temp/TempChatScreen.tsx'), /Local Only lock, for the whole gateway: \{LOCK_WORDS\[setup\.lock\]\}/);
    // No level is recorded for it, so no line there may ask for a new chat.
    assert.match(source('../mobile/temp/TempChatScreen.tsx'), /refusalHint\(answer\.refused, await readLock\(\), privacy, 'api_ok', airplaneRead\.current\) : null;/);
  });
});

describe('the full layout', () => {
  const app = source('../App.tsx');

  it('sends the level as the lock leaves it, everywhere it sends one', () => {
    assert.equal(app.match(/privacy_class: sentAs\b/g).length, 1);
    assert.equal(app.match(/privacy_class: level\b/g).length, 4);
    assert.equal(app.match(/privacy_class: /g).length, 5);
    // The first send of a new chat goes with the level made from the lock just read.
    assert.match(app, /const \{ sid, level, recorded \} = made;[\s\S]{0,80}?await modelForSend\(sid, level\);/);
    assert.match(app, /return \{ sid: created\.id, level, recorded: level \};/);
    assert.match(app, /const sentAs = sendAs\(privacyClass, lockState, airplane\);/);
    assert.match(app, /<CodexWorkspaceView [^>]*privacyClass=\{sentAs\}/);
  });

  it("writes the gateway's lock only from the switch in Settings", () => {
    assert.equal(app.match(/method: 'PUT',[\s\S]{0,120}?enabled: on/g).length, 1);
    assert.equal(app.match(/changeLock\(/g).length, 1);
    assert.match(app, /onClick=\{\(\) => void changeLock\(lockState !== 'on'\)\}/);
    assert.doesNotMatch(app, /const chooseLevel = [\s\S]{0,200}?fetch\(/);
  });

  it('shows the lock in Settings from the gateway, never from the level of the page', () => {
    const from = app.indexOf('id="privacy-lock-row"');
    const row = app.slice(from, app.indexOf('<span>Explanation depth</span>', from));
    assert.ok(from > 0 && row.length > 100);
    assert.match(row, /<span role="status">\{LOCK_WORDS\[lockState\]\}<\/span>/);
    assert.doesNotMatch(row, /privacyClass|sentAs|usedLevel/);
    // Once by an answer, once to "loading" when the page is shown again.
    assert.equal(app.match(/setLockState\(/g).length, 2);
    assert.match(app, /setLockState\('loading'\);/);
    assert.match(app, /const state = lockStateOf\(answer\);[\s\S]{0,80}?setLockState\(state\);/);
  });

  it('says what Local Only covers where it is chosen, with the lock and the way to its switch', () => {
    assert.match(app, /` \$\{ONLY_HERE\} Lock: \$\{LOCK_WORDS\[lockState\]\}`/);
    assert.match(app, /onClick=\{\(\) => setTab\('settings'\)\}>\{lockState !== 'on' && airplane === 'on' \? 'Airplane Mode' : 'Local Only lock'\}<\/button>/);
  });

  it('reads the lock before a new chat, whose level is for good', () => {
    assert.equal(app.match(/const level = sendAs\(privacyClass, await lockToday\(\), airplaneNow\.current\);/g).length, 2);
    assert.match(app, /if \(mine === lockAsked\.current\) showLock\(answer\);\s*return lockStateOf\(answer\);/);
  });

  it('goes by Local Only when the lock cannot be read, whatever was read before', () => {
    assert.doesNotMatch(app, /lockSeen/);
    assert.match(app, /return read === 'off' \? 'off' : 'on';/);
  });

  it('waits about two seconds for that read, and never takes a cached answer', () => {
    assert.match(app, /const read = await readLock\(2000\);/);
    assert.match(app, /const answer = await fetchLock\(within\);/);
    assert.match(app, /fetch\('\/api\/settings\/local-only', \{ cache: 'no-store', signal: AbortSignal\.timeout\(within\) \}\)/);
  });

  it('makes one chat at a time, and holds Send meanwhile', () => {
    assert.match(app, /if \(makingChat\.current\) return undefined;\s*makingChat\.current = true;\s*setHoldSend\(true\);/);
    assert.match(app, /await oneChatAtATime\(makeNewChat\);/);
    assert.match(app, /await oneChatAtATime\(ensureSession\);/);
    assert.match(app, /if \(makingChat\.current\) \{\s*giveBack\(\);\s*return;\s*\}/);
    assert.match(app, /disabled=\{!prompt\.trim\(\) \|\| sendHeld > 0 \|\| holdSend\}/);
  });

  it('shows the lock as soon as its own answer is in', () => {
    assert.match(app, /const lockAnswer = fetchLock\(\)\.then\(\(answer\) => \{\s*if \(lockRead === lockAsked\.current\) showLock\(answer\);/);
    assert.doesNotMatch(app, /fetch\('\/api\/usage'\),\s*fetch\('\/api\/settings\/local-only'\)/);
  });

  it('reads the lock again when the page comes back into view', () => {
    // Neither "Off" nor "On" read before is left standing while it reads.
    assert.match(app, /if \(document\.visibilityState !== 'visible'\) return;[\s\S]{0,200}?if \(!lockBusy\.current\) \{\s*lockNow\.current = 'loading';\s*setLockState\('loading'\);\s*airplaneNow\.current = 'loading';\s*setAirplane\('loading'\);\s*\}\s*void readLock\(\);/);
    assert.match(app, /document\.addEventListener\('visibilitychange', look\);\s*window\.addEventListener\('focus', look\);/);
  });

  it('takes a privacy refusal for a message that was never stored, and puts the words back once', () => {
    assert.match(app, /const refused = \[400, 401, 403, 404, 409, 413\]\.includes\(res\.status\);/);
    assert.match(app, /const saved = notSaved \? false : await wasSaved\(sid, text, lastSeq\);\s*if \(saved === false && typed !== undefined\) putBack\(typed\);/);
    assert.equal(app.match(/await failed\(why, refused, line\);/g).length, 1);
  });

  it('unticks "Local Only" back to the level before the tick', () => {
    assert.match(app, /onChange=\{\(e\)=>tickLocal\(e\.target\.checked\)\}/);
    assert.match(app, /chooseLevel\(untickedLevel\(beforeTick\.current\)\);/);
    assert.match(app, /const before = privacyClass;\s*chooseLevel\('local_only'\);\s*beforeTick\.current = before;/);
    assert.match(app, /privacyTouched\.current = true;\s*beforeTick\.current = null;\s*setPrivacyClass\(next\);/);
  });

  it('names the way on under a refusal, from the lock read again', () => {
    assert.match(app, /refusalHint\(errData\.privacy_refused, await readLock\(2000\), privacyClass, recorded, airplaneNow\.current\)/);
    assert.match(app, /\{hint\?\.error === chatError && /);
  });
});

describe('the phone layout', () => {
  it('writes the lock only from a switch', () => {
    assert.equal(source('../mobile/home/useChat.ts').match(/'PUT'/g).length, 1);
    for (const file of ['../mobile/home/HomeScreen.tsx', '../mobile/temp/TempChatScreen.tsx']) {
      const screen = source(file);
      assert.match(screen, /onClick=\{\(\) => void (chat\.)?setLock\((lockState|setup\.lock) !== 'on'\)\}/, file);
      assert.doesNotMatch(screen, /chooseLevel\([^)]*\);\s*(void )?(chat\.)?setLock/, file);
      assert.match(screen, /<p>\{ONLY_HERE\}<\/p>/, file);
      assert.match(screen, /\{OFFERED\.map\(/, file);
    }
  });
});
