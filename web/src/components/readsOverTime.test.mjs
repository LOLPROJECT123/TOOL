// What the panels do with reads over time: a failure after a good read and the
// other way round, late answers, and an action's failure next to a read's.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { answer, button, elements, gateway, held, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { CuratedMemoryPanel } = await import('./CuratedMemoryPanel.tsx');
const { OpenSpecPanel } = await import('./OpenSpecPanel.tsx');
const { FailuresPanel } = await import('./FailuresPanel.tsx');
const { TerminalAndSecurityView } = await import('./Phase3Views.tsx');
const { Panel: TimingPanel } = await import('./TracePanel.tsx');
const { AccountNotes, DecisionCalibration, SlotEditor } = await import('./SpendSettingsPanel.tsx');

const lost = () => Promise.reject(new TypeError('lost'));

async function open(Screen, routes, props) {
  gateway(routes);
  const screen = mount(Screen, props);
  await screen.settle();
  return screen;
}

describe('in the panels', () => {
  it('a good read clears the load failure and keeps the failure of an action', async () => {
    const screen = await open(
      CuratedMemoryPanel,
      {
        'GET /api/memory/curated': (n) => (n === 1 ? lost() : { notes: [] }),
        'POST /api/memory/curated/sweep': () => answer(500, { error: 'The sweep did not run.' }),
      },
      { activeSessionId: null },
    );
    button(await screen.settle(), 'Check expiry now').props.onClick();
    let tree = await screen.settle();
    assert.match(words(tree), /The sweep did not run\..*The notes could not be read/);
    button(tree, 'Try again').props.onClick();
    const text = words(await screen.settle());
    assert.match(text, /The sweep did not run\./);
    assert.doesNotMatch(text, /could not be read/);
    screen.unmount();
  });

  it('notes from before a failed refresh are not counted', async () => {
    const screen = await open(CuratedMemoryPanel, { 'GET /api/memory/curated': (n) => (n === 0 ? { notes: [] } : lost()) }, { activeSessionId: null });
    assert.match(words(await screen.settle()), /Memory to review \(0\)/);
    button(await screen.settle(), 'Refresh').props.onClick();
    const text = words(await screen.settle());
    assert.match(text, /Memory to review \(unknown\)/);
    assert.doesNotMatch(text, /Nothing is waiting/);
  });

  it('a late list of changes does not replace a newer one', async () => {
    const slow = held();
    const change = (id) => ({ change: { change_id: id, title: id, state: 'proposed' }, approval_status: 'pending' });
    const screen = await open(
      OpenSpecPanel,
      { 'GET /api/openspec/changes': (n) => (n === 0 ? slow.promise : { changes: [change('newer')] }) },
      { activeSessionId: null },
    );
    button(await screen.settle(), 'Refresh').props.onClick();
    await screen.settle();
    slow.give({ changes: [change('older')] });
    const text = words(await screen.settle());
    assert.match(text, /newer/);
    assert.doesNotMatch(text, /older/);
  });

  const report = { types: [], failures: [], refusals: [], unclear: [], findings: [], refusal_findings: [], unclear_findings: [], not_recorded: [], incomplete: false };

  it('an older report is marked as older, and a new one is kept without the cases', async () => {
    const later = await open(FailuresPanel, {
      'GET /api/failures': (n) => (n === 0 ? report : lost()),
      'GET /api/failures/cases': (n) => (n === 0 ? { cases: [] } : lost()),
    });
    button(await later.settle(), 'Refresh').props.onClick();
    let text = words(await later.settle());
    assert.match(text, /Saved regression cases \(unknown\)/);
    assert.match(text, /The report and the saved cases could not be read\. What is shown is from the last time/);
    assert.match(text, /What these counts miss/);

    const first = await open(FailuresPanel, { 'GET /api/failures': () => report, 'GET /api/failures/cases': lost });
    text = words(await first.settle());
    assert.match(text, /The saved cases could not be read\./);
    assert.match(text, /What these counts miss/);
    assert.doesNotMatch(text, /last time/);
  });

  it('the tool call counts alone can be read again', async () => {
    const screen = await open(
      TerminalAndSecurityView,
      {
        'GET /api/tools/metrics': (n) => (n === 0 ? lost() : { tools: {} }),
        'GET /api/approvals': () => [],
        'GET /api/audit': () => [],
        'GET /api/egress/log': () => [],
      },
      { activeSessionId: null },
    );
    let tree = await screen.settle();
    assert.match(words(tree), /The tool call counts could not be read\./);
    button(tree, 'Try again').props.onClick();
    assert.match(words(await screen.settle()), /No tool calls yet\./);
  });

  const status = { enabled: true, spans: 0, max_spans: 10, dropped: 0, declined: 0 };
  const timing = (statusReply, turns = () => ({ turns: [] })) =>
    open(
      TimingPanel,
      { 'GET /api/trace/status': statusReply, 'GET /api/trace/turns?session_id=c1': turns, 'GET /api/trace/turns?session_id=': turns },
      { sessionId: 'c1' },
    );
  const boxes = (tree) => elements(tree).filter((e) => e.type === 'input' && e.props.type === 'checkbox');

  it('a status that cannot be read again leaves no switch that looks current', async () => {
    const screen = await timing((n) => (n === 0 ? status : lost()));
    assert.equal(boxes(await screen.settle())[0].props.checked, true);
    button(await screen.settle(), 'Refresh').props.onClick();
    const tree = await screen.settle();
    assert.equal(boxes(tree)[0].props.disabled, true);
    assert.match(words(tree), /Whether timing is recorded is not known\./);
    assert.doesNotMatch(words(tree), /timed steps kept/);
  });

  it('the timing says that it is reading at first', async () => {
    const screen = await timing(() => new Promise(() => {}));
    assert.match(words(await screen.settle()), /Reading…/);
    assert.doesNotMatch(words(await screen.settle()), /not known/);
  });

  it('a utility model that cannot be read cannot be saved over, and typed text stays', async () => {
    const slot = { slot: 'draft', provider: 'ollama', model_id: 'small', endpoint: 'http://here', updated_by: 'you' };
    const props = { name: 'draft', current: slot, onSaved: () => {} };
    gateway({});
    // The stand-in renders again only when the editor changes its own state.
    const screen = mount(SlotEditor, props);
    const field = (label) => elements(screen.tree).find((e) => e.props['aria-label'] === `draft ${label}`);
    const rendered = async (text) => {
      field('model').props.onChange({ target: { value: text } });
      return screen.settle();
    };
    await rendered('typed');
    props.current = undefined;
    let tree = await rendered('typed more');
    assert.equal(button(tree, 'Save').props.disabled, true);
    assert.match(words(tree), /Saving is off until the stored setting has been read/);
    assert.equal(field('address').props.value, 'http://here');
    assert.equal(field('model').props.value, 'typed more');
    // The same slot is read again: what was typed stays.
    props.current = { ...slot };
    tree = await rendered('typed still');
    assert.equal(field('model').props.value, 'typed still');
    assert.equal(button(tree, 'Save').props.disabled, false);
    // A stored slot that has changed is taken.
    props.current = { ...slot, endpoint: 'http://there' };
    await rendered('x');
    assert.equal(field('address').props.value, 'http://there');
    assert.equal(field('model').props.value, 'small');
  });

  it('the calibration table and the account notes say when they cannot be read, and read again', async () => {
    for (const [Screen, url, good, failed, then] of [
      [DecisionCalibration, '/api/decide/calibration', { bins: [], n: 0, enough: false, min_n: 5 }, /The table of how often the decision helper is right could not be read\./, /Answers checked so far: 0/],
      [AccountNotes, '/api/spend/account-notes', { notes: [{ provider: 'p', note: 'mine', ends_on: null, days_left: null }], providers: ['p'] }, /Your notes on provider accounts could not be read\./, /mine/],
    ]) {
      const screen = await open(Screen, { [`GET ${url}`]: (n) => (n === 0 ? lost() : good) });
      const tree = await screen.settle();
      assert.match(words(tree), failed);
      button(tree, 'Try again').props.onClick();
      const text = words(await screen.settle());
      assert.match(text, then);
      assert.doesNotMatch(text, /could not be read/);
    }
  });

  it('account notes that could not be read again cannot be saved over, and typed text stays', async () => {
    const stored = { provider: 'p', note: 'mine', ends_on: null, days_left: null };
    const screen = await open(AccountNotes, {
      'GET /api/spend/account-notes': (n) => (n === 0 ? { notes: [stored], providers: ['p', 'q'] } : lost()),
      'PUT /api/spend/account-notes/p': () => ({}),
    });
    const field = (tree, label) => elements(tree).find((e) => e.props['aria-label'] === label);
    let tree = await screen.settle();
    field(tree, 'Provider').props.onChange({ target: { value: 'p' } });
    tree = await screen.settle();
    assert.equal(button(tree, 'Save').props.disabled, false);
    field(tree, 'Note').props.onChange({ target: { value: 'typed' } });
    tree = await screen.settle();
    // Saved, and the read that follows fails.
    elements(tree).find((e) => e.type === 'form').props.onSubmit({ preventDefault: () => {} });
    tree = await screen.settle();
    assert.match(words(tree), /could not be read/);
    assert.match(words(tree), /Saving is off until the stored notes have been read/);
    assert.equal(button(tree, 'Save').props.disabled, true);
    assert.equal(field(tree, 'Provider').props.disabled, true);
    field(tree, 'Provider').props.onChange({ target: { value: 'q' } });
    tree = await screen.settle();
    assert.equal(field(tree, 'Provider').props.value, 'p');
    assert.equal(field(tree, 'Note').props.value, 'typed');
    // A submit that arrives all the same sends nothing.
    const real = globalThis.fetch;
    let sent = 0;
    globalThis.fetch = (...a) => (sent++, real(...a));
    elements(tree).find((e) => e.type === 'form').props.onSubmit({ preventDefault: () => {} });
    await screen.settle();
    globalThis.fetch = real;
    assert.equal(sent, 0);
  });

  it('an answer without turns is a failed read', async () => {
    const screen = await timing(() => status, () => ({}));
    const text = words(await screen.settle());
    assert.match(text, /The timing of this chat and the requests outside any chat could not be read\./);
    assert.doesNotMatch(text, /Nothing recorded/);
  });
});
