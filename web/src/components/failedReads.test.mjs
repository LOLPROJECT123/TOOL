// Panels run against a stand-in gateway whose reads fail: none of them may then
// say that there is nothing, or show a count of 0.

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { answer, elements, gateway, mount, words } from '../mobile/shell/testing/screenStand.mjs';

const { TerminalAndSecurityView } = await import('./Phase3Views.tsx');
const { SpendSettingsPanel, SlotEditor } = await import('./SpendSettingsPanel.tsx');
const { CuratedMemoryPanel } = await import('./CuratedMemoryPanel.tsx');
const { OpenSpecPanel } = await import('./OpenSpecPanel.tsx');
const { FailuresPanel } = await import('./FailuresPanel.tsx');
const { OwnCommandsCard } = await import('./OwnCommandsCard.tsx');
const { Panel: TimingPanel } = await import('./TracePanel.tsx');

const lost = () => Promise.reject(new TypeError('lost'));
const bad = [lost, () => answer(500, { error: 'no' }), () => ({ something: 'else' })];

/** The words on the screen when each of `reads` answers with `reply`. */
async function shown(Screen, reads, reply, props) {
  gateway(Object.fromEntries(Object.entries(reads).map(([url, good]) => [`GET ${url}`, reply ?? (() => good)])));
  const screen = mount(Screen, props);
  const tree = await screen.settle();
  screen.unmount();
  return { tree, text: words(tree) };
}

/** Each panel with its reads (and their answers when nothing is there), what it
 * may then say, and what it says when the reads fail. */
const panels = [
  {
    name: 'the logs of the terminal page',
    Screen: TerminalAndSecurityView,
    props: { activeSessionId: null },
    reads: { '/api/tools/metrics': { tools: {} }, '/api/approvals': [], '/api/audit': [], '/api/egress/log': [] },
    none: [/0 entries/, /0 egress/, /0 approvals/, /No tool calls yet/],
    failed: [/unknown entries/, /unknown egress · unknown approvals/, /could not be read/, /tool call counts are not known/],
  },
  {
    name: 'the price rows',
    Screen: SpendSettingsPanel,
    reads: { '/api/utility-slots': { slots: [] }, '/api/spend/prices': { prices: [] }, '/api/router/pareto?floor=0.8': { suggestion: null, candidates: [] } },
    none: [/No suggestion yet/],
    failed: [/The utility models, the price rows and the model suggestion could not be read/, /price rows are not known/, /suggestion is not known/],
  },
  {
    name: 'the memory to review',
    Screen: CuratedMemoryPanel,
    props: { activeSessionId: null },
    reads: { '/api/memory/curated': { notes: [] } },
    none: [/\(0\)/, /Nothing is waiting/],
    failed: [/Memory to review \(unknown\)/, /Show decided notes \(unknown\)/, /The notes could not be read/],
  },
  {
    name: 'the list of changes',
    Screen: OpenSpecPanel,
    props: { activeSessionId: null },
    reads: { '/api/openspec/changes': { changes: [] } },
    none: [/No changes yet/],
    failed: [/The list of changes could not be read/],
  },
  {
    name: 'the saved regression cases',
    Screen: FailuresPanel,
    reads: {
      '/api/failures': { types: [], failures: [], refusals: [], unclear: [], findings: [], refusal_findings: [], unclear_findings: [], not_recorded: [], incomplete: false },
      '/api/failures/cases': { cases: [] },
    },
    none: [/cases \(0\)/, /Nothing is saved/],
    failed: [/Saved regression cases \(unknown\)/],
  },
  {
    name: 'your own commands',
    Screen: OwnCommandsCard,
    reads: { '/api/commands/own': { commands: [] } },
    none: [/no commands yet/],
    failed: [/Your commands could not be read/],
  },
];

for (const p of panels) {
  describe(p.name, () => {
    it('says that there is nothing only after reading that', async () => {
      const { text } = await shown(p.Screen, p.reads, null, p.props);
      for (const words of p.none) assert.match(text, words);
      assert.doesNotMatch(text, /could not be read|\(unknown\)|unknown entries|is not known|are not known/i);
    });

    it('says nothing that reads as none while it is still reading', async () => {
      const { text } = await shown(p.Screen, p.reads, () => new Promise(() => {}), p.props);
      for (const words of p.none) assert.doesNotMatch(text, words);
    });

    it('says when it could not be read, and nothing that reads as none', async () => {
      for (const [i, reply] of bad.entries()) {
        const { text } = await shown(p.Screen, p.reads, reply, p.props);
        for (const words of p.none) assert.doesNotMatch(text, words, String(i));
        for (const words of p.failed) assert.match(text, words, String(i));
      }
    });
  });
}

describe('a utility model', () => {
  const current = async (reply) => {
    const { tree } = await shown(SpendSettingsPanel, { '/api/utility-slots': { slots: [] }, '/api/spend/prices': { prices: [] }, '/api/router/pareto?floor=0.8': { suggestion: null, candidates: [] } }, reply);
    return elements(tree).filter((e) => e.type === SlotEditor).map((e) => e.props.current);
  };

  it('is "not set" only after a read, and not known otherwise', async () => {
    assert.deepEqual(await current(null), [null, null, null]);
    assert.deepEqual(await current(lost), [undefined, undefined, undefined]);
    assert.deepEqual(await current(() => new Promise(() => {})), [undefined, undefined, undefined]);
    for (const [given, said] of [[null, /Not set\./], [undefined, /Which model is set is not known\./]]) {
      const editor = mount(SlotEditor, { name: 'draft', current: given, onSaved: () => {} });
      assert.match(words(await editor.settle()), said);
      editor.unmount();
    }
  });
});

describe('the timing of a chat', () => {
  const status = { enabled: true, spans: 0, max_spans: 10, dropped: 0, declined: 0 };
  const turns = '/api/trace/turns?session_id=';

  it('is not called empty when only its own read fails', async () => {
    for (const [reply, empty] of [[() => ({ turns: [] }), true], [lost, false], [() => answer(500, { error: 'no' }), false]]) {
      gateway({ 'GET /api/trace/status': () => status, [`GET ${turns}c1`]: reply, [`GET ${turns}`]: () => ({ turns: [] }) });
      const screen = mount(TimingPanel, { sessionId: 'c1' });
      const text = words(await screen.settle());
      assert.equal(/Nothing recorded for this chat/.test(text), empty, text);
      screen.unmount();
    }
  });
});
