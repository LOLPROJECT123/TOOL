// Applying an agent copy's changes (#31, #33), against a stand-in gateway.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { answer, button, elements, gateway, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { AgentApply } = await import('./AgentApply.tsx');
const { AgentWorktreesPanel } = await import('./AgentWorktreesPanel.tsx');
const { applyChanges, forgetCopies, HALFWAY, LOST, readChanges, UNREAD } =
  await import('./agentApplyState.ts');
const { signedOut } = await import('../mobile/shell/reach.ts');

const READ = 'GET /api/worktrees/agents/t1/changes';
const APPLY = 'POST /api/worktrees/agents/t1/apply';
const file = (path, change, more) => ({ path, change, hidden_characters: false, only_line_ends: false, ...more });
const shown = (more) => ({
  task_id: 't1',
  files: [file('new.txt', 'added'), file('a.txt', 'changed'), file('old.txt', 'deleted')],
  diff: 'diff --git a/a.txt b/a.txt\n-one\n+two\n',
  refused: [],
  left_out: [],
  can_apply: true,
  hash: 'h1',
  ...more,
});
const NOTE = 'Your files were changed. Nothing was committed or staged.';
const ASK = 'Apply these changes to your project';
const lost = () => Promise.reject(new TypeError('lost'));

async function screen(routes = {}, fresh = true) {
  if (fresh) forgetCopies();
  const asked = [];
  gateway({ [READ]: () => shown(), [APPLY]: () => ({ applied: shown().files, note: NOTE }), ...routes });
  const served = globalThis.fetch;
  globalThis.fetch = (url, init) => {
    asked.push({ url, init });
    return served(url, init);
  };
  const view = mount(AgentApply, { taskId: 't1', name: 'reviewer' });
  const press = async (label, detail = 1) => {
    button(await view.settle(), label).props.onClick({ detail });
    return words(await view.settle());
  };
  return {
    posts: () => asked.filter((a) => a.init?.method === 'POST'),
    reads: () => asked.filter((a) => !a.init),
    asked,
    tree: () => view.settle(),
    text: async () => words(await view.settle()),
    leave: view.unmount,
    press,
    show: () => press('Show changes'),
    async apply() {
      await press(ASK);
      return press('Yes, apply');
    },
  };
}

const status = (tree) => words(elements(tree).find((e) => e.props.role === 'status'));
const has = (tree, label) => elements(tree).some((e) => e.type === 'button' && words(e).trim() === label);

describe('applying an agent copy', () => {
  it('asks nothing until a button is pressed, then lists the files and says what applying does', async () => {
    const s = await screen();
    assert.equal(s.asked.length, 0);
    const text = await s.show();
    assert.match(text, /new: new\.txt/);
    assert.match(text, /changed: a\.txt/);
    assert.match(text, /removed: old\.txt/);
    assert.match(text, /Nothing is committed or staged\. If you changed one of these files yourself since the copy was made, nothing is applied\./);
    assert.equal(s.posts().length, 0);
  });

  it('asks once more, sends the hash that was shown, and says what the project holds', async () => {
    const s = await screen();
    await s.show();
    assert.match(await s.press(ASK), /Apply these changes now\?/);
    assert.equal(s.posts().length, 0);
    await s.press('Yes, apply', 2);
    assert.equal(s.posts().length, 0, 'the second click of a double click sends nothing');
    const text = await s.press('Yes, apply');
    assert.deepEqual(JSON.parse(s.posts()[0].init.body), { hash: 'h1' });
    assert.equal(status(await s.tree()), NOTE);
    assert.match(text, /Written to your projectnew: new\.txtchanged: a\.txt/);
    assert.match(text, /changed: a\.txtRemoved from your projectremoved: old\.txt/);
    assert.ok(!has(await s.tree(), ASK));
  });

  it('can be cancelled', async () => {
    const s = await screen();
    await s.show();
    await s.press(ASK);
    await s.press('Cancel');
    assert.ok(has(await s.tree(), ASK) && !has(await s.tree(), 'Yes, apply'));
    assert.equal(s.posts().length, 0);
  });

  it('offers no apply when a file is refused, and names it with why', async () => {
    const s = await screen({ [READ]: () => shown({ can_apply: false, refused: [{ path: 'x.bin', reason: 'it is not a text file' }] }) });
    const text = await s.show();
    assert.match(text, /These files stop the whole copy from being appliedx\.bin: it is not a text file/);
    assert.equal(status(await s.tree()), '3 changed files read. 1 cannot be applied.');
    assert.equal(button(await s.tree(), ASK).props.disabled, true);
    const refused = [{ path: 'a', reason: 'r' }, { path: 'b', reason: 'r' }];
    const none = await screen({ [READ]: () => shown({ files: [], diff: '', can_apply: false, refused }) });
    await none.show();
    assert.equal(status(await none.tree()), '0 changed files read. 2 cannot be applied.');
  });

  it('moves the focus to the status after the yes, and back to the button after Cancel', async () => {
    const s = await screen();
    await s.show();
    const focused = [];
    const region = elements(await s.tree()).find((e) => e.props.role === 'status');
    assert.equal(region.props.tabIndex, -1);
    region.props.ref.current = { focus: () => focused.push('status') };
    const comesBack = async () => button(await s.tree(), ASK).props.ref({ focus: () => focused.push('ask') });
    await comesBack();
    assert.deepEqual(focused, [], 'nothing is taken before a button is pressed');
    await s.press(ASK);
    await s.press('Cancel');
    await comesBack();
    await comesBack();
    assert.deepEqual(focused, ['ask']);
    await s.apply();
    assert.deepEqual(focused, ['ask', 'status']);
  });

  it('sends only the hash that was confirmed', async () => {
    const s = await screen();
    await s.show();
    await applyChanges('t1', 'another');
    assert.equal(s.posts().length, 0);
    await applyChanges('t1', 'h1');
    assert.equal(s.posts().length, 1);
  });

  it('lets long lists scroll, reachable by keyboard', async () => {
    const body = { error: 'no', refused: [{ path: 'a', reason: 'r' }] };
    const s = await screen({ [APPLY]: (n) => (n ? { applied: shown().files } : answer(409, body)) });
    const lists = [];
    const look = async () => {
      // The lists are drawn by functions of the file, so their elements are in the tree.
      for (const e of elements(await s.tree()).filter((e) => e.type === 'ul')) lists.push(e.props);
    };
    await s.show();
    await look();
    await s.apply();
    await look();
    await s.show();
    await s.apply();
    await look();
    assert.deepEqual(
      [...new Set(lists.map((l) => l['aria-label']))].sort(),
      ['Changed files in the copy of reviewer', 'Not applied', 'Removed from your project', 'Written to your project'],
    );
    for (const l of lists) assert.ok(l.style.maxHeight && l.style.overflowY === 'auto' && l.tabIndex === 0);
  });

  it('calls a missing or odd field unknown, never none, and offers no apply', async () => {
    for (const [field, value, said] of [
      ['files', undefined, /Changed files: unknown/],
      ['refused', 'x', /cannot be applied: unknown/],
      ['diff', 7, /changed lines: unknown/],
      ['can_apply', 'yes', /can be applied: unknown/],
      ['hash', 0, /3 changed files read/],
    ]) {
      const s = await screen({ [READ]: () => shown({ [field]: value }) });
      const text = await s.show();
      assert.match(text, said, field);
      assert.doesNotMatch(text, /no changes to apply/, field);
      assert.equal(button(await s.tree(), ASK).props.disabled, true, field);
    }
    const ignored = await screen({ [READ]: () => shown({ left_out: null }) });
    assert.match(await ignored.show(), /Files git ignores: unknown/);
    const odd = await screen({ [READ]: () => shown({ files: [{ path: 5, change: 'moved' }] }) });
    assert.match(await odd.show(), /unknown change: unknown \(hidden characters: unknown; line ends: unknown\)/);
  });

  it('writes out characters that hide text and passes on the marks', async () => {
    const s = await screen({
      [READ]: () =>
        shown({
          files: [file('a.txt', 'changed', { hidden_characters: true, only_line_ends: true })],
          diff: ' c\r\n-a\n+a \u202E\uE000\uFFF9\u{10FFFF} b\r\n',
        }),
    });
    const text = await s.show();
    assert.match(text, /holds characters that hide or reorder text; only the line ends differ/);
    // A changed line's CRLF end is marked, an unchanged line's is not.
    assert.ok(text.includes(' c\n-a\n+a \\u{202E}\\u{E000}\\u{FFF9}\\u{10FFFF} b\\u{D}\n'), text);
    assert.ok(!/[\u202E\uE000\uFFF9\r]/.test(text));
  });

  it('shows the newer changes when they are not the ones that were shown', async () => {
    const error = 'The changes are not the ones you were shown, so nothing was applied. Read them again.';
    const newer = shown({ hash: 'h2', files: [file('other.txt', 'added')] });
    const s = await screen({ [APPLY]: (n) => (n ? { applied: newer.files } : answer(409, { error, changes: newer })) });
    await s.show();
    const text = await s.apply();
    assert.ok(text.includes(error));
    assert.match(text, /new: other\.txt/);
    assert.ok(!has(await s.tree(), 'Yes, apply'), 'the newer changes are confirmed anew');
    await s.apply();
    assert.deepEqual(JSON.parse(s.posts()[1].init.body), { hash: 'h2' });
  });

  it('names what was refused at apply time, the starting commit with it', async () => {
    const reason = `It may have been left partly written by an apply that was stopped. Restore it with git from commit ${'0123456789'.repeat(4)}, then apply again.`;
    const body = { error: 'Nothing was applied, because some files cannot be.', refused: [{ path: 'a.txt', reason }] };
    const s = await screen({ [APPLY]: () => answer(409, body) });
    await s.show();
    const text = await s.apply();
    assert.ok(text.includes(`Not applieda.txt: ${reason}`), text);
    assert.equal(s.reads().length, 1, 'a refusal is no lost answer');
  });

  it('says which files were not put back, and what to do', async () => {
    const body = { error: 'Writing b failed: full. These could not be put back: a.txt is partly written.', not_put_back: [{ path: 'a.txt', state: 'is partly written' }] };
    const s = await screen({ [APPLY]: () => answer(500, body) });
    await s.show();
    const text = await s.apply();
    assert.ok(text.includes(body.error) && text.includes(HALFWAY));
    assert.match(text, /Not put back as it wasa\.txt: is partly written/);
  });

  it('says only that writing failed when everything was put back', async () => {
    const error = 'Writing b failed: full. Your files are as they were before.';
    const s = await screen({ [APPLY]: () => answer(500, { error, not_put_back: [] }) });
    await s.show();
    const text = await s.apply();
    assert.equal(status(await s.tree()), error);
    assert.doesNotMatch(text, /Not put back|Check your project|Could not confirm/);
    assert.equal(s.reads().length, 1);
  });

  it('takes a permission or not-found refusal of apply as nothing applied', async () => {
    for (const [code, body, said] of [
      [403, {}, 'This device may not do this.'],
      [404, { error: 'No agent worktree has this task id.' }, 'No agent worktree has this task id.'],
    ]) {
      const s = await screen({ [APPLY]: () => answer(code, body) });
      await s.show();
      const text = await s.apply();
      assert.equal(status(await s.tree()), said);
      assert.doesNotMatch(text, /Could not confirm|Written to/, String(code));
      assert.equal(s.reads().length, 1, String(code));
    }
  });

  it('tells two copies under one name apart by their branch', async () => {
    const agent = (id) => ({ id, kind: 'agent', agent_id: 'helper', session_id: 's1', active: true, expires_at: 0 });
    const copy = (pid, task) => ({ principal_id: pid, task_id: task, path: task, branch: `agent/${task}`, created_at: 0, removed_at: null });
    const names = async (ids) => {
      gateway({
        'GET /api/principals?with_counts=true': () => ({ principals: ids.map(agent), ended_not_shown: 0 }),
        'GET /api/worktrees/agents': () => ({ worktrees: ids.map((id) => copy(id, `t-${id}`)), device_claims: [] }),
        'GET /api/sessions': () => [],
      });
      const view = mount(AgentWorktreesPanel);
      return elements(await view.settle())
        .filter((e) => e.type === AgentApply)
        .map((e) => e.props.name);
    };
    assert.deepEqual(await names(['a', 'b']), ['helper (chat s1) on agent/t-a', 'helper (chat s1) on agent/t-b']);
    assert.deepEqual(await names(['a']), ['helper (chat s1)']);
  });

  it('does not say a lost or unreadable answer failed or worked, and reads again', async () => {
    for (const give of [lost, () => answer(500, { error: 'broke' }), () => answer(200, null), () => answer(502, 'x')]) {
      const s = await screen({ [APPLY]: give });
      await s.show();
      const text = await s.apply();
      assert.ok(status(await s.tree()).startsWith(LOST), text);
      assert.doesNotMatch(text, /Written to|Removed from/);
      assert.equal(s.reads().length, 2);
      assert.ok(has(await s.tree(), ASK));
    }
  });

  it('says so when the changes cannot be read', async () => {
    const s = await screen({ [READ]: (n) => (n ? lost() : answer(409, { error: 'git took too long' })) });
    assert.match(await s.show(), /git took too long/);
    assert.ok((await s.show()).includes(UNREAD));
  });

  it('goes on when the page is left, sends once, and shows the end on the page opened again', async () => {
    const gate = held();
    const s = await screen({ [APPLY]: () => gate.promise });
    await s.show();
    const text = await s.apply();
    assert.match(text, /Leaving this page or closing this window does not stop it/);
    // Busy buttons keep the focus: they say they are off, and do nothing.
    for (const label of ['Show changes', ASK]) {
      const props = button(await s.tree(), label).props;
      assert.ok(props['aria-disabled'] === true && !props.disabled, label);
    }
    s.leave();
    const again = await screen({}, false);
    assert.match(await again.text(), /Applying…/);
    // Asked past the disabled buttons: nothing is sent while one is on its way.
    await applyChanges('t1', 'h1');
    await readChanges('t1');
    assert.equal(again.asked.length, 0);
    assert.match(await again.text(), /Applying…/);
    gate.give({ applied: shown().files, note: 'Done here.' });
    assert.match(await again.text(), /Done here\./);
    assert.equal(s.posts().length, 1);
  });

  it('forgets everything on sign-out, a late answer too', async () => {
    const gate = held();
    const s = await screen({ [APPLY]: () => gate.promise });
    await s.show();
    await s.apply();
    signedOut();
    gate.give({ applied: shown().files, note: 'Done here.' });
    assert.doesNotMatch(await s.text(), /Done here|a\.txt|Applying/);
  });
});
